//! One worktree per thread per repository, under a configured root, named
//! from the thread id. The placement is recorded as `Creating` and saved
//! before git runs, so a crash mid-create is found and undone on the next
//! start by [`recover_incomplete`].

use super::git::{self, Git, GitError, branch_tip, check_ref, path_arg, resolve_commit, run_ok};
use super::registry::{
    PlacementRecord, PlacementState, ProjectId, Registry, RegistryError, RepoId,
};
use std::path::PathBuf;

/// Where worktrees go and what their branches are called.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaceConfig {
    /// Absolute. Each repository gets `<root>/<repo id>/`.
    pub root: PathBuf,
    /// Put before the thread's name, as in `axio/<thread>`.
    pub branch_prefix: String,
}

/// Gives `thread` a worktree of `repo`, on a new branch from `base` (the
/// repository's default branch when `None`). A thread that already has a
/// ready worktree there gets that one back.
pub fn place(
    registry: &mut Registry,
    git: &impl Git,
    config: &PlaceConfig,
    project: &ProjectId,
    repo: &RepoId,
    thread: &str,
    base: Option<&str>,
) -> Result<PlacementRecord, PlaceError> {
    if !config.root.is_absolute() {
        return Err(PlaceError::RootNotAbsolute);
    }
    let found = registry
        .project(project)?
        .placements
        .iter()
        .find(|record| record.thread == thread && &record.repo == repo)
        .cloned();
    match found {
        Some(record) if record.state == PlacementState::Ready => return Ok(record),
        Some(record) => {
            recover_one(registry, git, project, &record)?;
            registry.save()?;
        }
        None => {}
    }
    let repo_entry = registry.repo(project, repo)?.clone();
    let repo_root = repo_entry.root();
    let base = base.unwrap_or(repo_entry.default_branch()).to_string();
    let base_oid = resolve_commit(git, repo_root, check_ref(&base)?)?
        .ok_or_else(|| PlaceError::UnknownBase(base.clone()))?;

    let dir = config.root.join(repo.as_str());
    let slug = slug(thread);
    let mut chosen = None;
    for n in 1..=100 {
        let name = match n {
            1 => slug.clone(),
            n => format!("{slug}-{n}"),
        };
        let path = dir.join(&name);
        let branch = format!("{}{name}", config.branch_prefix);
        check_ref(&branch)?;
        let path_taken = std::fs::symlink_metadata(&path).is_ok()
            || registry
                .project(project)?
                .placements
                .iter()
                .any(|record| super::same_path(&record.path, &path));
        if !path_taken && branch_tip(git, repo_root, &branch)?.is_none() {
            chosen = Some((path, branch));
            break;
        }
    }
    let (path, branch) = chosen.ok_or(PlaceError::NoFreeName)?;
    path_arg(&path)?;
    let format = run_ok(git, repo_root, &["check-ref-format", "--branch", &branch]);
    if format.is_err() {
        return Err(PlaceError::Git(GitError::BadArgument(branch)));
    }
    std::fs::create_dir_all(&dir).map_err(|e| PlaceError::Io(e.to_string()))?;

    let record = PlacementRecord {
        thread: thread.to_string(),
        repo: repo.clone(),
        path: path.clone(),
        branch: branch.clone(),
        base,
        base_oid: base_oid.clone(),
        state: PlacementState::Creating,
    };
    registry
        .project_mut(project)?
        .placements
        .push(record.clone());
    registry.save()?;

    let added = run_ok(
        git,
        repo_root,
        &[
            "worktree",
            "add",
            "--no-track",
            "-b",
            &branch,
            path_arg(&path)?,
            &base_oid,
        ],
    );
    if let Err(err) = added {
        // Left `Creating` on disk if this fails too; the next start retries.
        if recover_one(registry, git, project, &record).is_ok() {
            registry.save()?;
        }
        return Err(PlaceError::Git(err));
    }
    let project_entry = registry.project_mut(project)?;
    let stored = project_entry
        .placements
        .iter_mut()
        .find(|item| item.thread == record.thread && item.repo == record.repo)
        .ok_or(PlaceError::Registry(RegistryError::UnknownRepo))?;
    stored.state = PlacementState::Ready;
    let ready = stored.clone();
    registry.save()?;
    Ok(ready)
}

/// What undoing one half-made placement did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recovery {
    pub thread: String,
    pub repo: RepoId,
    pub path: PathBuf,
    /// The folder held work or no longer matched the pending placement.
    pub kept_folder: bool,
    /// The branch moved past its base or is still in use.
    pub kept_branch: bool,
}

