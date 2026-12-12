//! Git behind a trait. The real one starts `git -C <dir> <args...>` from an
//! argument vector, never a shell string, with a fixed environment, a
//! deadline and a cap on what it reads back. Every read here is local: no
//! call fetches, so ahead and behind count against refs already on disk.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// One finished `git` run, whatever its exit code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitOutput {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl GitOutput {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// Runs `git` in `dir`. `args` start at the subcommand (or at `-c` pairs).
pub trait Git {
    fn run(&self, dir: &Path, args: &[&str]) -> Result<GitOutput, GitError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GitLimits {
    pub timeout: Duration,
    /// Most bytes read from stdout, and separately from stderr.
    pub max_output: usize,
}

impl Default for GitLimits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(120),
            max_output: 32 << 20,
        }
    }
}

/// The `git` on `PATH`.
#[derive(Clone, Debug)]
pub struct ProcessGit {
    program: PathBuf,
    limits: GitLimits,
    home: Option<PathBuf>,
}

impl ProcessGit {
    pub fn new(limits: GitLimits) -> Self {
        Self {
            program: PathBuf::from("git"),
            limits,
            home: None,
        }
    }

    /// Reads no system config, and takes `home` as the home folder, so
    /// tests never see the person's own git config.
    #[cfg(test)]
    pub(crate) fn with_home(home: &Path) -> Self {
        Self {
            home: Some(home.to_path_buf()),
            ..Self::default()
        }
    }
}

impl Default for ProcessGit {
    fn default() -> Self {
        Self::new(GitLimits::default())
    }
}

/// Variables that would point git at another repository, index or config,
/// or start a program of their own; the run never inherits them.
const CLEARED: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_EXTERNAL_DIFF",
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "GIT_PREFIX",
    "GIT_QUARANTINE_PATH",
    "GIT_TRACE",
];

const FIXED: &[(&str, &str)] = &[
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GCM_INTERACTIVE", "never"),
    ("GIT_PAGER", "cat"),
    ("PAGER", "cat"),
    // Reads must not take the index lock a running agent may need.
    ("GIT_OPTIONAL_LOCKS", "0"),
    // Messages in one language, since some errors are matched.
    ("LC_ALL", "C"),
    ("LANGUAGE", "C"),
];

impl Git for ProcessGit {
    fn run(&self, dir: &Path, args: &[&str]) -> Result<GitOutput, GitError> {
        let mut cmd = Command::new(&self.program);
        cmd.arg("-C").arg(dir).args(args);
        for name in CLEARED {
            cmd.env_remove(name);
        }
        for (name, value) in FIXED {
            cmd.env(name, value);
        }
        if let Some(home) = &self.home {
            cmd.env("HOME", home)
                .env("USERPROFILE", home)
                .env("XDG_CONFIG_HOME", home.join(".config"))
                .env("GIT_CONFIG_GLOBAL", home.join(".gitconfig"))
                .env("GIT_CONFIG_NOSYSTEM", "1");
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // Its own group, so a timeout also ends the hooks git started.
            cmd.process_group(0);
        }
        let mut child = cmd.spawn().map_err(|e| GitError::Spawn(e.to_string()))?;
        let (tx, rx) = mpsc::channel();
        let cap = self.limits.max_output;
        let pipes: [Option<Box<dyn Read + Send>>; 2] = [
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        ];
        for (index, pipe) in pipes.into_iter().enumerate() {
            let tx = tx.clone();
            let pipe = pipe.ok_or_else(|| GitError::Spawn("no pipe".into()))?;
            std::thread::spawn(move || {
                let _ = tx.send((index, read_capped(pipe, cap)));
            });
        }
        let deadline = Instant::now() + self.limits.timeout;
        let mut got: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
        for _ in 0..2 {
            let left = deadline.saturating_duration_since(Instant::now());
            let failure = match rx.recv_timeout(left) {
                Ok((index, Ok(Some(bytes)))) => {
                    got[index] = bytes;
                    continue;
                }
                Ok((_, Ok(None))) => GitError::OutputTooLarge,
                Ok((_, Err(err))) => GitError::Spawn(err.to_string()),
                Err(_) => GitError::Timeout,
            };
            axio_core::process::kill(&mut child);
            let _ = child.wait();
            return Err(failure);
        }
        let status = child.wait().map_err(|e| GitError::Spawn(e.to_string()))?;
        let [stdout, stderr] = got;
        Ok(GitOutput {
            code: status.code(),
            stdout,
            stderr,
        })
    }
}

