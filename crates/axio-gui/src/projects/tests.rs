//! Fixtures: repositories made here with `git init`, each with a bare clone
//! beside it as its `origin`, so nothing reaches the network.

use super::*;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

static NEXT: AtomicU32 = AtomicU32::new(0);

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "axio-gui-projects-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(real(&dir))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// macOS's temp folder is behind a symlink, and git prints real paths.
/// Windows keeps the path as given: git does not take `\\?\` paths.
fn real(path: &Path) -> PathBuf {
    if cfg!(windows) {
        path.to_path_buf()
    } else {
        path.canonicalize().unwrap()
    }
}

/// The real git, with a throwaway home and no system config, plus the
/// settings these fixtures rely on.
struct TestGit {
    inner: ProcessGit,
    hooks: String,
}

impl Git for TestGit {
    fn run(&self, dir: &Path, args: &[&str]) -> Result<GitOutput, GitError> {
        let mut all = vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "init.defaultBranch=main",
            "-c",
            &self.hooks,
        ];
        all.extend_from_slice(args);
        self.inner.run(dir, &all)
    }
}

/// Runs the real `worktree add`, then reports a failure, as if git had
/// been stopped after making it. With `stuck`, removing fails as well.
struct FailingGit<'a> {
    inner: &'a TestGit,
    stuck: bool,
}

impl Git for FailingGit<'_> {
    fn run(&self, dir: &Path, args: &[&str]) -> Result<GitOutput, GitError> {
        let worktree = args.first() == Some(&"worktree");
        match args.get(1) {
            Some(&"add") if worktree => {
                self.inner.run(dir, args)?;
                Err(GitError::Timeout)
            }
            Some(&"remove") if worktree && self.stuck => Err(GitError::Timeout),
            _ => self.inner.run(dir, args),
        }
    }
}

struct Fixture {
    temp: Temp,
    git: TestGit,
    registry: Registry,
    project: ProjectId,
    a: RepoId,
    b: RepoId,
    a_root: PathBuf,
    b_root: PathBuf,
    config: PlaceConfig,
}

impl Fixture {
    /// Repos `a` and `b`. `b` has a `feature` branch one commit past
    /// `main`, and its own checkout is dirty.
    fn new() -> Self {
        let temp = Temp::new();
        let hooks = temp.0.join("no-hooks");
        fs::create_dir_all(&hooks).unwrap();
        let home = temp.0.join("home");
        fs::create_dir_all(&home).unwrap();
        let git = TestGit {
            inner: ProcessGit::with_home(&home),
            hooks: format!("core.hooksPath={}", hooks.display()),
        };
        let a_root = make_repo(&git, &temp.0, "a");
        let b_root = make_repo(&git, &temp.0, "b");
        sh(&git, &b_root, &["checkout", "-q", "-b", "feature"]);
        fs::write(b_root.join("feature.txt"), "feature\n").unwrap();
        sh(&git, &b_root, &["add", "feature.txt"]);
        sh(&git, &b_root, &["commit", "-q", "-m", "feature"]);
        sh(&git, &b_root, &["checkout", "-q", "main"]);
        fs::write(b_root.join("README.md"), "b, edited\n").unwrap();
        fs::write(b_root.join("scratch.txt"), "not added\n").unwrap();

        let mut registry = Registry::new(&temp.0.join("state").join("projects.json"));
        let project = registry.add_project("fixture");
        let a = attach_repo(&mut registry, &git, &project, &a_root).unwrap();
        let b = attach_repo(&mut registry, &git, &project, &b_root).unwrap();
        registry.save().unwrap();
        let config = PlaceConfig {
            root: temp.0.join("worktrees"),
            branch_prefix: "axio/".into(),
        };
        Self {
            temp,
            git,
            registry,
            project,
            a,
            b,
            a_root,
            b_root,
            config,
        }
    }

    fn place(&mut self, repo: &RepoId, thread: &str, base: Option<&str>) -> PlacementRecord {
        place(
            &mut self.registry,
            &self.git,
            &self.config,
            &self.project,
            repo,
            thread,
            base,
        )
        .unwrap()
    }

    fn preview(&self, repo: &RepoId, worktree: &Path) -> CleanupPreview {
        preview(&self.registry, &self.git, &self.project, repo, worktree).unwrap()
    }

    fn cleanup(
        &mut self,
        repo: &RepoId,
        worktree: &Path,
        force: Option<&ForceToken>,
    ) -> Result<Removed, CleanupError> {
        cleanup(
            &mut self.registry,
            &self.git,
            &self.project,
            repo,
            worktree,
            force,
        )
    }

