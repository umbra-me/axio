//! The projects the app knows: their repositories, the worktrees placed
//! for threads and the action files the person approved. One versioned JSON
//! file, replaced whole on every save. A file this version cannot read is
//! moved aside, never overwritten.

use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const VERSION: u64 = 1;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProjectId(String);

impl ProjectId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RepoId(String);

impl RepoId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repo {
    id: RepoId,
    root: PathBuf,
    default_branch: String,
    remote: Option<String>,
}

impl Repo {
    pub fn id(&self) -> &RepoId {
        &self.id
    }
    /// The primary checkout.
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn default_branch(&self) -> &str {
        &self.default_branch
    }
    pub fn remote(&self) -> Option<&str> {
        self.remote.as_deref()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlacementState {
    /// Recorded before `git worktree add` ran; never handed to a thread.
    Creating,
    Ready,
}

/// A worktree placed for one thread in one repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlacementRecord {
    pub(crate) thread: String,
    pub(crate) repo: RepoId,
    pub(crate) path: PathBuf,
    pub(crate) branch: String,
    pub(crate) base: String,
    pub(crate) base_oid: String,
    pub(crate) state: PlacementState,
}

impl PlacementRecord {
    pub fn thread(&self) -> &str {
        &self.thread
    }
    pub fn repo_id(&self) -> &RepoId {
        &self.repo
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn branch(&self) -> &str {
        &self.branch
    }
    /// The ref the person chose, and the commit it named at placement.
    pub fn base(&self) -> &str {
        &self.base
    }
    pub fn base_oid(&self) -> &str {
        &self.base_oid
    }
    pub fn state(&self) -> PlacementState {
        self.state
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    id: ProjectId,
    name: String,
    repos: Vec<Repo>,
    pub(crate) placements: Vec<PlacementRecord>,
    /// Approved action-file hash per repository.
    pub(crate) trusted_actions: BTreeMap<RepoId, String>,
}

impl Project {
    pub fn id(&self) -> &ProjectId {
        &self.id
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn repos(&self) -> &[Repo] {
        &self.repos
    }
    pub fn repo(&self, id: &RepoId) -> Result<&Repo, RegistryError> {
        self.repos
            .iter()
            .find(|repo| &repo.id == id)
            .ok_or(RegistryError::UnknownRepo)
    }
    pub fn placements(&self) -> &[PlacementRecord] {
        &self.placements
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Registry {
    file: PathBuf,
    next: u64,
    projects: Vec<Project>,
}

/// A loaded registry, and where an unreadable file was moved, if one was.
#[derive(Debug)]
pub struct Loaded {
    pub registry: Registry,
    pub preserved: Option<PathBuf>,
}

impl Registry {
    /// An empty registry that saves to `file`.
    pub fn new(file: &Path) -> Self {
        Self {
            file: file.to_path_buf(),
            next: 1,
            projects: Vec::new(),
        }
    }

    /// Reads `file`. Missing: empty. Unreadable as this version's format:
    /// moved aside as `<name>.corrupt[-n]` and empty. Written by a newer
    /// version: an error, and the file is left alone.
    pub fn load(file: &Path) -> Result<Loaded, RegistryError> {
        let bytes = match std::fs::read(file) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Loaded {
                    registry: Self::new(file),
                    preserved: None,
                });
            }
            Err(err) => return Err(RegistryError::Io(err.to_string())),
        };
        let value: Option<Value> = serde_json::from_slice(&bytes).ok();
        if let Some(version) = value.as_ref().and_then(|v| v.get("version")?.as_u64())
            && version > VERSION
        {
            return Err(RegistryError::NewerVersion(version));
        }
        if let Some((next, projects)) = value.as_ref().and_then(decode) {
            return Ok(Loaded {
                registry: Self {
                    file: file.to_path_buf(),
                    next,
                    projects,
                },
                preserved: None,
            });
        }
        let aside = free_aside(file);
        std::fs::rename(file, &aside).map_err(|e| RegistryError::Io(e.to_string()))?;
        Ok(Loaded {
            registry: Self::new(file),
            preserved: Some(aside),
        })
    }

    /// Writes a temporary file beside the registry, flushes it to disk and
    /// renames it over the old one, so a crash leaves one or the other.
    pub fn save(&self) -> Result<(), RegistryError> {
        let io = |e: std::io::Error| RegistryError::Io(e.to_string());
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let name = self.file.file_name().unwrap_or_default().to_string_lossy();
        let tmp = self
            .file
            .with_file_name(format!(".{name}.tmp-{}", std::process::id()));
        let mut bytes = serde_json::to_vec_pretty(&self.encode())
            .map_err(|e| RegistryError::Io(e.to_string()))?;
        bytes.push(b'\n');
        let written = axio_core::private::create(&tmp).and_then(|mut file| {
            file.write_all(&bytes)?;
            file.sync_all()
        });
        if let Err(err) = written.and_then(|()| std::fs::rename(&tmp, &self.file)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(io(err));
        }
        Ok(())
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    pub fn projects(&self) -> &[Project] {
        &self.projects
    }

    pub fn add_project(&mut self, name: &str) -> ProjectId {
        let id = ProjectId(self.fresh_id('p'));
        self.projects.push(Project {
            id: id.clone(),
            name: name.to_string(),
            repos: Vec::new(),
            placements: Vec::new(),
            trusted_actions: BTreeMap::new(),
        });
        id
    }

    pub fn project(&self, id: &ProjectId) -> Result<&Project, RegistryError> {
        self.projects
            .iter()
            .find(|project| &project.id == id)
            .ok_or(RegistryError::UnknownProject)
    }

    pub(crate) fn project_mut(&mut self, id: &ProjectId) -> Result<&mut Project, RegistryError> {
        self.projects
            .iter_mut()
            .find(|project| &project.id == id)
            .ok_or(RegistryError::UnknownProject)
    }

    pub fn repo(&self, project: &ProjectId, repo: &RepoId) -> Result<&Repo, RegistryError> {
        self.project(project)?.repo(repo)
    }

    /// Records a repository; `root` is its primary checkout. The caller
    /// reads `default_branch` and `remote` (see `attach_repo`).
    pub fn add_repo(
        &mut self,
        project: &ProjectId,
        root: &Path,
        default_branch: &str,
        remote: Option<&str>,
    ) -> Result<RepoId, RegistryError> {
        if !root.is_absolute() {
            return Err(RegistryError::NotAbsolute);
        }
        if root.to_str().is_none() {
            return Err(RegistryError::NotUtf8Path);
        }
        let taken = self
            .project(project)?
            .repos
            .iter()
            .any(|repo| crate::projects::same_path(&repo.root, root));
        if taken {
            return Err(RegistryError::DuplicateRepo);
        }
        let id = RepoId(self.fresh_id('r'));
        self.project_mut(project)?.repos.push(Repo {
            id: id.clone(),
            root: root.to_path_buf(),
            default_branch: default_branch.to_string(),
            remote: remote.map(String::from),
        });
        Ok(id)
    }

    fn fresh_id(&mut self, prefix: char) -> String {
        let id = format!("{prefix}{}", self.next);
        self.next += 1;
        id
    }

    fn encode(&self) -> Value {
        let projects: Vec<Value> = self
            .projects
            .iter()
            .map(|project| {
                let repos: Vec<Value> = project
                    .repos
                    .iter()
                    .map(|repo| {
                        json!({
                            "id": repo.id.0,
                            "root": repo.root.to_string_lossy(),
                            "default_branch": repo.default_branch,
                            "remote": repo.remote,
                        })
                    })
                    .collect();
                let placements: Vec<Value> = project
                    .placements
                    .iter()
                    .map(|record| {
                        json!({
                            "thread": record.thread,
                            "repo": record.repo.0,
                            "path": record.path.to_string_lossy(),
                            "branch": record.branch,
                            "base": record.base,
                            "base_oid": record.base_oid,
                            "state": match record.state {
                                PlacementState::Creating => "creating",
                                PlacementState::Ready => "ready",
                            },
                        })
                    })
                    .collect();
                let trusted: Map<String, Value> = project
                    .trusted_actions
                    .iter()
                    .map(|(repo, hash)| (repo.0.clone(), Value::from(hash.as_str())))
                    .collect();
                json!({
                    "id": project.id.0,
                    "name": project.name,
                    "repos": repos,
                    "placements": placements,
                    "trusted_actions": trusted,
                })
            })
            .collect();
        json!({ "version": VERSION, "next": self.next, "projects": projects })
    }
}

/// This version's format, checked whole: `None` for anything else.
fn decode(value: &Value) -> Option<(u64, Vec<Project>)> {
    if value.get("version")?.as_u64()? != VERSION {
        return None;
    }
    let next = value.get("next")?.as_u64()?;
    let text = |v: &Value, key: &str| v.get(key)?.as_str().map(String::from);
    let mut seen = std::collections::HashSet::new();
    let mut projects = Vec::new();
    for item in value.get("projects")?.as_array()? {
        let id = text(item, "id")?;
        seen.insert(id.clone()).then_some(())?;
        let mut repos = Vec::new();
        for repo in item.get("repos")?.as_array()? {
            let id = text(repo, "id")?;
            seen.insert(id.clone()).then_some(())?;
            let root = PathBuf::from(text(repo, "root")?);
            root.is_absolute().then_some(())?;
            let remote = match repo.get("remote")? {
                Value::Null => None,
                other => Some(other.as_str()?.to_string()),
            };
            repos.push(Repo {
                id: RepoId(id),
                root,
                default_branch: text(repo, "default_branch")?,
                remote,
            });
        }
        let known = |id: &str| repos.iter().any(|repo| repo.id.0 == id);
        let mut placements = Vec::new();
        for record in item.get("placements")?.as_array()? {
            let repo = text(record, "repo")?;
            known(&repo).then_some(())?;
            let state = match record.get("state")?.as_str()? {
                "creating" => PlacementState::Creating,
                "ready" => PlacementState::Ready,
                _ => return None,
            };
            placements.push(PlacementRecord {
                thread: text(record, "thread")?,
                repo: RepoId(repo),
                path: PathBuf::from(text(record, "path")?),
                branch: text(record, "branch")?,
                base: text(record, "base")?,
                base_oid: text(record, "base_oid")?,
                state,
            });
        }
        let mut trusted_actions = BTreeMap::new();
        for (repo, hash) in item.get("trusted_actions")?.as_object()? {
            known(repo).then_some(())?;
            trusted_actions.insert(RepoId(repo.clone()), hash.as_str()?.to_string());
        }
        projects.push(Project {
            id: ProjectId(id),
            name: text(item, "name")?,
            repos,
            placements,
            trusted_actions,
        });
    }
    Some((next, projects))
}

fn free_aside(file: &Path) -> PathBuf {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let mut n = 1;
    loop {
        let aside = match n {
            1 => file.with_file_name(format!("{name}.corrupt")),
            n => file.with_file_name(format!("{name}.corrupt-{n}")),
        };
        if std::fs::symlink_metadata(&aside).is_err() {
            return aside;
        }
        n += 1;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryError {
    Io(String),
    NewerVersion(u64),
    UnknownProject,
    UnknownRepo,
    DuplicateRepo,
    NotAbsolute,
    NotUtf8Path,
}

impl std::fmt::Display for RegistryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(err) => write!(f, "the project list could not be read or saved: {err}"),
            Self::NewerVersion(v) => {
                write!(
                    f,
                    "the project list is version {v}, newer than this app reads"
                )
            }
            Self::UnknownProject => write!(f, "no such project"),
            Self::UnknownRepo => write!(f, "no such repository"),
            Self::DuplicateRepo => write!(f, "that repository is already in the project"),
            Self::NotAbsolute => write!(f, "the repository path is not absolute"),
            Self::NotUtf8Path => write!(f, "the repository path is not UTF-8"),
        }
    }
}

impl std::error::Error for RegistryError {}