/// The whole stream, or `None` once it passes `cap` bytes.
fn read_capped(pipe: impl Read, cap: usize) -> std::io::Result<Option<Vec<u8>>> {
    let mut buf = Vec::new();
    pipe.take(cap as u64 + 1).read_to_end(&mut buf)?;
    Ok((buf.len() <= cap).then_some(buf))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitError {
    /// `git` did not start, or its pipes failed.
    Spawn(String),
    Timeout,
    OutputTooLarge,
    /// `git` ran and exited non-zero.
    Failed {
        code: Option<i32>,
        stderr: String,
    },
    /// Output this module could not read.
    Parse(String),
    /// A ref name or path that is not passed to git: it starts with `-`,
    /// holds a control character, or is not UTF-8.
    BadArgument(String),
}

impl std::fmt::Display for GitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn(err) => write!(f, "git did not run: {err}"),
            Self::Timeout => write!(f, "git took too long"),
            Self::OutputTooLarge => write!(f, "git printed more than this app reads"),
            Self::Failed { stderr, .. } => write!(f, "git failed: {}", stderr.trim()),
            Self::Parse(what) => write!(f, "unexpected git output: {what}"),
            Self::BadArgument(arg) => write!(f, "refused to pass {arg:?} to git"),
        }
    }
}

impl std::error::Error for GitError {}

