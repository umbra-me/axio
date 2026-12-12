use super::command::*;
use super::forge::*;
use super::status::*;
use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

const OID: &[u8] = b"1111111111111111111111111111111111111111";
const TRACKED: &[u8] = b"100644 100644 100644 1111111111111111111111111111111111111111 2222222222222222222222222222222222222222 ";
const CONFLICT: &[u8] = b"100644 100644 100644 100644 1111111111111111111111111111111111111111 2222222222222222222222222222222222222222 3333333333333333333333333333333333333333 ";

#[test]
fn parses_branch_and_each_status_record_without_decoding_paths() {
    let input = [
        b"# branch.oid ".as_slice(),
        OID,
        b"\0# branch.head topic\0# branch.upstream origin/topic\0# branch.ab +12 -3\0",
        b"# extension spare\0",
        b"1 AM N... ",
        TRACKED,
        b"-new name\n\xff\0",
        b"2 R. N... ",
        TRACKED,
        b"R100 moved\0old\nname\0",
        b"2 .C SC.U ",
        TRACKED,
        b"C84 copy\0 source\0",
        b"u UU N... ",
        CONFLICT,
        b"conflict\0? fresh\0! cache/\0",
    ]
    .concat();
    let status = Status::parse(&input).unwrap();
    assert_eq!(status.branch.oid.as_deref(), Some(OID));
    assert_eq!(status.branch.head, BranchHead::Named(b"topic".to_vec()));
    assert_eq!(
        status.branch.upstream.as_deref(),
        Some(b"origin/topic".as_slice())
    );
    assert_eq!(
        status.branch.divergence,
        Some(Divergence {
            ahead: 12,
            behind: 3
        })
    );
    assert_eq!(
        status.entries,
        [
            Entry::Ordinary {
                path: b"-new name\n\xff".to_vec(),
                changes: Changes {
                    staged: Change::Added,
                    unstaged: Change::Modified
                },
            },
            Entry::RenamedOrCopied {
                path: b"moved".to_vec(),
                original: b"old\nname".to_vec(),
                kind: MoveKind::Rename,
                similarity: 100,
                changes: Changes {
                    staged: Change::Renamed,
                    unstaged: Change::Unchanged
                },
            },
            Entry::RenamedOrCopied {
                path: b"copy".to_vec(),
                original: b" source".to_vec(),
                kind: MoveKind::Copy,
                similarity: 84,
                changes: Changes {
                    staged: Change::Unchanged,
                    unstaged: Change::Copied
                },
            },
            Entry::Unmerged {
                path: b"conflict".to_vec(),
                conflict: Conflict::BothModified
            },
            Entry::Untracked {
                path: b"fresh".to_vec()
            },
            Entry::Ignored {
                path: b"cache/".to_vec()
            },
        ]
    );
}

const INITIAL: &[u8] = b"# branch.oid (initial)\0# branch.head main\0";

#[test]
fn parses_unborn_and_detached_branches() {
    let unborn = Status::parse(INITIAL).unwrap().branch;
    assert_eq!(unborn.oid, None);
    assert_eq!(unborn.head, BranchHead::Named(b"main".to_vec()));
    assert_eq!(unborn.upstream, None);
    assert_eq!(unborn.divergence, None);

    let input = [
        b"# branch.oid ".as_slice(),
        OID,
        b"\0# branch.head (detached)\0",
    ]
    .concat();
    let detached = Status::parse(&input).unwrap().branch;
    assert_eq!(detached.head, BranchHead::Detached);
    assert_eq!(detached.oid.as_deref(), Some(OID));

    let input = [
        b"# branch.oid ".as_slice(),
        OID,
        b"\0# branch.head topic\0# branch.upstream origin/topic\0# branch.ab +? -?\0",
    ]
    .concat();
    let unknown = Status::parse(&input).unwrap().branch;
    assert_eq!(unknown.divergence, None);
    assert_eq!(
        unknown.upstream.as_deref(),
        Some(b"origin/topic".as_slice())
    );
}