    fn reloaded(&self) -> Registry {
        let loaded = Registry::load(self.registry.file()).unwrap();
        assert_eq!(loaded.preserved, None);
        loaded.registry
    }

    fn tip(&self, root: &Path, branch: &str) -> Option<String> {
        git::branch_tip(&self.git, root, branch).unwrap()
    }
}

fn make_repo(git: &TestGit, parent: &Path, name: &str) -> PathBuf {
    let root = parent.join(name);
    fs::create_dir_all(&root).unwrap();
    sh(git, &root, &["init", "-q"]);
    sh(git, &root, &["checkout", "-q", "-b", "main"]);
    fs::write(root.join("README.md"), format!("{name}\n")).unwrap();
    sh(git, &root, &["add", "README.md"]);
    sh(git, &root, &["commit", "-q", "-m", "first"]);
    let bare = parent.join(format!("{name}.git"));
    let (root_arg, bare_arg) = (root.to_str().unwrap(), bare.to_str().unwrap());
    sh(git, parent, &["clone", "-q", "--bare", root_arg, bare_arg]);
    sh(git, &root, &["remote", "add", "origin", bare_arg]);
    sh(git, &root, &["fetch", "-q", "origin"]);
    sh(
        git,
        &root,
        &["branch", "-q", "--set-upstream-to=origin/main", "main"],
    );
    sh(git, &root, &["remote", "set-head", "origin", "main"]);
    root
}

fn sh(git: &impl Git, dir: &Path, args: &[&str]) -> String {
    git::run_ok(git, dir, args).unwrap_or_else(|err| panic!("git {args:?}: {err}"))
}

fn commit_file(git: &TestGit, dir: &Path, name: &str, text: &str) {
    if let Some(parent) = Path::new(name).parent() {
        fs::create_dir_all(dir.join(parent)).unwrap();
    }
    fs::write(dir.join(name), text).unwrap();
    sh(git, dir, &["add", name]);
    sh(git, dir, &["commit", "-q", "-m", name]);
}

#[test]
fn attaching_reads_branch_and_remote_without_fetching() {
    let f = Fixture::new();
    let b = f.registry.repo(&f.project, &f.b).unwrap();
    assert_eq!(b.default_branch(), "main");
    assert_eq!(b.remote(), Some("origin"));
    assert_eq!(b.root(), f.b_root);
    assert_ne!(f.a, f.b);

    let mut registry = Registry::new(&f.temp.0.join("other.json"));
    let project = registry.add_project("other");
    fs::create_dir_all(f.a_root.join("sub")).unwrap();
    let inside = attach_repo(&mut registry, &f.git, &project, &f.a_root.join("sub"));
    assert!(matches!(
        inside,
        Err(AttachError::Git(GitError::BadArgument(_)))
    ));
    attach_repo(&mut registry, &f.git, &project, &f.a_root).unwrap();
    let twice = attach_repo(&mut registry, &f.git, &project, &f.a_root);
    assert_eq!(
        twice,
        Err(AttachError::Registry(RegistryError::DuplicateRepo))
    );
}

#[test]
fn reads_a_dirty_checkout_against_local_refs() {
    let f = Fixture::new();
    let read = status(&f.registry, &f.git, &f.project, &f.b, &f.b_root).unwrap();
    assert!(read.is_dirty());
    assert_eq!(read.branch.as_deref(), Some("main"));
    assert_eq!(read.upstream.as_deref(), Some("origin/main"));
    assert_eq!((read.ahead, read.behind), (0, 0));
    assert_eq!(read.changes.len(), 1);
    assert_eq!(read.changes[0].path, "README.md");
    assert_eq!(read.untracked, ["scratch.txt"]);
    assert_eq!(ahead_behind(&f.git, &f.b_root, "feature").unwrap(), (0, 1));

    let names: Vec<String> = branches(&f.registry, &f.git, &f.project, &f.b, &f.b_root)
        .unwrap()
        .into_iter()
        .map(|branch| branch.name)
        .collect();
    assert_eq!(names, ["feature", "main"]);

    // `a`'s checkout is not a checkout of `b`.
    let wrong = status(&f.registry, &f.git, &f.project, &f.b, &f.a_root);
    assert_eq!(wrong, Err(BindError::WorktreeNotInRepo));
}