/// Runs and requires exit 0; stdout as text.
pub(crate) fn run_ok(git: &impl Git, dir: &Path, args: &[&str]) -> Result<String, GitError> {
    let out = git.run(dir, args)?;
    if !out.success() {
        return Err(GitError::Failed {
            code: out.code,
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A ref or revision the caller chose, checked before it reaches git's
/// argument list, where a leading `-` would read as an option.
pub(crate) fn check_ref(name: &str) -> Result<&str, GitError> {
    if name.is_empty()
        || name.starts_with('-')
        || name.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(GitError::BadArgument(name.to_string()));
    }
    Ok(name)
}

pub(crate) fn path_arg(path: &Path) -> Result<&str, GitError> {
    let text = path
        .to_str()
        .ok_or_else(|| GitError::BadArgument(path.to_string_lossy().into_owned()))?;
    if text.starts_with('-') {
        return Err(GitError::BadArgument(text.to_string()));
    }
    Ok(text)
}

/// One changed tracked path, from `git status --porcelain=v2`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathChange {
    pub path: String,
    /// The path before a rename or copy.
    pub from: Option<String>,
    /// Staged and unstaged letters (`.` for none), as git prints them.
    pub staged: char,
    pub unstaged: char,
    pub conflicted: bool,
}

/// A checkout's state, read without fetching.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// `None` before the first commit.
    pub head: Option<String>,
    /// `None` when detached.
    pub branch: Option<String>,
    pub upstream: Option<String>,
    /// Counted against the upstream's ref as last fetched.
    pub ahead: u32,
    pub behind: u32,
    pub changes: Vec<PathChange>,
    pub untracked: Vec<String>,
}

impl Status {
    pub fn is_dirty(&self) -> bool {
        !self.changes.is_empty() || !self.untracked.is_empty()
    }
}

pub(crate) const STATUS_ARGS: &[&str] = &[
    "status",
    "--porcelain=v2",
    "--branch",
    "-z",
    "--untracked-files=all",
    "--ignore-submodules=none",
];

pub fn status(git: &impl Git, dir: &Path) -> Result<Status, GitError> {
    parse_status(&run_ok(git, dir, STATUS_ARGS)?)
}

pub(crate) fn parse_status(text: &str) -> Result<Status, GitError> {
    let mut status = Status::default();
    let mut records = text.split('\0');
    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        let bad = || GitError::Parse(record.to_string());
        if let Some(header) = record.strip_prefix("# ") {
            let (key, value) = header.split_once(' ').ok_or_else(bad)?;
            match key {
                "branch.oid" if value != "(initial)" => status.head = Some(value.into()),
                "branch.head" if value != "(detached)" => status.branch = Some(value.into()),
                "branch.upstream" => status.upstream = Some(value.into()),
                "branch.ab" => {
                    let (ahead, behind) = value.split_once(' ').ok_or_else(bad)?;
                    status.ahead = ahead.trim_start_matches('+').parse().map_err(|_| bad())?;
                    status.behind = behind.trim_start_matches('-').parse().map_err(|_| bad())?;
                }
                _ => {}
            }
            continue;
        }
        let (kind, rest) = record.split_at(1);
        let fields = |n: usize| -> Result<Vec<&str>, GitError> {
            let parts: Vec<&str> = rest.trim_start_matches(' ').splitn(n, ' ').collect();
            if parts.len() == n {
                Ok(parts)
            } else {
                Err(bad())
            }
        };
        let letters = |xy: &str| -> Result<(char, char), GitError> {
            let mut chars = xy.chars();
            match (chars.next(), chars.next(), chars.next()) {
                (Some(x), Some(y), None) => Ok((x, y)),
                _ => Err(bad()),
            }
        };
        match kind {
            "1" => {
                let parts = fields(8)?;
                let (staged, unstaged) = letters(parts[0])?;
                status.changes.push(PathChange {
                    path: parts[7].into(),
                    from: None,
                    staged,
                    unstaged,
                    conflicted: false,
                });
            }
            "2" => {
                let parts = fields(9)?;
                let (staged, unstaged) = letters(parts[0])?;
                let from = records.next().ok_or_else(bad)?;
                status.changes.push(PathChange {
                    path: parts[8].into(),
                    from: Some(from.into()),
                    staged,
                    unstaged,
                    conflicted: false,
                });
            }
            "u" => {
                let parts = fields(10)?;
                let (staged, unstaged) = letters(parts[0])?;
                status.changes.push(PathChange {
                    path: parts[9].into(),
                    from: None,
                    staged,
                    unstaged,
                    conflicted: true,
                });
            }
            "?" => status.untracked.push(rest.trim_start_matches(' ').into()),
            "!" => {}
            _ => return Err(bad()),
        }
    }
    Ok(status)
}