#[test]
fn rejects_malformed_records_and_missing_nul_or_original_path() {
    for tail in [
        b"? no terminator".as_slice(),
        b"? \0",
        b"x unknown\0",
        b"1 M. N... missing\0",
        b"1 X. N... 100644\0",
        b"u UU N... missing\0",
        b"# branch.head again\0",
        b"# branch.ab +2 --4\0",
        b"# branch.ab +2 -4\0",
        b"\0",
    ] {
        assert!(
            Status::parse(&[INITIAL, tail].concat()).is_err(),
            "{tail:?}"
        );
    }
    for record in [
        [b"2 R. N... ".as_slice(), TRACKED, b"R100 other\0"].concat(),
        [b"2 R. N... ", TRACKED, b"R100 other\0source"].concat(),
        [b"2 R. N... ", TRACKED, b"R100 other\0\0"].concat(),
        [b"2 R. N... ", TRACKED, b"R101 other\0source\0"].concat(),
        [b"1 M. Q... ", TRACKED, b"other\0"].concat(),
        [b"1 M. N... ", TRACKED, b"\0"].concat(),
    ] {
        assert!(
            Status::parse(&[INITIAL, &record].concat()).is_err(),
            "{record:?}"
        );
    }
    assert!(Status::parse(b"").is_err());
    assert!(Status::parse(b"# branch.oid (initial)\0").is_err());
}

#[derive(Default)]
struct FakeRunner {
    plans: Vec<GitPlan>,
}

impl GitRunner for FakeRunner {
    fn run(&mut self, plan: &GitPlan) -> io::Result<GitOutput> {
        self.plans.push(plan.clone());
        Ok(GitOutput {
            exit_code: Some(0),
            stdout: INITIAL.to_vec(),
            stderr: Vec::new(),
        })
    }
}

#[test]
fn runner_records_local_commands_and_commit_message_is_only_on_stdin() {
    let root = Path::new("fixture-repository");
    let paths = [b"-one \n".as_slice(), b"look[1]"];
    let specs = [
        ":(top,literal)-one \n",
        ":(top,literal,exclude)-one \n/",
        ":(top,literal)look[1]",
        ":(top,literal,exclude)look[1]/",
    ];
    let branch = BranchName::new("feature/docs").unwrap();
    let mut runner = FakeRunner::default();
    for (command, expected, input) in [
        (
            LocalCommand::Status,
            &[
                "status",
                "--porcelain=v2",
                "-z",
                "--branch",
                "--ahead-behind",
                "--untracked-files=all",
                "--ignored",
            ][..],
            None,
        ),
        (LocalCommand::Stage(&paths), &["add", "--"], None),
        (
            LocalCommand::Unstage(&paths),
            &["reset", "--quiet", "--"],
            None,
        ),
        (
            LocalCommand::Commit {
                paths: &paths,
                message: "--option\0\n\nBody",
            },
            &["commit", "--only", "--file=-", "--"],
            Some(b"--option\n\nBody".as_slice()),
        ),
        (
            LocalCommand::Discard {
                paths: &paths,
                confirmation: PersonConfirmation::Confirmed,
            },
            &["restore", "--worktree", "--"],
            None,
        ),
        (
            LocalCommand::CreateBranch(&branch),
            &["branch", "--", "feature/docs"],
            None,
        ),
        (
            LocalCommand::SwitchBranch(&branch),
            &["switch", "--no-guess", "--", "feature/docs"],
            None,
        ),
        (
            LocalCommand::DeleteBranch(&branch),
            &["branch", "--delete", "--", "feature/docs"],
            None,
        ),
        (LocalCommand::Fetch, &["fetch"], None),
    ] {
        let plan = command.plan(root).unwrap();
        let output = runner.run(&plan).unwrap();
        assert_eq!(output.outcome(), GitOutcome::Success);
        assert_eq!(plan.root(), root);
        let mut expected: Vec<_> = expected.iter().map(OsString::from).collect();
        if expected.last().is_some_and(|arg| arg == "--") {
            expected.extend(specs.map(OsString::from));
        }
        assert_eq!(plan.args(), expected);
        assert_eq!(plan.stdin(), input);
        assert_eq!(runner.plans.last(), Some(&plan));
    }
    assert_eq!(runner.plans.len(), 9);
}

