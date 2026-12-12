//! Named project actions (setup, teardown, run) from a JSON file in the
//! repository, `.axio/actions.json`. Reading the file never runs anything.
//! A file stays untrusted until the person approves its exact bytes, by
//! hash; any edit gives a new hash and so ends that trust. Even a trusted
//! action is only turned into an [`ActionPlan`]; the caller runs it.
//!
//! ```json
//! {
//!   "version": 1,
//!   "actions": [
//!     { "name": "install", "kind": "setup", "command": ["npm", "ci"],
//!       "cwd": "web", "env": { "CI": "1" } }
//!   ]
//! }
//! ```

use super::registry::{ProjectId, Registry, RegistryError, RepoId};
use super::{BindError, bound_worktree, hex};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

/// The action file, relative to a checkout's root.
pub const FILE_NAME: &str = ".axio/actions.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    Setup,
    Teardown,
    Run,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionSpec {
    pub name: String,
    pub kind: ActionKind,
    /// Program, then its arguments. Never passed through a shell.
    pub command: Vec<String>,
    /// Relative to the checkout; it may not leave it.
    pub cwd: String,
    pub env: Vec<(String, String)>,
}

/// A parsed action file and the hash of its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionFile {
    hash: String,
    actions: Vec<ActionSpec>,
}

impl ActionFile {
    pub fn hash(&self) -> &str {
        &self.hash
    }
    pub fn actions(&self) -> &[ActionSpec] {
        &self.actions
    }
}

/// Whether the file's exact bytes are approved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trust {
    Untrusted,
    Trusted,
    /// Another version was approved; this one is not.
    Changed,
}

/// What would run. Nothing here starts it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionPlan {
    pub name: String,
    pub kind: ActionKind,
    pub program: String,
    pub args: Vec<String>,
    /// Absolute, inside the checkout.
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    /// The approved file this plan came from.
    pub file_hash: String,
}

pub fn content_hash(bytes: &[u8]) -> String {
    hex(&axio_core::crypto::sha256(bytes))
}

/// Reads and parses `checkout`'s action file, if it has one. Runs nothing.
pub fn discover(checkout: &Path) -> Result<Option<ActionFile>, ActionError> {
    match std::fs::read(checkout.join(FILE_NAME)) {
        Ok(bytes) => parse(&bytes).map(Some),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(ActionError::Io(err.to_string())),
    }
}

pub fn parse(bytes: &[u8]) -> Result<ActionFile, ActionError> {
    let invalid = |why: &str| ActionError::Invalid(why.to_string());
    let value: Value = serde_json::from_slice(bytes).map_err(|e| invalid(&e.to_string()))?;
    let top = value.as_object().ok_or_else(|| invalid("not an object"))?;
    only_keys(top, &["version", "actions"])?;
    if top.get("version").and_then(Value::as_u64) != Some(1) {
        return Err(invalid("version is not 1"));
    }
    let list = top
        .get("actions")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("actions is not a list"))?;
    let mut actions: Vec<ActionSpec> = Vec::new();
    for item in list {
        let item = item
            .as_object()
            .ok_or_else(|| invalid("an action is not an object"))?;
        only_keys(item, &["name", "kind", "command", "cwd", "env"])?;
        let text = |key: &str| item.get(key).and_then(Value::as_str);
        let name = text("name")
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| invalid("an action has no name"))?;
        if actions.iter().any(|action| action.name == name) {
            return Err(invalid(&format!("{name} is named twice")));
        }
        let kind = match text("kind") {
            Some("setup") => ActionKind::Setup,
            Some("teardown") => ActionKind::Teardown,
            Some("run") => ActionKind::Run,
            _ => {
                return Err(invalid(&format!(
                    "{name}: kind is not setup, teardown or run"
                )));
            }
        };
        let command: Vec<String> = item
            .get("command")
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .map(|part| part.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or(None)
            .filter(|parts: &Vec<String>| {
                parts.first().is_some_and(|program| !program.is_empty())
                    && parts.iter().all(|part| !part.contains('\0'))
            })
            .ok_or_else(|| invalid(&format!("{name}: command is not a list of strings")))?;
        let cwd = match item.get("cwd") {
            None => ".".to_string(),
            Some(value) => value
                .as_str()
                .ok_or_else(|| invalid(&format!("{name}: cwd is not a string")))?
                .to_string(),
        };
        inside(&cwd).ok_or_else(|| ActionError::Escape(cwd.clone()))?;
        let mut env = Vec::new();
        if let Some(value) = item.get("env") {
            let map = value
                .as_object()
                .ok_or_else(|| invalid(&format!("{name}: env is not an object")))?;
            for (key, value) in map {
                let value = value
                    .as_str()
                    .filter(|value| !value.contains('\0'))
                    .ok_or_else(|| invalid(&format!("{name}: {key} is not a string")))?;
                if !env_key(key) {
                    return Err(invalid(&format!("{name}: {key} is not a variable name")));
                }
                env.push((key.clone(), value.to_string()));
            }
        }
        actions.push(ActionSpec {
            name: name.to_string(),
            kind,
            command,
            cwd,
            env,
        });
    }
    Ok(ActionFile {
        hash: content_hash(bytes),
        actions,
    })
}

fn only_keys(map: &serde_json::Map<String, Value>, allowed: &[&str]) -> Result<(), ActionError> {
    match map.keys().find(|key| !allowed.contains(&key.as_str())) {
        Some(key) => Err(ActionError::Invalid(format!("unknown field {key}"))),
        None => Ok(()),
    }
}

