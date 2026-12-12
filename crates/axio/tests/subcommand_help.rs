//! `axio <command> --help` and `-h` print the command's usage and do
//! nothing else: nothing written in either home, no program started, no
//! network call and no wait on stdin.

use std::fs;
use std::io::Read;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Every command and the nested forms, each followed by `--help` or `-h`.
const COMMANDS: &[&[&str]] = &[
    &["import"],
    &["agent"],
    &["agent", "--attached"],
    &["acp"],
    &["acp", "--trust"],
    &["update"],
    &["update", "--check"],
    &["completions"],
    &["completions", "bash"],
    &["doctor"],
    &["app"],
    &["gui"],
    &["export"],
    &["export", "-s", "x"],
    &["export", "-o", "out.md"],
    &["profile"],
    &["profile", "full"],
    &["auth"],
    &["auth", "list"],
    &["auth", "set"],
    &["auth", "set", "anthropic"],
    &["auth", "remove", "anthropic"],
    &["plugin"],
    &["plugin", "install", "owner/repo"],
    &["plugin", "list"],
    &["plugin", "update"],
    &["plugin", "remove", "x"],
    &["agents"],
    &["mcp"],
    &["mcp", "list"],
    &["mcp", "login", "x"],
    &["mcp", "logout", "x"],
    &["work"],
    &["work", "--json", "fix it"],
    &["sessions"],
    &["sessions", "--search", "parser"],
    &["settings"],
    &["settings", "set", "effort", "high"],
    &["settings", "--project", "set", "effort", "high"],
    &["settings", "list", "--json"],
];

/// Programs axio can start. On `PATH` each is a script that leaves a mark,
/// and `PATH` holds nothing else.
#[cfg(unix)]
const PROGRAMS: &[&str] = &[
    "open", "xdg-open", "cmd", "stty", "git", "sh", "bash", "rg", "grep", "bwrap", "kill",
    "taskkill",
];

/// A scratch folder with an axio home, a user home, a project, the fake
/// programs and their marks, removed when the test ends.
struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let root = std::env::temp_dir().join(format!("axio-help-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["axio-home", "home", "work", "bin", "marks", "tmp"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let fixture = Fixture { root };
        fixture.fake_programs();
        fixture
    }

    #[cfg(unix)]
    fn fake_programs(&self) {
        use std::os::unix::fs::PermissionsExt;
        for program in PROGRAMS {
            let path = self.root.join("bin").join(program);
            let mark = self.root.join("marks").join(program);
            fs::write(&path, format!("#!/bin/sh\n: > '{}'\n", mark.display())).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    // Windows finds `cmd` and the like outside `PATH`; there an empty
    // `PATH` and the timeout stand in for the marks.
    #[cfg(not(unix))]
    fn fake_programs(&self) {}

    /// Runs `axio <args>` with nothing in its environment but these
    /// folders, stdin closed and a proxy that records any connection.
    fn run(&self, args: &[&str], proxy: &TcpListener) -> Run {
        let proxy = format!("http://{}", proxy.local_addr().unwrap());
        let mut axio = Command::new(env!("CARGO_BIN_EXE_axio"));
        axio.args(args)
            .current_dir(self.root.join("work"))
            .env_clear()
            .env("PATH", self.root.join("bin"))
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("AXIO_HOME", self.root.join("axio-home"))
            .env("TMPDIR", self.root.join("tmp"))
            .env("TEMP", self.root.join("tmp"))
            .env("TMP", self.root.join("tmp"))
            .env("NO_COLOR", "1")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for name in [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
        ] {
            axio.env(name, &proxy);
        }
        for name in ["SystemRoot", "WINDIR"] {
            if let Some(value) = std::env::var_os(name) {
                axio.env(name, value);
            }
        }
        let mut child = axio.spawn().unwrap();
        let read = |mut pipe: Box<dyn Read + Send>| {
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = pipe.read_to_string(&mut text);
                text
            })
        };
        let stdout = read(Box::new(child.stdout.take().unwrap()));
        let stderr = read(Box::new(child.stderr.take().unwrap()));
        let deadline = Instant::now() + Duration::from_secs(20);
        let code = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status.code();
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        Run {
            code,
            stdout: stdout.join().unwrap(),
            stderr: stderr.join().unwrap(),
        }
    }

    /// Every file and folder under `dir`, relative to the fixture.
    fn entries(&self, dir: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut todo = vec![self.root.join(dir)];
        while let Some(dir) = todo.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                found.push(relative(&self.root, &path));
                if path.is_dir() {
                    todo.push(path);
                }
            }
        }
        found.sort();
        found
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct Run {
    /// `None` when it did not finish in time, or was killed.
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
        .replace('\\', "/")
}

/// A local listener to stand in as the proxy: a connection to it is a
/// network call.
fn proxy() -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    listener
}

/// What went wrong with one `axio <args>` run, if anything.
fn problems(fixture: &Fixture, args: &[&str], run: &Run, proxy: &TcpListener) -> Vec<String> {
    let mut wrong = Vec::new();
    match run.code {
        Some(0) => {}
        Some(code) => wrong.push(format!("exit {code}")),
        None => wrong.push("did not exit within 20s (waiting on stdin?)".into()),
    }
    let usage = format!("usage: axio {}", args[0]);
    if !run.stdout.to_lowercase().contains(&usage) {
        wrong.push(format!("stdout has no `{usage}`: {:?}", run.stdout));
    }
    for dir in ["axio-home", "home", "work"] {
        let entries = fixture.entries(dir);
        if !entries.is_empty() {
            wrong.push(format!("wrote {entries:?}"));
        }
    }
    let started = fixture.entries("marks");
    if !started.is_empty() {
        wrong.push(format!("started {started:?}"));
    }
    if proxy.accept().is_ok() {
        wrong.push("made a network call".into());
    }
    if !wrong.is_empty() && !run.stderr.is_empty() {
        wrong.push(format!("stderr: {:?}", run.stderr.trim()));
    }
    wrong
}

#[test]
fn help_on_every_command_prints_usage_and_does_nothing_else() {
    let mut failures = Vec::new();
    for (i, command) in COMMANDS.iter().enumerate() {
        for (j, flag) in ["--help", "-h"].into_iter().enumerate() {
            let fixture = Fixture::new(&format!("{i}-{j}"));
            let proxy = proxy();
            let args: Vec<&str> = command.iter().copied().chain([flag]).collect();
            let run = fixture.run(&args, &proxy);
            let wrong = problems(&fixture, &args, &run, &proxy);
            if !wrong.is_empty() {
                failures.push(format!("axio {}: {}", args.join(" "), wrong.join("; ")));
            }
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[test]
fn import_help_records_no_answer_when_another_harness_has_something() {
    let fixture = Fixture::new("import-found");
    let settings = fixture.root.join("home/.claude/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(
        &settings,
        r#"{"hooks": {"PreToolUse": [{"hooks": [{"type": "command", "command": "true"}]}]}}"#,
    )
    .unwrap();
    let proxy = proxy();
    let run = fixture.run(&["import", "--help"], &proxy);
    assert_eq!(fixture.entries("axio-home"), Vec::<String>::new());
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert!(
        run.stdout.contains("Usage: axio import"),
        "{:?}",
        run.stdout
    );
    assert_eq!(
        fixture.entries("home"),
        ["home/.claude", "home/.claude/settings.json"]
    );
    assert!(fixture.entries("marks").is_empty());
}