/// Undoes every placement of `project` still marked `Creating`, then saves.
/// Run it once at start, before any thread opens a worktree.
pub fn recover_incomplete(
    registry: &mut Registry,
    git: &impl Git,
    project: &ProjectId,
) -> Result<Vec<Recovery>, PlaceError> {
    let pending: Vec<PlacementRecord> = registry
        .project(project)?
        .placements
        .iter()
        .filter(|record| record.state == PlacementState::Creating)
        .cloned()
        .collect();
    let mut done = Vec::new();
    for record in &pending {
        done.push(recover_one(registry, git, project, record)?);
    }
    if !done.is_empty() {
        registry.save()?;
    }
    Ok(done)
}

/// A checkout interrupted before publication may have missing files.
/// Preserve any work done in the folder since the interruption.
fn recover_one(
    registry: &mut Registry,
    git: &impl Git,
    project: &ProjectId,
    record: &PlacementRecord,
) -> Result<Recovery, PlaceError> {
    let repo_root = registry.repo(project, &record.repo)?.root().to_path_buf();
    let registered = git::worktrees(git, &repo_root)?
        .into_iter()
        .find(|entry| super::same_path(&entry.path, &record.path));
    let mut preserve = false;
    if let Some(entry) = registered.filter(|entry| !entry.prunable) {
        let status = run_ok(
            git,
            &record.path,
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--ignored=matching",
                "--untracked-files=all",
                "--ignore-submodules=none",
            ],
        )?;
        // Only unstaged deletions are consistent with an unfinished checkout.
        preserve = entry.locked
            || entry.branch.as_ref() != Some(&record.branch)
            || entry.head.as_ref() != Some(&record.base_oid)
            || status
                .split_terminator('\0')
                .any(|row| !row.starts_with(" D "));
        if !preserve {
            let mut args = vec!["worktree", "remove"];
            if !status.is_empty() {
                args.push("--force");
            }
            args.push(path_arg(&record.path)?);
            run_ok(git, &repo_root, &args)?;
        }
    }
    run_ok(git, &repo_root, &["worktree", "prune"])?;
    // Removes only an empty folder: one holding files was not made here.
    let kept_folder = preserve
        || match std::fs::remove_dir(&record.path) {
            Ok(()) => false,
            Err(err) => err.kind() != std::io::ErrorKind::NotFound,
        };
    let kept_branch = match branch_tip(git, &repo_root, &record.branch)? {
        Some(tip) if !preserve && tip == record.base_oid => {
            run_ok(git, &repo_root, &["branch", "-D", &record.branch])?;
            false
        }
        Some(_) => true,
        None => false,
    };
    registry
        .project_mut(project)?
        .placements
        .retain(|item| !(item.thread == record.thread && item.repo == record.repo));
    Ok(Recovery {
        thread: record.thread.clone(),
        repo: record.repo.clone(),
        path: record.path.clone(),
        kept_folder,
        kept_branch,
    })
}

/// A folder and branch name from a thread id: lowercase letters, digits
/// and single hyphens, at most 48 characters.
pub(crate) fn slug(thread: &str) -> String {
    let mut out = String::new();
    for c in thread.chars() {
        if out.len() >= 48 {
            break;
        }
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    if out.is_empty() {
        "thread".to_string()
    } else {
        out.to_string()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlaceError {
    RootNotAbsolute,
    UnknownBase(String),
    /// A hundred names for this thread were all taken.
    NoFreeName,
    Io(String),
    Registry(RegistryError),
    Git(GitError),
}

impl From<RegistryError> for PlaceError {
    fn from(value: RegistryError) -> Self {
        Self::Registry(value)
    }
}

impl From<GitError> for PlaceError {
    fn from(value: GitError) -> Self {
        Self::Git(value)
    }
}

impl std::fmt::Display for PlaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RootNotAbsolute => write!(f, "the worktree folder is not an absolute path"),
            Self::UnknownBase(base) => write!(f, "{base} names no commit in this repository"),
            Self::NoFreeName => write!(f, "no free worktree name for this thread"),
            Self::Io(err) => write!(f, "{err}"),
            Self::Registry(err) => write!(f, "{err}"),
            Self::Git(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for PlaceError {}

#[cfg(test)]
mod tests {
    use super::slug;

    #[test]
    fn slugs_thread_ids() {
        assert_eq!(slug("T-42"), "t-42");
        assert_eq!(slug("a/../b c"), "a-b-c");
        assert_eq!(slug("--"), "thread");
        assert_eq!(slug(&"x".repeat(80)).len(), 48);
    }
}
