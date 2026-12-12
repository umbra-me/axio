use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BranchName(String);

impl BranchName {
    pub fn new(name: &str) -> Result<Self, PlanError> {
        if name.is_empty()
            || name.starts_with('-')
            || matches!(name, "HEAD" | "@")
            || name.ends_with('.')
            || name.contains("..")
            || name.contains("@{")
            || name
                .bytes()
                .any(|byte| byte.is_ascii_control() || b" ~^:?*[\\".contains(&byte))
            || name
                .split('/')
                .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
        {
            return Err(PlanError::InvalidBranch);
        }
        Ok(Self(name.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum PersonConfirmation {
    Confirmed,
}

#[derive(Debug)]
pub(crate) enum LocalCommand<'a> {
    Status,
    Stage(&'a [&'a [u8]]),
    Unstage(&'a [&'a [u8]]),
    Commit {
        paths: &'a [&'a [u8]],
        message: &'a str,
    },
    Discard {
        paths: &'a [&'a [u8]],
        confirmation: PersonConfirmation,
    },
    CreateBranch(&'a BranchName),
    SwitchBranch(&'a BranchName),
    DeleteBranch(&'a BranchName),
    Fetch,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum PlanError {
    EmptySelection,
    OverlappingPaths,
    InvalidPath,
    InvalidBranch,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GitPlan {
    root: PathBuf,
    args: Vec<OsString>,
    stdin: Option<Vec<u8>>,
}

impl GitPlan {
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn args(&self) -> &[OsString] {
        &self.args
    }

    pub fn stdin(&self) -> Option<&[u8]> {
        self.stdin.as_deref()
    }
}

impl LocalCommand<'_> {
    pub fn plan(self, root: &Path) -> Result<GitPlan, PlanError> {
        let (args, paths, stdin): (&[&str], _, _) = match self {
            Self::Status => (
                &[
                    "status",
                    "--porcelain=v2",
                    "-z",
                    "--branch",
                    "--ahead-behind",
                    "--untracked-files=all",
                    "--ignored",
                ],
                None,
                None,
            ),
            Self::Stage(paths) => (&["add", "--"], Some(paths), None),
            Self::Unstage(paths) => (&["reset", "--quiet", "--"], Some(paths), None),
            Self::Commit { paths, message } => (
                &["commit", "--only", "--file=-", "--"],
                Some(paths),
                Some(message.bytes().filter(|&byte| byte != 0).collect()),
            ),
            Self::Discard {
                paths,
                confirmation: PersonConfirmation::Confirmed,
            } => (&["restore", "--worktree", "--"], Some(paths), None),
            Self::CreateBranch(branch) => (&["branch", "--", branch.as_str()], None, None),
            Self::SwitchBranch(branch) => {
                (&["switch", "--no-guess", "--", branch.as_str()], None, None)
            }
            Self::DeleteBranch(branch) => {
                (&["branch", "--delete", "--", branch.as_str()], None, None)
            }
            Self::Fetch => (&["fetch"], None, None),
        };
        let mut args: Vec<_> = args.iter().map(OsString::from).collect();
        if let Some(paths) = paths {
            if paths.is_empty() {
                return Err(PlanError::EmptySelection);
            }
            let selected: HashSet<_> = paths.iter().copied().collect();
            for &path in paths {
                validate_path(path)?;
                if path
                    .iter()
                    .enumerate()
                    .any(|(index, &byte)| byte == b'/' && selected.contains(&path[..index]))
                {
                    return Err(PlanError::OverlappingPaths);
                }
                args.push(pathspec(b":(top,literal)", path, b"")?);
                // Git also includes descendants of a literal pathspec when
                // the selected file has become a directory.
                args.push(pathspec(b":(top,literal,exclude)", path, b"/")?);
            }
        }
        Ok(GitPlan {
            root: root.to_path_buf(),
            args,
            stdin,
        })
    }
}

fn validate_path(path: &[u8]) -> Result<(), PlanError> {
    if path.contains(&0)
        || path.split(|&byte| byte == b'/').any(|part| {
            part.is_empty() || matches!(part, b"." | b"..") || part.eq_ignore_ascii_case(b".git")
        })
    {
        return Err(PlanError::InvalidPath);
    }
    #[cfg(windows)]
    if path.iter().any(|byte| b"\\:".contains(byte))
        || path
            .split(|&byte| byte == b'/')
            .any(|part| part.ends_with(b".") || part.ends_with(b" "))
    {
        return Err(PlanError::InvalidPath);
    }

    Ok(())
}

fn pathspec(prefix: &[u8], path: &[u8], suffix: &[u8]) -> Result<OsString, PlanError> {
    let pattern = [prefix, path, suffix].concat();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(OsString::from_vec(pattern))
    }
    #[cfg(not(unix))]
    {
        // Git for Windows emits UTF-8, while process arguments use UTF-16.
        String::from_utf8(pattern)
            .map(OsString::from)
            .map_err(|_| PlanError::InvalidPath)
    }
}

pub(crate) trait GitRunner {
    /// Run Git from the plan's repository root, with English diagnostics and
    /// without inherited repository or pathspec overrides, and with stdin
    /// closed when the plan supplies no input.
    fn run(&mut self, plan: &GitPlan) -> std::io::Result<GitOutput>;
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct GitOutput {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum GitOutcome {
    Success,
    NothingToCommit,
    MergeConflict,
    NonFastForward,
    AuthNeeded,
    LockFilePresent,
    NotARepository,
    Failed,
}

impl GitOutput {
    pub fn outcome(&self) -> GitOutcome {
        if self.exit_code == Some(0) {
            return GitOutcome::Success;
        }
        let stderr = String::from_utf8_lossy(&self.stderr).to_ascii_lowercase();
        if stderr.contains("not a git repository") {
            GitOutcome::NotARepository
        } else if stderr.contains(".lock") && stderr.contains("file exists") {
            GitOutcome::LockFilePresent
        } else if [
            "authentication failed",
            "could not read username",
            "could not read password",
            "permission denied (publickey)",
        ]
        .iter()
        .any(|text| stderr.contains(text))
        {
            GitOutcome::AuthNeeded
        } else if stderr.contains("non-fast-forward") || stderr.contains("(fetch first)") {
            GitOutcome::NonFastForward
        } else if [
            "conflict (",
            "merge conflict",
            "unmerged files",
            " is unmerged",
            "cannot do a partial commit during a merge",
        ]
        .iter()
        .any(|text| stderr.contains(text))
        {
            GitOutcome::MergeConflict
        } else if nothing_to_commit(&stderr)
            || (self.exit_code == Some(1)
                && nothing_to_commit(&String::from_utf8_lossy(&self.stdout)))
        {
            GitOutcome::NothingToCommit
        } else {
            GitOutcome::Failed
        }
    }
}

fn nothing_to_commit(output: &str) -> bool {
    output.lines().any(|line| {
        line.starts_with("nothing to commit") || line.starts_with("no changes added to commit")
    })
}