fn env_key(key: &str) -> bool {
    let mut chars = key.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `cwd` as plain names below the checkout, or `None` if it is absolute
/// or climbs out.
fn inside(cwd: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in Path::new(cwd).components() {
        match part {
            Component::Normal(name) => out.push(name),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

pub fn trust(
    registry: &Registry,
    project: &ProjectId,
    repo: &RepoId,
    file: &ActionFile,
) -> Result<Trust, RegistryError> {
    registry.repo(project, repo)?;
    Ok(match registry.project(project)?.trusted_actions.get(repo) {
        None => Trust::Untrusted,
        Some(hash) if hash == &file.hash => Trust::Trusted,
        Some(_) => Trust::Changed,
    })
}

/// The person approves these exact bytes for `repo`, in place of any
/// earlier approval. Saves the registry.
pub fn approve(
    registry: &mut Registry,
    project: &ProjectId,
    repo: &RepoId,
    file: &ActionFile,
) -> Result<(), RegistryError> {
    registry.repo(project, repo)?;
    registry
        .project_mut(project)?
        .trusted_actions
        .insert(repo.clone(), file.hash.clone());
    registry.save()
}

/// Reads `worktree`'s action file again and, if its bytes are the approved
/// ones, returns what action `name` would run there.
pub fn plan(
    registry: &Registry,
    project: &ProjectId,
    repo: &RepoId,
    worktree: &Path,
    name: &str,
) -> Result<ActionPlan, ActionError> {
    let checkout = bound_worktree(registry, project, repo, worktree)?.to_path_buf();
    let file = discover(&checkout)?.ok_or(ActionError::NoFile)?;
    match trust(registry, project, repo, &file).map_err(BindError::from)? {
        Trust::Trusted => {}
        Trust::Untrusted | Trust::Changed => return Err(ActionError::Untrusted),
    }
    let action = file
        .actions
        .iter()
        .find(|action| action.name == name)
        .ok_or_else(|| ActionError::NoAction(name.to_string()))?;
    let relative = inside(&action.cwd).ok_or_else(|| ActionError::Escape(action.cwd.clone()))?;
    let cwd = if relative.as_os_str().is_empty() {
        checkout.clone()
    } else {
        checkout.join(relative)
    };
    // A symlinked folder can point outside even when the names do not.
    let real_root = checkout
        .canonicalize()
        .map_err(|e| ActionError::Io(e.to_string()))?;
    let real_cwd = cwd
        .canonicalize()
        .map_err(|_| ActionError::NoCwd(action.cwd.clone()))?;
    if !real_cwd.starts_with(&real_root) {
        return Err(ActionError::Escape(action.cwd.clone()));
    }
    if !real_cwd.is_dir() {
        return Err(ActionError::NoCwd(action.cwd.clone()));
    }
    let (program, args) = action.command.split_first().ok_or(ActionError::NoFile)?;
    Ok(ActionPlan {
        name: action.name.clone(),
        kind: action.kind,
        program: program.clone(),
        args: args.to_vec(),
        cwd,
        env: action.env.clone(),
        file_hash: file.hash.clone(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionError {
    Io(String),
    Invalid(String),
    /// A cwd that is absolute or leaves the checkout.
    Escape(String),
    NoCwd(String),
    NoFile,
    NoAction(String),
    Untrusted,
    Bind(BindError),
}

impl From<BindError> for ActionError {
    fn from(value: BindError) -> Self {
        Self::Bind(value)
    }
}

impl std::fmt::Display for ActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(err) => write!(f, "{err}"),
            Self::Invalid(why) => write!(f, "{FILE_NAME} is not valid: {why}"),
            Self::Escape(cwd) => write!(f, "{cwd} is outside the checkout"),
            Self::NoCwd(cwd) => write!(f, "{cwd} is not a folder in the checkout"),
            Self::NoFile => write!(f, "this checkout has no {FILE_NAME}"),
            Self::NoAction(name) => write!(f, "no action named {name}"),
            Self::Untrusted => write!(f, "{FILE_NAME} is not approved in its current form"),
            Self::Bind(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for ActionError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_cwds_that_leave_the_checkout() {
        for cwd in ["..", "../outside", "web/../../x", "/etc"] {
            let text = format!(
                r#"{{"version":1,"actions":[{{"name":"a","kind":"run","command":["true"],"cwd":"{cwd}"}}]}}"#
            );
            assert_eq!(
                parse(text.as_bytes()),
                Err(ActionError::Escape(cwd.to_string())),
                "{cwd}"
            );
        }
        assert_eq!(inside("web/../api/."), Some(PathBuf::from("api")));
    }

    #[test]
    fn refuses_malformed_files() {
        let cases = [
            r#"{"version":2,"actions":[]}"#,
            r#"{"version":1,"actions":[{"name":"a","kind":"run","command":[]}]}"#,
            r#"{"version":1,"actions":[{"name":"a","kind":"run","command":"make"}]}"#,
            r#"{"version":1,"actions":[{"name":"a","kind":"build","command":["make"]}]}"#,
            r#"{"version":1,"actions":[{"name":"a","kind":"run","command":["make"],"shell":true}]}"#,
            r#"{"version":1,"actions":[{"name":"a","kind":"run","command":["make"],"env":{"A=B":"x"}}]}"#,
            r#"{"version":1,"actions":[{"name":"a","kind":"run","command":["x"]},{"name":"a","kind":"run","command":["y"]}]}"#,
        ];
        for case in cases {
            assert!(
                matches!(parse(case.as_bytes()), Err(ActionError::Invalid(_))),
                "{case}"
            );
        }
    }
}