#[test]
fn places_a_worktree_on_the_named_repo_and_base() {
    let mut f = Fixture::new();
    let feature = f.tip(&f.b_root, "feature").unwrap();
    let main_a = f.tip(&f.a_root, "main").unwrap();

    let in_b = f.place(&f.b.clone(), "T-1", Some("feature"));
    assert_eq!(in_b.path(), f.config.root.join(f.b.as_str()).join("t-1"));
    assert_eq!(in_b.branch(), "axio/t-1");
    assert_eq!(in_b.base_oid(), feature);
    assert_eq!(in_b.state(), PlacementState::Ready);
    let placed = status(&f.registry, &f.git, &f.project, &f.b, in_b.path()).unwrap();
    assert_eq!(placed.head.as_deref(), Some(feature.as_str()));
    assert_eq!(placed.branch.as_deref(), Some("axio/t-1"));
    // The primary checkout's edits stay there.
    assert!(!placed.is_dirty());

    let of_b = worktrees(&f.registry, &f.git, &f.project, &f.b, &f.b_root).unwrap();
    assert!(of_b.iter().any(|entry| same_path(&entry.path, in_b.path())));
    let of_a = worktrees(&f.registry, &f.git, &f.project, &f.a, &f.a_root).unwrap();
    assert_eq!(of_a.len(), 1);
    let wrong = status(&f.registry, &f.git, &f.project, &f.a, in_b.path());
    assert_eq!(wrong, Err(BindError::WorktreeNotInRepo));

    // The same thread in `a` goes to `a`'s folder, on its default branch.
    let in_a = f.place(&f.a.clone(), "T-1", None);
    assert_eq!(in_a.path(), f.config.root.join(f.a.as_str()).join("t-1"));
    assert_eq!(in_a.base(), "main");
    assert_eq!(in_a.base_oid(), main_a);

    // Asking again gives the same worktree.
    assert_eq!(f.place(&f.b.clone(), "T-1", None), in_b);
    assert_eq!(f.reloaded(), f.registry);
}

#[test]
fn placement_steps_around_taken_folders_and_branches() {
    let mut f = Fixture::new();
    let b = f.b.clone();
    fs::create_dir_all(f.config.root.join(b.as_str()).join("t-2")).unwrap();
    assert!(f.place(&b, "t-2", None).path().ends_with("t-2-2"));
    sh(&f.git, &f.b_root, &["branch", "axio/t-3"]);
    let stepped = f.place(&b, "t 3", None);
    assert_eq!(stepped.branch(), "axio/t-3-2");
    assert!(stepped.path().ends_with("t-3-2"));

    let unknown = place(
        &mut f.registry,
        &f.git,
        &f.config,
        &f.project,
        &b,
        "t-4",
        Some("no-such-branch"),
    );
    assert_eq!(
        unknown,
        Err(PlaceError::UnknownBase("no-such-branch".into()))
    );
    let option = place(
        &mut f.registry,
        &f.git,
        &f.config,
        &f.project,
        &b,
        "t-4",
        Some("--orphan"),
    );
    assert!(matches!(
        option,
        Err(PlaceError::Git(GitError::BadArgument(_)))
    ));
}

#[test]
fn cleanup_refuses_dirty_work() {
    let mut f = Fixture::new();
    let a = f.a.clone();
    let placed = f.place(&a, "t-1", None);
    let dir = placed.path().to_path_buf();

    fs::write(dir.join("notes.txt"), "draft\n").unwrap();
    fs::write(dir.join("README.md"), "changed\n").unwrap();
    let seen = f.preview(&a, &dir);
    assert!(!seen.loses_nothing());
    assert_eq!(seen.untracked, ["notes.txt"]);
    assert_eq!(seen.changes[0].path, "README.md");
    assert!(seen.unpushed.is_empty());
    assert!(matches!(
        f.cleanup(&a, &dir, None),
        Err(CleanupError::WouldLose(_))
    ));
    assert!(dir.join("notes.txt").exists());

    fs::remove_file(dir.join("notes.txt")).unwrap();
    sh(&f.git, &dir, &["checkout", "-q", "--", "README.md"]);
    assert!(f.preview(&a, &dir).loses_nothing());
    let removed = f.cleanup(&a, &dir, None).unwrap();
    assert_eq!(removed.branch, "axio/t-1");
    assert!(!dir.exists());
    assert!(
        f.registry
            .project(&f.project)
            .unwrap()
            .placements()
            .is_empty()
    );
    assert!(f.tip(&f.a_root, "axio/t-1").is_some());
    assert_eq!(f.reloaded(), f.registry);

    let primary = f.cleanup(&a, &f.a_root.clone(), None);
    assert_eq!(primary, Err(CleanupError::PrimaryCheckout));
}

