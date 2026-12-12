//! Project workspaces: projects of one or more repositories, a worktree per
//! thread, what removing one would lose, and project actions that stay
//! untrusted until their exact bytes are approved.
//!
//! No GPUI types. The only process this module starts is `git`, through
//! [`Git`]; a project action becomes an [`ActionPlan`] and is never started
//! here. Every call that touches a checkout names the repository and the
//! checkout, and the checkout has to be that repository's primary checkout
//! or one of the worktrees placed for it.

mod actions;
mod cleanup;
mod git;
mod place;
mod registry;

pub use actions::{
    ActionError, ActionFile, ActionKind, ActionPlan, ActionSpec, FILE_NAME as ACTIONS_FILE, Trust,
    approve, content_hash, discover, parse as parse_actions, plan, trust,
};
pub use cleanup::{CleanupError, CleanupPreview, Commit, ForceToken, Removed, cleanup, preview};
pub use git::{
    Branch, Git, GitError, GitLimits, GitOutput, PathChange, ProcessGit, RepoIdentity, Status,
    WorktreeEntry, ahead_behind, read_repo_identity,
};
pub use place::{PlaceConfig, PlaceError, Recovery, place, recover_incomplete};
pub use registry::{
    Loaded, PlacementRecord, PlacementState, Project, ProjectId, Registry, RegistryError, Repo,
    RepoId,
};

use std::path::Path;

/// Reads the repository's default branch and remote name without fetching,
/// then records it in `project`. `root` is the top of its primary checkout.
/// The caller saves the registry.
pub fn attach_repo(
    registry: &mut Registry,
    git: &impl Git,
    project: &ProjectId,
    root: &Path,
) -> Result<RepoId, AttachError> {
    if !root.is_absolute() {
        return Err(AttachError::Registry(RegistryError::NotAbsolute));
    }
    registry.project(project)?;
    let identity = read_repo_identity(git, root)?;
    Ok(registry.add_repo(
        project,
        root,
        &identity.default_branch,
        identity.remote.as_deref(),
    )?)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachError {
    Registry(RegistryError),
    Git(GitError),
}

impl From<RegistryError> for AttachError {
    fn from(value: RegistryError) -> Self {
        Self::Registry(value)
    }
}

impl From<GitError> for AttachError {
    fn from(value: GitError) -> Self {
        Self::Git(value)
    }
}

impl std::fmt::Display for AttachError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Registry(err) => write!(f, "{err}"),
            Self::Git(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for AttachError {}

/// Status of `worktree`, a checkout of `repo`.
pub fn status(
    registry: &Registry,
    git: &impl Git,
    project: &ProjectId,
    repo: &RepoId,
    worktree: &Path,
) -> Result<Status, BindError> {
    let checkout = bound_worktree(registry, project, repo, worktree)?;
    Ok(git::status(git, checkout)?)
}

/// Local branches of `repo`, read in `worktree`.
pub fn branches(
    registry: &Registry,
    git: &impl Git,
    project: &ProjectId,
    repo: &RepoId,
    worktree: &Path,
) -> Result<Vec<Branch>, BindError> {
    let checkout = bound_worktree(registry, project, repo, worktree)?;
    Ok(git::branches(git, checkout)?)
}

/// Every worktree git has for `repo`, read in `worktree`.
pub fn worktrees(
    registry: &Registry,
    git: &impl Git,
    project: &ProjectId,
    repo: &RepoId,
    worktree: &Path,
) -> Result<Vec<WorktreeEntry>, BindError> {
    let checkout = bound_worktree(registry, project, repo, worktree)?;
    Ok(git::worktrees(git, checkout)?)
}

/// `worktree` as recorded, if it is `repo`'s primary checkout or a worktree
/// placed for it.
pub(crate) fn bound_worktree<'a>(
    registry: &'a Registry,
    project: &ProjectId,
    repo: &RepoId,
    worktree: &Path,
) -> Result<&'a Path, BindError> {
    let project = registry.project(project)?;
    let repo = project.repo(repo)?;
    if same_path(repo.root(), worktree) {
        return Ok(repo.root());
    }
    project
        .placements()
        .iter()
        .find(|record| {
            record.repo_id() == repo.id()
                && record.state() == PlacementState::Ready
                && same_path(record.path(), worktree)
        })
        .map(PlacementRecord::path)
        .ok_or(BindError::WorktreeNotInRepo)
}

/// The same file system object, or the same path if either is missing.
pub(crate) fn same_path(left: &Path, right: &Path) -> bool {
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BindError {
    Registry(RegistryError),
    /// Not the repository's checkout, nor a worktree placed for it.
    WorktreeNotInRepo,
    Git(GitError),
}

impl From<RegistryError> for BindError {
    fn from(value: RegistryError) -> Self {
        Self::Registry(value)
    }
}

impl From<GitError> for BindError {
    fn from(value: GitError) -> Self {
        Self::Git(value)
    }
}

impl std::fmt::Display for BindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Registry(err) => write!(f, "{err}"),
            Self::WorktreeNotInRepo => {
                write!(f, "that folder is not a checkout of this repository")
            }
            Self::Git(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for BindError {}

pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0xf) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests;