/// Commits `HEAD` has that `against` lacks, and the reverse, from refs on
/// disk. `against` is a local ref such as a base branch.
pub fn ahead_behind(git: &impl Git, dir: &Path, against: &str) -> Result<(u32, u32), GitError> {
    let range = format!("HEAD...{}", check_ref(against)?);
    let text = run_ok(git, dir, &["rev-list", "--left-right", "--count", &range])?;
    let bad = || GitError::Parse(text.clone());
    let (ahead, behind) = text.trim().split_once('\t').ok_or_else(bad)?;
    Ok((
        ahead.parse().map_err(|_| bad())?,
        behind.parse().map_err(|_| bad())?,
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Branch {
    pub name: String,
    pub oid: String,
    pub upstream: Option<String>,
    /// Checked out in the checkout it was read from.
    pub current: bool,
}

/// Local branches, by name.
pub fn branches(git: &impl Git, dir: &Path) -> Result<Vec<Branch>, GitError> {
    let text = run_ok(
        git,
        dir,
        &[
            "for-each-ref",
            "--format=%(refname:short)%00%(objectname)%00%(upstream:short)%00%(HEAD)",
            "refs/heads/",
        ],
    )?;
    let mut out = Vec::new();
    for line in text.lines().filter(|line| !line.is_empty()) {
        let parts: Vec<&str> = line.split('\0').collect();
        let [name, oid, upstream, head] = parts[..] else {
            return Err(GitError::Parse(line.to_string()));
        };
        out.push(Branch {
            name: name.into(),
            oid: oid.into(),
            upstream: (!upstream.is_empty()).then(|| upstream.into()),
            current: head == "*",
        });
    }
    Ok(out)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorktreeEntry {
    pub path: PathBuf,
    pub head: Option<String>,
    /// Short name; `None` when detached or bare.
    pub branch: Option<String>,
    pub bare: bool,
    pub locked: bool,
    pub prunable: bool,
}

/// Every worktree of the repository `dir` belongs to, the primary first.
pub fn worktrees(git: &impl Git, dir: &Path) -> Result<Vec<WorktreeEntry>, GitError> {
    parse_worktrees(&run_ok(
        git,
        dir,
        &["worktree", "list", "--porcelain", "-z"],
    )?)
}

pub(crate) fn parse_worktrees(text: &str) -> Result<Vec<WorktreeEntry>, GitError> {
    let mut out: Vec<WorktreeEntry> = Vec::new();
    let mut current: Option<WorktreeEntry> = None;
    for field in text.split('\0') {
        if field.is_empty() {
            out.extend(current.take());
            continue;
        }
        let (key, value) = field.split_once(' ').unwrap_or((field, ""));
        if key == "worktree" {
            out.extend(current.take());
            current = Some(WorktreeEntry {
                path: PathBuf::from(value),
                ..WorktreeEntry::default()
            });
            continue;
        }
        let entry = current
            .as_mut()
            .ok_or_else(|| GitError::Parse(field.to_string()))?;
        match key {
            "HEAD" => entry.head = Some(value.into()),
            "branch" => {
                entry.branch = Some(value.strip_prefix("refs/heads/").unwrap_or(value).into())
            }
            "bare" => entry.bare = true,
            "locked" => entry.locked = true,
            "prunable" => entry.prunable = true,
            _ => {}
        }
    }
    out.extend(current);
    Ok(out)
}

/// The commit `rev` names, or `None` if it names none.
pub(crate) fn resolve_commit(
    git: &impl Git,
    dir: &Path,
    rev: &str,
) -> Result<Option<String>, GitError> {
    let spec = format!("{}^{{commit}}", check_ref(rev)?);
    let out = git.run(dir, &["rev-parse", "--verify", "--quiet", &spec])?;
    match out.code {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
        )),
        Some(1) => Ok(None),
        code => Err(GitError::Failed {
            code,
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }),
    }
}

/// The tip of local branch `name`, if there is one.
pub(crate) fn branch_tip(
    git: &impl Git,
    dir: &Path,
    name: &str,
) -> Result<Option<String>, GitError> {
    resolve_commit(git, dir, &format!("refs/heads/{}", check_ref(name)?))
}

/// What attaching a repository records: its default branch and remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoIdentity {
    pub default_branch: String,
    pub remote: Option<String>,
}

/// Reads, without fetching, the remote (`origin` if there is one, else the
/// first) and the default branch: the remote's `HEAD` as last recorded,
/// else the branch checked out. `root` has to be the top of a checkout.
pub fn read_repo_identity(git: &impl Git, root: &Path) -> Result<RepoIdentity, GitError> {
    let top = run_ok(git, root, &["rev-parse", "--show-toplevel"])?;
    if !crate::projects::same_path(Path::new(top.trim()), root) {
        return Err(GitError::BadArgument(format!(
            "{} is inside a repository, not its top",
            root.display()
        )));
    }
    let remotes = run_ok(git, root, &["remote"])?;
    let remotes: Vec<&str> = remotes.lines().filter(|line| !line.is_empty()).collect();
    let remote = remotes
        .iter()
        .find(|name| **name == "origin")
        .or(remotes.first())
        .map(|name| name.to_string());
    let symbolic = |name: &str| -> Result<Option<String>, GitError> {
        let out = git.run(root, &["symbolic-ref", "--quiet", "--short", name])?;
        Ok(out
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .filter(|text| !text.is_empty()))
    };
    let from_remote = match &remote {
        Some(remote) => symbolic(&format!("refs/remotes/{remote}/HEAD"))?
            .and_then(|full| full.strip_prefix(&format!("{remote}/")).map(String::from)),
        None => None,
    };
    let default_branch = match from_remote {
        Some(branch) => branch,
        None => symbolic("HEAD")?
            .ok_or_else(|| GitError::Parse("HEAD is detached and no remote HEAD".into()))?,
    };
    Ok(RepoIdentity {
        default_branch,
        remote,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_v2_status() {
        let text = "# branch.oid 1111\0# branch.head main\0# branch.upstream origin/main\0\
                    # branch.ab +2 -1\0\
                    1 .M N... 100644 100644 100644 aaaa aaaa src/a b.rs\0\
                    2 R. N... 100644 100644 100644 bbbb bbbb R100 new.rs\0old.rs\0\
                    u UU N... 100644 100644 100644 100644 cccc dddd eeee both.rs\0\
                    ? notes/new file.txt\0! target/x\0";
        let status = parse_status(text).unwrap();
        assert_eq!(status.head.as_deref(), Some("1111"));
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert_eq!(status.upstream.as_deref(), Some("origin/main"));
        assert_eq!((status.ahead, status.behind), (2, 1));
        assert_eq!(status.changes.len(), 3);
        assert_eq!(status.changes[0].path, "src/a b.rs");
        assert_eq!(
            (status.changes[0].staged, status.changes[0].unstaged),
            ('.', 'M')
        );
        assert_eq!(status.changes[1].from.as_deref(), Some("old.rs"));
        assert!(status.changes[2].conflicted);
        assert_eq!(status.untracked, ["notes/new file.txt"]);
    }

    #[test]
    fn parses_an_unborn_detached_status() {
        let status = parse_status("# branch.oid (initial)\0# branch.head (detached)\0").unwrap();
        assert_eq!(status, Status::default());
    }

    #[test]
    fn parses_worktree_list() {
        let text = "worktree /r\0HEAD 1111\0branch refs/heads/main\0\0\
                    worktree /w/t1\0HEAD 2222\0detached\0locked\0\0";
        let list = parse_worktrees(text).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].branch.as_deref(), Some("main"));
        assert_eq!(list[1].path, PathBuf::from("/w/t1"));
        assert_eq!(list[1].branch, None);
        assert!(list[1].locked);
    }

    #[test]
    fn refuses_option_like_refs() {
        assert!(check_ref("--upload-pack=x").is_err());
        assert!(check_ref("main branch").is_err());
        assert!(check_ref("").is_err());
        assert_eq!(check_ref("origin/main"), Ok("origin/main"));
    }

    #[test]
    fn caps_output() {
        let git = ProcessGit::new(GitLimits {
            timeout: Duration::from_secs(60),
            max_output: 4,
        });
        let err = git.run(Path::new("."), &["--version"]).unwrap_err();
        assert_eq!(err, GitError::OutputTooLarge);
    }

    #[test]
    fn times_out() {
        // A zero deadline has passed before git can print anything.
        let git = ProcessGit::new(GitLimits {
            timeout: Duration::ZERO,
            max_output: 1 << 20,
        });
        let err = git.run(Path::new("."), &["--version"]).unwrap_err();
        assert_eq!(err, GitError::Timeout);
    }
}