#[test]
fn rejects_empty_or_escaping_selections_and_invalid_refs() {
    let root = Path::new("fixture-repository");
    for path in [
        b"".as_slice(),
        b".",
        b"..",
        b"/elsewhere",
        b"parent/../elsewhere",
        b"parent/./file",
        b"parent//file",
        b"folder/",
        b"nul\0byte",
    ] {
        assert_eq!(
            LocalCommand::Stage(&[path]).plan(root),
            Err(PlanError::InvalidPath)
        );
    }
    assert_eq!(
        LocalCommand::Commit {
            paths: &[],
            message: "message"
        }
        .plan(root),
        Err(PlanError::EmptySelection),
    );
    assert_eq!(
        LocalCommand::Stage(&[b"one", b"one/child"]).plan(root),
        Err(PlanError::OverlappingPaths),
    );
    for branch in [
        "",
        "-x",
        "--upload-pack=remote",
        "topic\0x",
        "@{-1}",
        "one..two",
        "HEAD",
        "a/b.lock",
        "a//b",
        "a~2",
    ] {
        assert_eq!(
            BranchName::new(branch),
            Err(PlanError::InvalidBranch),
            "{branch}"
        );
    }
}

#[test]
fn preserves_utf8_in_command_arguments() {
    let root = Path::new("fixture-repository");
    let plan = LocalCommand::Stage(&["café".as_bytes()])
        .plan(root)
        .unwrap();
    let pattern = plan.args()[2].to_str().unwrap();
    assert_eq!(pattern, ":(top,literal)café");
}

#[cfg(unix)]
#[test]
fn passes_non_utf8_paths_losslessly() {
    use std::os::unix::ffi::OsStrExt;
    let plan = LocalCommand::Stage(&[b"folder/\xff"])
        .plan(Path::new("fixture-repository"))
        .unwrap();
    assert_eq!(plan.args()[2].as_bytes(), b":(top,literal)folder/\xff");
}

#[cfg(windows)]
#[test]
fn rejects_windows_drive_and_traversal_aliases() {
    for path in [
        b"C:/outside".as_slice(),
        b"dir\\..\\other",
        b"dir/.. /other",
        b"dir/.../other",
        b"file:stream",
        b"dir/\xff",
    ] {
        assert_eq!(
            LocalCommand::Stage(&[path]).plan(Path::new("fixture-repository")),
            Err(PlanError::InvalidPath),
            "{path:?}",
        );
    }
}

#[test]
fn maps_exit_status_and_git_diagnostics() {
    for (code, stderr, expected) in [
        (
            Some(0),
            "warning: authentication failed previously",
            GitOutcome::Success,
        ),
        (
            Some(1),
            "nothing to commit on the selected paths",
            GitOutcome::NothingToCommit,
        ),
        (
            Some(1),
            "CONFLICT (content): Merge conflict in note",
            GitOutcome::MergeConflict,
        ),
        (
            Some(128),
            "fatal: cannot do a partial commit during a merge.",
            GitOutcome::MergeConflict,
        ),
        (
            Some(1),
            "! [rejected] topic -> topic (non-fast-forward)",
            GitOutcome::NonFastForward,
        ),
        (
            Some(128),
            "fatal: Authentication failed for example",
            GitOutcome::AuthNeeded,
        ),
        (
            Some(128),
            "fatal: Unable to create '/repo/.git/index.lock': File exists.",
            GitOutcome::LockFilePresent,
        ),
        (
            Some(128),
            "fatal: not a git repository (or any parent directory)",
            GitOutcome::NotARepository,
        ),
        (Some(1), "other diagnostic", GitOutcome::Failed),
        (None, "", GitOutcome::Failed),
    ] {
        let output = GitOutput {
            exit_code: code,
            stderr: stderr.as_bytes().to_vec(),
            stdout: Vec::new(),
        };
        assert_eq!(output.outcome(), expected);
    }
    let output = GitOutput {
        exit_code: Some(1),
        stderr: Vec::new(),
        stdout: b"On branch fixture\nnothing to commit, working tree clean\n".to_vec(),
    };
    assert_eq!(output.outcome(), GitOutcome::NothingToCommit);
}