#[test]
fn cleanup_refuses_unpushed_commits() {
    let mut f = Fixture::new();
    let a = f.a.clone();
    let dir = f.place(&a, "t-1", None).path().to_path_buf();

    commit_file(&f.git, &dir, "work.txt", "work\n");
    let seen = f.preview(&a, &dir);
    assert_eq!(seen.upstream, None);
    assert_eq!(seen.unpushed.len(), 1);
    assert_eq!(seen.unpushed[0].summary, "work.txt");
    assert!(seen.changes.is_empty() && seen.untracked.is_empty());
    assert!(matches!(
        f.cleanup(&a, &dir, None),
        Err(CleanupError::WouldLose(_))
    ));

    // Against the branch's upstream, as last fetched, when it has one.
    sh(
        &f.git,
        &dir,
        &["branch", "-q", "--set-upstream-to=origin/main"],
    );
    let seen = f.preview(&a, &dir);
    assert_eq!(seen.upstream.as_deref(), Some("origin/main"));
    assert_eq!(seen.unpushed.len(), 1);
    assert!(matches!(
        f.cleanup(&a, &dir, None),
        Err(CleanupError::WouldLose(_))
    ));

    let removed = f.cleanup(&a, &dir, Some(seen.force_token())).unwrap();
    assert!(!dir.exists());
    assert_eq!(
        f.tip(&f.a_root, &removed.branch),
        Some(seen.unpushed[0].oid.clone())
    );
}

#[test]
fn cleanup_forgets_a_worktree_whose_folder_is_gone() {
    let mut f = Fixture::new();
    let a = f.a.clone();
    let dir = f.place(&a, "t-1", None).path().to_path_buf();
    fs::remove_dir_all(&dir).unwrap();
    let seen = preview(&f.registry, &f.git, &f.project, &a, &dir);
    assert_eq!(seen, Err(CleanupError::Missing));
    f.cleanup(&a, &dir, None).unwrap();
    assert!(
        f.registry
            .project(&f.project)
            .unwrap()
            .placements()
            .is_empty()
    );
    assert_eq!(
        worktrees(&f.registry, &f.git, &f.project, &a, &f.a_root)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn force_token_goes_stale_when_the_worktree_changes() {
    let mut f = Fixture::new();
    let a = f.a.clone();
    let dir = f.place(&a, "t-1", None).path().to_path_buf();

    fs::write(dir.join("README.md"), "one\n").unwrap();
    let first = f.preview(&a, &dir);
    // The status letters stay ` M`; the bytes do not.
    fs::write(dir.join("README.md"), "two\n").unwrap();
    let stale = f.cleanup(&a, &dir, Some(first.force_token()));
    let Err(CleanupError::StaleToken(now)) = stale else {
        panic!("expected a stale token, got {stale:?}");
    };
    assert_ne!(now.force_token(), first.force_token());
    assert!(dir.exists());

    let second = f.preview(&a, &dir);
    assert_eq!(second.force_token(), now.force_token());
    commit_file(&f.git, &dir, "more.txt", "more\n");
    let stale = f.cleanup(&a, &dir, Some(second.force_token()));
    assert!(matches!(stale, Err(CleanupError::StaleToken(_))));

    let third = f.preview(&a, &dir);
    f.cleanup(&a, &dir, Some(third.force_token())).unwrap();
    assert!(!dir.exists());
}

#[test]
fn recovers_after_a_failed_create() {
    let mut f = Fixture::new();
    let a = f.a.clone();
    let failing = FailingGit {
        inner: &f.git,
        stuck: false,
    };
    let failed = place(
        &mut f.registry,
        &failing,
        &f.config,
        &f.project,
        &a,
        "t-1",
        None,
    );
    assert_eq!(failed, Err(PlaceError::Git(GitError::Timeout)));
    let path = f.config.root.join(a.as_str()).join("t-1");
    assert!(!path.exists());
    assert_eq!(f.tip(&f.a_root, "axio/t-1"), None);
    assert_eq!(
        worktrees(&f.registry, &f.git, &f.project, &a, &f.a_root)
            .unwrap()
            .len(),
        1
    );
    assert!(
        f.reloaded()
            .project(&f.project)
            .unwrap()
            .placements()
            .is_empty()
    );

    // The name is free again.
    assert_eq!(f.place(&a, "t-1", None).path(), path);
}

#[test]
fn recovery_preserves_edits_after_an_interrupted_create() {
    for name in ["README.md", "notes.txt"] {
        let mut f = Fixture::new();
        let stuck = FailingGit {
            inner: &f.git,
            stuck: true,
        };
        assert_eq!(
            place(
                &mut f.registry,
                &stuck,
                &f.config,
                &f.project,
                &f.a,
                "t-1",
                None
            ),
            Err(PlaceError::Git(GitError::Timeout))
        );
        let path = f.config.root.join(f.a.as_str()).join("t-1");
        let edit = path.join(name);
        fs::write(&edit, "work since the interruption").unwrap();
        let mut registry = f.reloaded();
        let done = recover_incomplete(&mut registry, &f.git, &f.project).unwrap();
        assert_eq!(
            fs::read_to_string(edit).unwrap(),
            "work since the interruption"
        );
        assert!(done[0].kept_folder && done[0].kept_branch);
        assert!(f.tip(&f.a_root, "axio/t-1").is_some());
        assert!(
            f.reloaded()
                .project(&f.project)
                .unwrap()
                .placements()
                .is_empty()
        );
    }
}

#[test]
fn recovers_a_create_left_half_done_at_the_next_start() {
    let mut f = Fixture::new();
    let a = f.a.clone();
    let stuck = FailingGit {
        inner: &f.git,
        stuck: true,
    };
    let failed = place(
        &mut f.registry,
        &stuck,
        &f.config,
        &f.project,
        &a,
        "t-1",
        None,
    );
    assert_eq!(failed, Err(PlaceError::Git(GitError::Timeout)));
    let path = f.config.root.join(a.as_str()).join("t-1");
    // A checkout cut short.
    fs::remove_file(path.join("README.md")).unwrap();

    let mut registry = f.reloaded();
    let pending = registry.project(&f.project).unwrap().placements().to_vec();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].state(), PlacementState::Creating);
    // Never handed out while half made.
    let early = status(&registry, &f.git, &f.project, &a, &path);
    assert_eq!(early, Err(BindError::WorktreeNotInRepo));

    let done = recover_incomplete(&mut registry, &f.git, &f.project).unwrap();
    assert_eq!(done.len(), 1);
    assert!(!done[0].kept_folder && !done[0].kept_branch);
    assert!(!path.exists());
    assert_eq!(f.tip(&f.a_root, "axio/t-1"), None);
    assert_eq!(
        worktrees(&registry, &f.git, &f.project, &a, &f.a_root)
            .unwrap()
            .len(),
        1
    );
    let saved = Registry::load(registry.file()).unwrap().registry;
    assert!(saved.project(&f.project).unwrap().placements().is_empty());
}

