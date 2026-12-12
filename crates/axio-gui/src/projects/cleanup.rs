//! Removing a thread's worktree, after showing what that would lose. The
//! removal is refused while anything would be lost, unless the caller hands
//! back the [`ForceToken`] of a preview taken of exactly the state that is
//! there now. Any change since that preview makes the token stale.
//!
//! The thread's branch is kept. Files git ignores (build output) are not
//! listed and go with the worktree.

use super::git::{self, Git, GitError, PathChange, STATUS_ARGS, path_arg, run_ok};
use super::registry::{
    PlacementRecord, PlacementState, ProjectId, Registry, RegistryError, RepoId,
};
use super::{BindError, hex};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Commits listed in a preview, at most.
const LISTED_COMMITS: usize = 200;
/// Files up to this size are hashed whole into the token; larger ones by
/// size and modification time.
const HASHED_FILE: u64 = 1 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub oid: String,
    pub summary: String,
}

/// Proof that the caller saw one exact preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForceToken(String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanupPreview {
    pub repo: RepoId,
    pub worktree: PathBuf,
    pub branch: Option<String>,
    pub head: Option<String>,
    /// The ref unpushed commits are counted against: the branch's upstream
    /// as last fetched, or every remote-tracking ref when it has none.
    pub upstream: Option<String>,
    pub changes: Vec<PathChange>,
    pub untracked: Vec<String>,
    pub unpushed: Vec<Commit>,
    /// More unpushed commits than are listed.
    pub more_unpushed: bool,
    token: ForceToken,
}

impl CleanupPreview {
    pub fn loses_nothing(&self) -> bool {
        self.changes.is_empty() && self.untracked.is_empty() && self.unpushed.is_empty()
    }

    pub fn force_token(&self) -> &ForceToken {
        &self.token
    }
}

/// What removing `worktree`, a thread's worktree of `repo`, would lose.
pub fn preview(
    registry: &Registry,
    git: &impl Git,
    project: &ProjectId,
    repo: &RepoId,
    worktree: &Path,
) -> Result<CleanupPreview, CleanupError> {
    let record = placement(registry, project, repo, worktree)?;
    let dir = record.path();
    if std::fs::symlink_metadata(dir).is_err() {
        return Err(CleanupError::Missing);
    }
    let raw = run_ok(git, dir, STATUS_ARGS)?;
    let status = git::parse_status(&raw)?;

    let mut unpushed = Vec::new();
    if status.head.is_some() {
        let limit = format!("--max-count={}", LISTED_COMMITS + 1);
        let mut args = vec!["rev-list", &limit, "--format=%H%x00%s", "HEAD", "--not"];
        // An upstream whose ref is gone counts as none.
        let has_upstream =
            status.upstream.is_some() && git::resolve_commit(git, dir, "@{upstream}")?.is_some();
        args.push(if has_upstream {
            "@{upstream}"
        } else {
            "--remotes"
        });
        for line in run_ok(git, dir, &args)?.lines() {
            if let Some((oid, summary)) = line.split_once('\0') {
                unpushed.push(Commit {
                    oid: oid.into(),
                    summary: summary.into(),
                });
            }
        }
    }
    let more_unpushed = unpushed.len() > LISTED_COMMITS;
    unpushed.truncate(LISTED_COMMITS);

    let token = token(
        repo,
        dir,
        &raw,
        &unpushed,
        &status.changes,
        &status.untracked,
    );
    Ok(CleanupPreview {
        repo: repo.clone(),
        worktree: dir.to_path_buf(),
        branch: status.branch,
        head: status.head,
        upstream: status.upstream,
        changes: status.changes,
        untracked: status.untracked,
        unpushed,
        more_unpushed,
        token,
    })
}

/// What was removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removed {
    pub worktree: PathBuf,
    /// Kept, so a forced removal's commits stay reachable.
    pub branch: String,
}

/// Removes the worktree and forgets the placement, then saves. Refused when
/// the fresh preview would lose anything and `force` is not that preview's
/// token. A worktree whose folder is already gone is only forgotten, by
/// git and here.
pub fn cleanup(
    registry: &mut Registry,
    git: &impl Git,
    project: &ProjectId,
    repo: &RepoId,
    worktree: &Path,
    force: Option<&ForceToken>,
) -> Result<Removed, CleanupError> {
    let record = placement(registry, project, repo, worktree)?.clone();
    let repo_root = registry.repo(project, repo)?.root().to_path_buf();
    let now = match preview(registry, git, project, repo, worktree) {
        Err(CleanupError::Missing) => {
            run_ok(git, &repo_root, &["worktree", "prune"])?;
            return forget(registry, project, &record);
        }
        other => other?,
    };
    let forced = if now.loses_nothing() {
        false
    } else {
        match force {
            None => return Err(CleanupError::WouldLose(Box::new(now))),
            Some(token) if token != &now.token => {
                return Err(CleanupError::StaleToken(Box::new(now)));
            }
            Some(_) => true,
        }
    };
    let path = path_arg(record.path())?;
    let mut args = vec!["worktree", "remove"];
    if forced {
        args.push("--force");
    }
    args.push(path);
    // Without force git also refuses a dirty worktree, should one change
    // between the preview and this call.
    run_ok(git, &repo_root, &args)?;
    forget(registry, project, &record)
}