#[test]
fn remote_replies_require_a_confirmed_request_and_match_its_operation_and_id() {
    let repository = "sample/project";
    let topic = BranchName::new("feature/docs").unwrap();
    let base = BranchName::new("main").unwrap();
    let push = RemoteAction::Push {
        remote: "origin".into(),
        branch: topic.clone(),
    };
    let create = RemoteAction::CreatePullRequest {
        repository: repository.into(),
        head: topic,
        base,
        title: "Add sample".into(),
        body: "Fixture body".into(),
    };
    let merge = RemoteAction::MergePullRequest {
        repository: repository.into(),
        number: 17,
    };
    for (action, reply) in [
        (push, ForgeOutcome::Pushed),
        (
            create.clone(),
            ForgeOutcome::PullRequestCreated { number: 17 },
        ),
        (merge.clone(), ForgeOutcome::PullRequestMerged),
        (merge.clone(), ForgeOutcome::Rejected(ForgeError::Conflict)),
        (
            create.clone(),
            ForgeOutcome::Rejected(ForgeError::AuthNeeded),
        ),
    ] {
        let request = action.clone().confirm(42, PersonConfirmation::Confirmed);
        assert_eq!(request.action(), &action);
        assert_eq!(request.id(), 42);
        assert_eq!(
            request.finish(ForgeReply {
                request_id: 42,
                outcome: reply.clone()
            }),
            Ok(reply)
        );
    }
    let request = create.confirm(42, PersonConfirmation::Confirmed);
    assert_eq!(
        request.finish(ForgeReply {
            request_id: 41,
            outcome: ForgeOutcome::PullRequestCreated { number: 17 }
        }),
        Err(ReplyMismatch::RequestId)
    );
    let request = merge.confirm(42, PersonConfirmation::Confirmed);
    assert_eq!(
        request.finish(ForgeReply {
            request_id: 42,
            outcome: ForgeOutcome::Pushed
        }),
        Err(ReplyMismatch::Operation)
    );
}

struct TempRepo(std::path::PathBuf);