const ACTIONS: &str = r#"{
  "version": 1,
  "actions": [
    { "name": "install", "kind": "setup", "command": ["touch", "ran-install"], "cwd": "web",
      "env": { "CI": "1" } },
    { "name": "serve", "kind": "run", "command": ["touch", "ran-serve"] }
  ]
}
"#;

#[test]
fn actions_need_approval_of_their_exact_bytes() {
    let mut f = Fixture::new();
    let a = f.a.clone();
    commit_file(&f.git, &f.a_root, ACTIONS_FILE, ACTIONS);
    commit_file(&f.git, &f.a_root, "web/.keep", "");

    let found = discover(&f.a_root).unwrap().unwrap();
    assert_eq!(found.hash(), content_hash(ACTIONS.as_bytes()));
    assert_eq!(found.actions().len(), 2);
    assert_eq!(
        trust(&f.registry, &f.project, &a, &found),
        Ok(Trust::Untrusted)
    );
    let refused = plan(&f.registry, &f.project, &a, &f.a_root, "install");
    assert_eq!(refused, Err(ActionError::Untrusted));

    approve(&mut f.registry, &f.project, &a, &found).unwrap();
    let reloaded = f.reloaded();
    assert_eq!(trust(&reloaded, &f.project, &a, &found), Ok(Trust::Trusted));
    let planned = plan(&f.registry, &f.project, &a, &f.a_root, "install").unwrap();
    assert_eq!(planned.kind, ActionKind::Setup);
    assert_eq!(planned.program, "touch");
    assert_eq!(planned.args, ["ran-install"]);
    assert_eq!(planned.cwd, f.a_root.join("web"));
    assert_eq!(planned.env, [("CI".to_string(), "1".to_string())]);
    assert_eq!(planned.file_hash, found.hash());
    // Discovering, approving and planning ran nothing.
    assert!(!f.a_root.join("web/ran-install").exists());

    // A thread's worktree carries the approved file; an edit there ends it.
    let dir = f.place(&a, "t-1", None).path().to_path_buf();
    let in_worktree = plan(&f.registry, &f.project, &a, &dir, "serve").unwrap();
    assert_eq!(in_worktree.cwd, dir);
    let edited = ACTIONS.replace("ran-serve", "ran-something-else");
    fs::write(dir.join(ACTIONS_FILE), &edited).unwrap();
    let changed = discover(&dir).unwrap().unwrap();
    assert_eq!(
        trust(&f.registry, &f.project, &a, &changed),
        Ok(Trust::Changed)
    );
    let refused = plan(&f.registry, &f.project, &a, &dir, "serve");
    assert_eq!(refused, Err(ActionError::Untrusted));
    // Approval is per repository.
    assert_eq!(
        trust(&f.registry, &f.project, &f.b, &found),
        Ok(Trust::Untrusted)
    );
}

