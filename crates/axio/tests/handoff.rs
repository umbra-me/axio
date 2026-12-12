//! `ax gui` / `ax app` and commands declared in `~/.axio/pieces.json` hand off
//! to `axio-<piece>`. The piece is the file beside the running executable, or
//! else an absolute directory on `PATH`. These tests run a copy of axio so the stub can sit
//! next to it; nothing here calls a model.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;
#[cfg(unix)]
use std::time::Duration;

const STUB_RS: &str = r#"fn main() {
    let code = std::env::var("AXIO_STUB_EXIT")
        .ok()
        .and_then(|s| s.parse::<i32>().ok())
        .unwrap_or(0);
    let mut args = std::env::args();
    println!("argv0:{}", args.next().unwrap_or_default());
    if let Ok(exe) = std::env::current_exe() {
        println!("exe:{}", exe.display());
    }
    println!("stub-ran");
    for arg in args {
        println!("arg:{arg}");
    }
    std::process::exit(code);
}
"#;

/// The compiled stub, removed when this test process ends.
struct Stub(PathBuf);

impl Drop for Stub {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn stub_bin() -> PathBuf {
    static BUILT: OnceLock<Stub> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            let dir =
                std::env::temp_dir().join(format!("axio-handoff-stub-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let src = dir.join("stub.rs");
            fs::write(&src, STUB_RS).unwrap();
            let bin = dir.join(format!("stub{}", std::env::consts::EXE_SUFFIX));
            let out = Command::new("rustc")
                .arg(&src)
                .arg("-o")
                .arg(&bin)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "rustc stub failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            Stub(bin)
        })
        .0
        .clone()
}

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let root = std::env::temp_dir().join(format!(
            "axio-handoff-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&root);
        for dir in ["home", "work", "bin", "path", "tmp"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        Fixture { root }
    }

    fn exe(&self) -> PathBuf {
        let exe = self
            .root
            .join("bin")
            .join(Path::new(env!("CARGO_BIN_EXE_axio")).file_name().unwrap());
        // A parallel fork can inherit a writable copy and make exec fail
        // with ETXTBSY. Link the read-only binary when the volume allows it.
        if !exe.exists() && fs::hard_link(env!("CARGO_BIN_EXE_axio"), &exe).is_err() {
            fs::copy(env!("CARGO_BIN_EXE_axio"), &exe).unwrap();
        }
        exe
    }

    fn place(&self, dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let stub = stub_bin();
        // On macOS, parallel launches through hard links to the same stub
        // intermittently die with SIGKILL. Give each fixture its own file.
        if cfg!(target_os = "macos") || fs::hard_link(&stub, &path).is_err() {
            fs::copy(stub, &path).unwrap();
        }
        path
    }

    /// `pieces.json` lives in `~/.axio`, which is `HOME`, not `AXIO_HOME`.
    fn pieces(&self, body: &str) {
        let dir = self.root.join("home/.axio");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("pieces.json"), body).unwrap();
    }

    fn run(
        &self,
        args: &[&str],
        path: &(impl AsRef<std::ffi::OsStr> + ?Sized),
        extra: &[(&str, &str)],
    ) -> Output {
        let mut cmd = Command::new(self.exe());
        cmd.args(args)
            .current_dir(self.root.join("work"))
            .env_clear()
            .env("PATH", path.as_ref())
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("TMPDIR", self.root.join("tmp"))
            .env("TEMP", self.root.join("tmp"))
            .env("TMP", self.root.join("tmp"))
            .env("AXIO_HOME", self.root.join("agent-home"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, value) in extra {
            cmd.env(key, value);
        }
        for name in ["SystemRoot", "WINDIR"] {
            if let Some(value) = std::env::var_os(name) {
                cmd.env(name, value);
            }
        }
        cmd.output().unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

/// `current_exe` keeps a symlink (`/var` on macOS); `canonicalize` does not.
/// Either spelling is the same file.
/// `:` on Unix, `;` on Windows.
fn join_path(parts: &[&str]) -> String {
    let sep = if cfg!(windows) { ";" } else { ":" };
    parts.join(sep)
}

/// The design note's manifest: command objects, and an absolute `path` when
/// the installer recorded one.
fn design_manifest(name: &str, path: Option<&Path>, command: &str, summary: &str) -> String {
    let path = match path {
        Some(path) => format!(",\"path\":{}", json_string(&path.display().to_string())),
        None => String::new(),
    };
    format!(
        r#"{{"pieces":[{{"name":{},"commands":[{{"name":{},"summary":{}}}]{}}}]}}"#,
        json_string(name),
        json_string(command),
        json_string(summary),
        path,
    )
}

fn json_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn mentions(stdout: &str, path: &Path) -> bool {
    if stdout.contains(&path.display().to_string()) {
        return true;
    }
    fs::canonicalize(path)
        .ok()
        .is_some_and(|p| stdout.contains(&p.display().to_string()))
}

#[test]
fn found_next_to_the_executable() {
    let fx = Fixture::new("beside");
    let beside = fx.place(&fx.root.join("bin"), "axio-gui");
    let on_path = fx.place(&fx.root.join("path"), "axio-gui");
    for command in ["gui", "app"] {
        let out = fx.run(&[command, "--version"], &fx.root.join("path"), &[]);
        let stdout = text(&out.stdout);
        assert!(
            out.status.success(),
            "axio {command}: {}\n{stdout}",
            text(&out.stderr)
        );
        assert!(stdout.contains("stub-ran"), "{command}: {stdout}");
        assert!(stdout.contains("arg:--version"), "{command}: {stdout}");
        // Beside the executable wins over the same name on PATH.
        assert!(
            mentions(&stdout, &beside),
            "{command}: argv0 should be {beside:?}, not {on_path:?}\n{stdout}"
        );
        assert!(
            !mentions(&stdout, &on_path),
            "{command}: used the PATH copy\n{stdout}"
        );
    }
}

#[test]
fn found_on_path() {
    let fx = Fixture::new("path");
    let on_path = fx.place(&fx.root.join("path"), "axio-gui");
    let out = fx.run(&["gui", "--version"], &fx.root.join("path"), &[]);
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{}\n{stdout}", text(&out.stderr));
    assert!(stdout.contains("stub-ran"), "{stdout}");
    assert!(stdout.contains("arg:--version"), "{stdout}");
    assert!(mentions(&stdout, &on_path), "{stdout}");
}

#[test]
fn not_found_names_the_install_command() {
    let fx = Fixture::new("missing");
    let out = fx.run(&["gui", "--version"], &fx.root.join("path"), &[]);
    let stderr = text(&out.stderr);
    assert!(!out.status.success(), "expected failure, got {stderr}");
    assert!(stderr.contains("not installed"), "{stderr}");
    assert!(stderr.contains("ax pieces add gui"), "{stderr}");
    // `ax pieces add` does not exist yet, so the error points at the README.
    assert!(
        stderr.contains("README") && stderr.contains("Pieces"),
        "{stderr}"
    );
}

#[test]
fn the_exit_code_passes_through() {
    let fx = Fixture::new("exit");
    fx.place(&fx.root.join("bin"), "axio-gui");
    let out = fx.run(
        &["gui", "--version"],
        &fx.root.join("path"),
        &[("AXIO_STUB_EXIT", "17")],
    );
    assert_eq!(out.status.code(), Some(17), "{}", text(&out.stderr));
}

#[test]
fn dispatch_receives_the_runs_subcommand_with_and_without_options() {
    let fx = Fixture::new("dispatch-runs");
    let file = fx.place(&fx.root.join("path"), "axio-dispatch");
    for path in [None, Some(file.as_path())] {
        fx.pieces(&design_manifest(
            "dispatch",
            path,
            "runs",
            "show run history",
        ));
        for args in [
            &["runs"][..],
            &["runs", "--json"],
            &["runs", "cancel", "example"],
        ] {
            let out = fx.run(args, &fx.root.join("path"), &[]);
            assert!(out.status.success(), "{}", text(&out.stderr));
            let stdout = text(&out.stdout);
            let received: Vec<_> = stdout
                .lines()
                .filter_map(|line| line.strip_prefix("arg:"))
                .collect();
            assert_eq!(received, args);
        }
    }
}

#[test]
fn a_manifest_command_is_an_object() {
    let fx = Fixture::new("pieces");
    let piece = fx.place(&fx.root.join("path"), "axio-dictation");
    fx.pieces(&design_manifest(
        "dictation",
        None,
        "dictate",
        "push-to-talk, on this computer",
    ));
    let out = fx.run(&["dictate", "--ping"], &fx.root.join("path"), &[]);
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{}\n{stdout}", text(&out.stderr));
    assert!(stdout.contains("stub-ran"), "{stdout}");
    assert!(stdout.contains("arg:--ping"), "{stdout}");
    assert!(mentions(&stdout, &piece), "{stdout}");
}

#[test]
fn a_recorded_absolute_path_is_the_program() {
    let fx = Fixture::new("recorded");
    fs::create_dir_all(fx.root.join("recorded")).unwrap();
    let recorded = fx.place(&fx.root.join("recorded"), "axio-dictation");
    let on_path = fx.place(&fx.root.join("path"), "axio-dictation");
    fx.pieces(&design_manifest(
        "dictation",
        Some(&recorded),
        "dictate",
        "push-to-talk, on this computer",
    ));
    let out = fx.run(&["dictate", "--ping"], &fx.root.join("path"), &[]);
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{}\n{stdout}", text(&out.stderr));
    assert!(mentions(&stdout, &recorded), "{stdout}");
    assert!(!mentions(&stdout, &on_path), "used the PATH copy\n{stdout}");
}

#[test]
fn a_missing_recorded_path_does_not_fall_back_to_path() {
    let fx = Fixture::new("missing-recorded");
    fx.place(&fx.root.join("path"), "axio-dictation");
    let missing = fx
        .root
        .join("recorded")
        .join(format!("axio-dictation{}", std::env::consts::EXE_SUFFIX));
    fx.pieces(&design_manifest(
        "dictation",
        Some(&missing),
        "dictate",
        "push-to-talk, on this computer",
    ));
    let out = fx.run(&["dictate", "--ping"], &fx.root.join("path"), &[]);
    assert!(
        !text(&out.stdout).contains("stub-ran"),
        "{}",
        text(&out.stdout)
    );
    assert!(
        text(&out.stderr).contains("not installed"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn a_relative_manifest_path_is_not_a_program() {
    let fx = Fixture::new("rel-manifest");
    fs::create_dir_all(fx.root.join("work/rel")).unwrap();
    fx.place(&fx.root.join("work/rel"), "axio-dictation");
    fx.pieces(
        r#"{"pieces":[{"name":"dictation","path":"rel/axio-dictation","commands":[{"name":"dictate","summary":"speak"}]}]}"#,
    );
    let out = fx.run(&["dictate", "--ping"], &fx.root.join("path"), &[]);
    let stdout = text(&out.stdout);
    assert!(
        !stdout.contains("stub-ran"),
        "a relative manifest path was executed\n{stdout}\n{}",
        text(&out.stderr)
    );
}

#[test]
fn dot_empty_and_relative_path_entries_are_skipped() {
    // The stub sits where a relative or empty PATH entry would find it.
    // An absolute entry later in PATH is the only one that may run.
    let fx = Fixture::new("path-skip");
    fx.place(&fx.root.join("work"), "axio-gui");
    fs::create_dir_all(fx.root.join("work/rel")).unwrap();
    fx.place(&fx.root.join("work/rel"), "axio-gui");
    let absolute = fx.root.join("path");
    let kept = fx.place(&absolute, "axio-gui");

    let dot = fx.run(&["gui", "--version"], ".", &[]);
    assert!(
        !text(&dot.stdout).contains("stub-ran"),
        "PATH=. ran the copy in the working directory\n{}",
        text(&dot.stdout)
    );

    let empty_path = join_path(&["", ""]);
    let empty = fx.run(&["gui", "--version"], &empty_path, &[]);
    assert!(
        !text(&empty.stdout).contains("stub-ran"),
        "an empty PATH entry ran the copy in the working directory\n{}",
        text(&empty.stdout)
    );

    let relative = fx.run(&["gui", "--version"], "rel", &[]);
    assert!(
        !text(&relative.stdout).contains("stub-ran"),
        "a relative PATH entry ran\n{}",
        text(&relative.stdout)
    );

    // `.` is skipped; the absolute directory is not.
    let mixed = join_path(&[".", &absolute.display().to_string()]);
    let out = fx.run(&["gui", "--version"], &mixed, &[]);
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{}\n{stdout}", text(&out.stderr));
    assert!(mentions(&stdout, &kept), "{stdout}");
}

#[test]
fn an_oversized_manifest_is_ignored() {
    let fx = Fixture::new("huge");
    fx.place(&fx.root.join("path"), "axio-dictation");
    let summary = "s".repeat(70_000);
    fx.pieces(&design_manifest("dictation", None, "dictate", &summary));
    let file = fx.root.join("home/.axio/pieces.json");
    assert!(file.metadata().unwrap().len() > 64 * 1024);
    let out = fx.run(&["dictate", "--ping"], &fx.root.join("path"), &[]);
    assert!(
        !text(&out.stdout).contains("stub-ran"),
        "a manifest over 64 KiB was executed\n{}",
        text(&out.stdout)
    );
    assert!(
        text(&out.stderr).contains("unknown option --ping"),
        "{}",
        text(&out.stderr)
    );
}

/// `pieces.json` is opened on the unknown-command path. A fifo must not
/// block that open, and a symlink must not be followed.
#[cfg(unix)]
#[test]
fn a_fifo_or_symlink_manifest_is_not_read() {
    let fifo = Fixture::new("fifo-manifest");
    fifo.place(&fifo.root.join("path"), "axio-dictation");
    let dir = fifo.root.join("home/.axio");
    fs::create_dir_all(&dir).unwrap();
    let made = Command::new("mkfifo")
        .arg(dir.join("pieces.json"))
        .status()
        .unwrap();
    assert!(made.success(), "mkfifo");
    let out = output_within(&fifo, &["dictate", "--ping"], &fifo.root.join("path"), 15);
    let stdout = text(&out.stdout);
    assert!(
        !stdout.contains("stub-ran"),
        "the fifo was read as a manifest\n{stdout}"
    );
    assert!(
        text(&out.stderr).contains("unknown option --ping"),
        "{}",
        text(&out.stderr)
    );

    let link = Fixture::new("symlink-manifest");
    let piece = link.place(&link.root.join("path"), "axio-dictation");
    let real = link.root.join("home/real.json");
    fs::create_dir_all(real.parent().unwrap()).unwrap();
    fs::write(
        &real,
        design_manifest("dictation", Some(&piece), "dictate", "speak"),
    )
    .unwrap();
    let manifest = link.root.join("home/.axio");
    fs::create_dir_all(&manifest).unwrap();
    std::os::unix::fs::symlink(&real, manifest.join("pieces.json")).unwrap();
    let out = link.run(&["dictate", "--ping"], &link.root.join("path"), &[]);
    assert!(
        !text(&out.stdout).contains("stub-ran"),
        "a symlinked manifest was followed\n{}",
        text(&out.stdout)
    );
}

#[cfg(windows)]
#[test]
fn windows_passes_an_exit_code_above_255() {
    let fx = Fixture::new("exit-3010");
    fx.place(&fx.root.join("bin"), "axio-gui");
    let out = fx.run(
        &["gui", "--version"],
        &fx.root.join("path"),
        &[("AXIO_STUB_EXIT", "3010")],
    );
    assert_eq!(out.status.code(), Some(3010), "{}", text(&out.stderr));
}

/// Runs axio and fails the test if it is still going after `secs`. A fifo
/// open would otherwise wait forever.
#[cfg(unix)]
fn output_within(fx: &Fixture, args: &[&str], path: &Path, secs: u64) -> Output {
    let mut child = Command::new(fx.exe());
    child
        .args(args)
        .current_dir(fx.root.join("work"))
        .env_clear()
        .env("PATH", path)
        .env("HOME", fx.root.join("home"))
        .env("USERPROFILE", fx.root.join("home"))
        .env("TMPDIR", fx.root.join("tmp"))
        .env("AXIO_HOME", fx.root.join("agent-home"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = child.spawn().unwrap();
    let id = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    match rx.recv_timeout(Duration::from_secs(secs)) {
        Ok(Ok(out)) => out,
        other => {
            let _ = Command::new("kill").args(["-9", &id.to_string()]).status();
            panic!("axio did not finish in {secs}s (pieces.json must not block): {other:?}");
        }
    }
}

#[test]
fn a_missing_or_broken_pieces_json_does_not_change_the_unknown_command_error() {
    // An unknown word is still a prompt. The error is the one axio already
    // returns; a missing file, a file that is not JSON, and a file that does
    // not list this command must all leave that error alone.
    let args = ["nope", "--not-an-option"];
    let missing = Fixture::new("pieces-missing");
    let broken = Fixture::new("pieces-broken");
    broken.pieces("{");
    let other = Fixture::new("pieces-other");
    other.pieces(r#"{"pieces":[{"name":"dictation","commands":["dictate"]}]}"#);
    let path = missing.root.join("path");
    let a = missing.run(&args, &path, &[]);
    let b = broken.run(&args, &broken.root.join("path"), &[]);
    let c = other.run(&args, &other.root.join("path"), &[]);
    assert_eq!(a.status.code(), b.status.code());
    assert_eq!(a.stdout, b.stdout);
    assert_eq!(a.stderr, b.stderr);
    assert_eq!(a.status.code(), c.status.code());
    assert_eq!(a.stdout, c.stdout);
    assert_eq!(a.stderr, c.stderr);
    let stderr = text(&a.stderr);
    assert!(
        stderr.contains("unknown option --not-an-option"),
        "{stderr}"
    );
    assert!(!stderr.contains("not installed"), "{stderr}");
    assert!(!stderr.contains("pieces.json"), "{stderr}");
}

/// Bare `--version` is the normal start path: it must not open `pieces.json`.
/// A fifo blocks a reader forever, so a finish is the proof it was not read.
#[cfg(unix)]
#[test]
fn version_does_not_open_pieces_json() {
    let fx = Fixture::new("version-fifo");
    let dir = fx.root.join("home/.axio");
    fs::create_dir_all(&dir).unwrap();
    let fifo = dir.join("pieces.json");
    let made = Command::new("mkfifo").arg(&fifo).status().unwrap();
    assert!(made.success(), "mkfifo");
    let exe = fx.exe();
    let child = Command::new(&exe)
        .arg("--version")
        .current_dir(fx.root.join("work"))
        .env_clear()
        .env("PATH", fx.root.join("path"))
        .env("HOME", fx.root.join("home"))
        .env("USERPROFILE", fx.root.join("home"))
        .env("TMPDIR", fx.root.join("tmp"))
        .env("AXIO_HOME", fx.root.join("agent-home"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let id = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    match rx.recv_timeout(Duration::from_secs(15)) {
        Ok(Ok(out)) => {
            let stdout = text(&out.stdout);
            assert!(out.status.success(), "{}\n{stdout}", text(&out.stderr));
            assert!(stdout.contains("axio "), "{stdout}");
        }
        other => {
            let _ = Command::new("kill").args(["-9", &id.to_string()]).status();
            panic!("axio --version blocked on pieces.json: {other:?}");
        }
    }
}