impl TempRepo {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "axio-git-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("create temp repo: {err}"),
            }
        }
    }

    fn git(&self) -> std::process::Command {
        let mut command = std::process::Command::new("git");
        command.env_clear();
        for name in ["PATH", "SYSTEMROOT"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("XDG_CONFIG_HOME", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.0.join("unused-gitconfig"))
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C");
        command
    }

    fn checked(&self, args: &[&str]) -> Vec<u8> {
        let output = self.git().args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

impl GitRunner for TempRepo {
    fn run(&mut self, plan: &GitPlan) -> io::Result<GitOutput> {
        use std::io::Write;
        use std::process::Stdio;
        assert_eq!(plan.root(), self.0);
        let mut process = self
            .git()
            .args(plan.args())
            .stdin(if plan.stdin().is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(input) = plan.stdin() {
            process.stdin.take().unwrap().write_all(input)?;
        }
        let output = process.wait_with_output()?;
        Ok(GitOutput {
            exit_code: output.status.code(),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }
}

#[test]
fn real_git_commits_only_selected_paths_and_preserves_the_rest_of_the_index() {
    let mut repo = TempRepo::new();
    match repo.git().arg("--version").output() {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return,
        result => assert!(result.unwrap().status.success()),
    }
    repo.checked(&["init", "--initial-branch=main"]);
    repo.checked(&["config", "user.name", "Fixture"]);
    repo.checked(&["config", "user.email", "fixture@example.invalid"]);
    repo.checked(&["config", "core.hooksPath", "disabled-hooks"]);
    for path in ["-selected[1].txt", "-selected1.txt", "staged.txt"] {
        std::fs::write(repo.0.join(path), "before\n").unwrap();
    }
    #[cfg(unix)]
    let lookalike = repo.0.join(r"./\-selected\[1].txt");
    #[cfg(unix)]
    std::fs::write(&lookalike, "before\n").unwrap();
    std::fs::create_dir(repo.0.join("group")).unwrap();
    std::fs::write(repo.0.join("group/child"), "before\n").unwrap();
    let initial_paths = [
        b"-selected[1].txt".as_slice(),
        b"-selected1.txt",
        b"staged.txt",
        b"group/child",
        #[cfg(unix)]
        br"\-selected\[1].txt",
    ];
    let stage = LocalCommand::Stage(&initial_paths).plan(&repo.0).unwrap();
    let output = repo.run(&stage).unwrap();
    assert_eq!(output.outcome(), GitOutcome::Success, "{output:?}");
    let unstage = LocalCommand::Unstage(&[b"staged.txt"])
        .plan(&repo.0)
        .unwrap();
    let output = repo.run(&unstage).unwrap();
    assert_eq!(output.outcome(), GitOutcome::Success, "{output:?}");
    assert_eq!(
        repo.checked(&["diff", "--cached", "--name-only", "-z"])
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
            .count(),
        initial_paths.len() - 1
    );
    let stage = LocalCommand::Stage(&[b"staged.txt"]).plan(&repo.0).unwrap();
    assert_eq!(repo.run(&stage).unwrap().outcome(), GitOutcome::Success);
    repo.checked(&["commit", "-m", "Initialize fixture"]);
    for path in [
        "-selected[1].txt",
        "-selected1.txt",
        "staged.txt",
        "group/child",
    ] {
        std::fs::write(repo.0.join(path), "after\n").unwrap();
    }
    #[cfg(unix)]
    std::fs::write(&lookalike, "after\n").unwrap();
    repo.checked(&["add", "--", "staged.txt"]);
    let group = LocalCommand::Commit {
        paths: &[b"group"],
        message: "Only this path",
    }
    .plan(&repo.0)
    .unwrap();
    assert_ne!(repo.run(&group).unwrap().outcome(), GitOutcome::Success);
    let selected = LocalCommand::Commit {
        paths: &[b"-selected[1].txt"],
        message: "Chosen\0 change",
    }
    .plan(&repo.0)
    .unwrap();
    let output = repo.run(&selected).unwrap();
    assert_eq!(output.outcome(), GitOutcome::Success, "{output:?}");
    assert_eq!(
        repo.checked(&[
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "-r",
            "-z",
            "HEAD"
        ]),
        b"-selected[1].txt\0"
    );
    assert_eq!(
        repo.checked(&["diff", "--cached", "--name-only", "-z"]),
        b"staged.txt\0"
    );
    assert_eq!(
        repo.checked(&["log", "-1", "--format=%s"]),
        b"Chosen change\n"
    );
    let status = repo
        .run(&LocalCommand::Status.plan(&repo.0).unwrap())
        .unwrap();
    assert_eq!(status.outcome(), GitOutcome::Success);
    assert_eq!(
        Status::parse(&status.stdout).unwrap().entries.len(),
        if cfg!(unix) { 4 } else { 3 }
    );
}