#[test]
fn refuses_an_action_cwd_outside_the_checkout() {
    let f = Fixture::new();
    let escape = ACTIONS.replace(r#""cwd": "web""#, r#""cwd": "../b""#);
    fs::create_dir_all(f.a_root.join(".axio")).unwrap();
    fs::write(f.a_root.join(ACTIONS_FILE), &escape).unwrap();
    assert_eq!(discover(&f.a_root), Err(ActionError::Escape("../b".into())));
}

#[cfg(unix)]
#[test]
fn refuses_an_action_cwd_that_links_outside_the_checkout() {
    let mut f = Fixture::new();
    let a = f.a.clone();
    let linked = ACTIONS.replace(r#""cwd": "web""#, r#""cwd": "web/out""#);
    fs::create_dir_all(f.a_root.join(".axio")).unwrap();
    fs::create_dir_all(f.a_root.join("web")).unwrap();
    std::os::unix::fs::symlink(&f.b_root, f.a_root.join("web/out")).unwrap();
    fs::write(f.a_root.join(ACTIONS_FILE), &linked).unwrap();
    let found = discover(&f.a_root).unwrap().unwrap();
    approve(&mut f.registry, &f.project, &a, &found).unwrap();
    let refused = plan(&f.registry, &f.project, &a, &f.a_root, "install");
    assert_eq!(refused, Err(ActionError::Escape("web/out".into())));
}

#[test]
fn registry_round_trips_and_keeps_an_unreadable_file_aside() {
    let temp = Temp::new();
    let file = temp.0.join("projects.json");
    let mut registry = Registry::new(&file);
    let project = registry.add_project("one");
    let root = temp.0.join("repo");
    registry.add_repo(&project, &root, "main", None).unwrap();
    assert_eq!(
        registry.add_repo(&project, Path::new("relative"), "main", None),
        Err(RegistryError::NotAbsolute)
    );
    registry.save().unwrap();
    let loaded = Registry::load(&file).unwrap();
    assert_eq!(loaded.preserved, None);
    assert_eq!(loaded.registry, registry);
    // Ids are never reused.
    let mut again = loaded.registry;
    assert_ne!(again.add_project("two"), project);

    fs::write(&file, b"{ not json").unwrap();
    let loaded = Registry::load(&file).unwrap();
    assert_eq!(loaded.preserved, Some(temp.0.join("projects.json.corrupt")));
    assert!(loaded.registry.projects().is_empty());
    assert_eq!(
        fs::read(temp.0.join("projects.json.corrupt")).unwrap(),
        b"{ not json"
    );
    assert!(!file.exists());

    fs::write(&file, br#"{"version":1,"next":1,"projects":[{"id":"p1"}]}"#).unwrap();
    let loaded = Registry::load(&file).unwrap();
    assert_eq!(
        loaded.preserved,
        Some(temp.0.join("projects.json.corrupt-2"))
    );

    let newer = br#"{"version":9,"whatever":true}"#;
    fs::write(&file, newer).unwrap();
    assert_eq!(
        Registry::load(&file).unwrap_err(),
        RegistryError::NewerVersion(9)
    );
    assert_eq!(fs::read(&file).unwrap(), newer);

    let missing = Registry::load(&temp.0.join("none.json")).unwrap();
    assert!(missing.registry.projects().is_empty());
    assert_eq!(missing.preserved, None);
}