fn forget(
    registry: &mut Registry,
    project: &ProjectId,
    record: &PlacementRecord,
) -> Result<Removed, CleanupError> {
    registry
        .project_mut(project)?
        .placements
        .retain(|item| !(item.thread() == record.thread() && item.repo_id() == record.repo_id()));
    registry.save()?;
    Ok(Removed {
        worktree: record.path().to_path_buf(),
        branch: record.branch().to_string(),
    })
}

fn placement<'a>(
    registry: &'a Registry,
    project: &ProjectId,
    repo: &RepoId,
    worktree: &Path,
) -> Result<&'a PlacementRecord, CleanupError> {
    let project_entry = registry.project(project).map_err(BindError::from)?;
    let repo_entry = project_entry.repo(repo).map_err(BindError::from)?;
    if super::same_path(repo_entry.root(), worktree) {
        return Err(CleanupError::PrimaryCheckout);
    }
    project_entry
        .placements()
        .iter()
        .find(|record| {
            record.repo_id() == repo
                && record.state() == PlacementState::Ready
                && super::same_path(record.path(), worktree)
        })
        .ok_or(CleanupError::Bind(BindError::WorktreeNotInRepo))
}

fn token(
    repo: &RepoId,
    dir: &Path,
    status: &str,
    unpushed: &[Commit],
    changes: &[PathChange],
    untracked: &[String],
) -> ForceToken {
    let mut data = Vec::new();
    let mut field = |bytes: &[u8]| {
        data.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        data.extend_from_slice(bytes);
    };
    field(repo.as_str().as_bytes());
    field(dir.to_string_lossy().as_bytes());
    field(status.as_bytes());
    for commit in unpushed {
        field(commit.oid.as_bytes());
    }
    // Status letters stay the same while a modified file keeps changing;
    // the bytes on disk do not.
    let paths = changes
        .iter()
        .map(|c| c.path.as_str())
        .chain(untracked.iter().map(String::as_str));
    for path in paths {
        field(path.as_bytes());
        let full = dir.join(path);
        match std::fs::symlink_metadata(&full) {
            Err(_) => field(b"missing"),
            Ok(meta) => {
                field(&meta.len().to_le_bytes());
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |since| since.as_nanos());
                field(&modified.to_le_bytes());
                if meta.is_file() && meta.len() <= HASHED_FILE {
                    let bytes = std::fs::read(&full).unwrap_or_default();
                    field(&axio_core::crypto::sha256(&bytes));
                }
            }
        }
    }
    ForceToken(hex(&axio_core::crypto::sha256(&data)))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CleanupError {
    Bind(BindError),
    /// The repository's own checkout is never removed.
    PrimaryCheckout,
    /// The worktree's folder is gone; `cleanup` forgets it.
    Missing,
    WouldLose(Box<CleanupPreview>),
    /// The token is from an earlier state; here is the current one.
    StaleToken(Box<CleanupPreview>),
    Registry(RegistryError),
    Git(GitError),
}

impl From<GitError> for CleanupError {
    fn from(value: GitError) -> Self {
        Self::Git(value)
    }
}

impl From<RegistryError> for CleanupError {
    fn from(value: RegistryError) -> Self {
        Self::Registry(value)
    }
}

impl From<BindError> for CleanupError {
    fn from(value: BindError) -> Self {
        Self::Bind(value)
    }
}

impl std::fmt::Display for CleanupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bind(err) => write!(f, "{err}"),
            Self::PrimaryCheckout => write!(f, "the repository's own checkout is not removed"),
            Self::Missing => write!(f, "the worktree's folder is gone"),
            Self::WouldLose(_) => write!(f, "removing this worktree would lose work"),
            Self::StaleToken(_) => {
                write!(f, "the worktree changed since the preview; review it again")
            }
            Self::Registry(err) => write!(f, "{err}"),
            Self::Git(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for CleanupError {}
