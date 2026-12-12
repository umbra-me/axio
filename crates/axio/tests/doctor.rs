//! `axio doctor`: local checks, one line each, `<status> <name>: <message>`.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

struct Home {
    root: PathBuf,
}

impl Home {
    fn new(name: &str) -> Home {
        let root = std::env::temp_dir().join(format!("axio-doctor-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home/.axio/agent")).unwrap();
        std::fs::create_dir_all(root.join("work")).unwrap();
        Home { root }
    }

    fn agent(&self) -> PathBuf {
        self.root.join("home").join(".axio").join("agent")
    }

    fn doctor(&self, args: &[&str], extra: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_axio"));
        command
            .arg("doctor")
            .args(args)
            .current_dir(self.root.join("work"))
            .env_clear()
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("TERM", "xterm-256color")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (name, value) in extra {
            command.env(name, value);
        }
        for name in ["PATH", "SystemRoot", "WINDIR"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        finish(&mut command)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn text(output: &Output) -> String {
    let mut all = output.stdout.clone();
    all.extend_from_slice(&output.stderr);
    String::from_utf8_lossy(&all).into_owned()
}

/// The status and the rest of the line of the check called `name`.
fn check(output: &Output, name: &str) -> (String, String) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .find_map(|line| {
            let (status, rest) = line.split_once(' ')?;
            let after = rest.strip_prefix(name)?;
            (after.starts_with(':') || after.starts_with(" ("))
                .then(|| (status.to_string(), after.to_string()))
        })
        .unwrap_or_else(|| panic!("no {name} check:\n{}", text(output)))
}

/// Waits for `command` and kills it if it is still running after a few
/// seconds, so a command that reads stdin cannot hang the suite.
fn finish(command: &mut Command) -> Output {
    let mut child = command.spawn().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let err = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf);
        buf
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > Duration::from_secs(5) {
            let _ = child.kill();
            let _ = child.wait();
            drop(out.join());
            drop(err.join());
            panic!("command did not exit within 5s");
        }
        std::thread::park_timeout(Duration::from_millis(20));
    };
    Output {
        status,
        stdout: out.join().unwrap(),
        stderr: err.join().unwrap(),
    }
}

#[test]
fn a_broken_settings_file_fails_with_its_path() {
    let home = Home::new("broken-settings");
    let settings = home.agent().join("settings.json");
    std::fs::write(&settings, "{").unwrap();

    let run = home.doctor(&[], &[]);
    assert!(!run.status.success(), "doctor ignored broken settings");
    assert!(run.stderr.is_empty(), "{}", text(&run));
    let (status, rest) = check(&run, "settings");
    assert_eq!(status, "fail", "{rest}");
    assert!(
        rest.contains(&settings.display().to_string()),
        "no path: {rest}"
    );
}

#[test]
fn a_setting_axio_would_refuse_fails_and_an_unknown_one_warns() {
    let home = Home::new("settings-fields");
    let settings = home.agent().join("settings.json");
    // axio refuses to start with these, so doctor must not call them fine.
    for refused in [r#"{"statusLine":{"bogus":1}}"#, r#"{"model":5}"#] {
        std::fs::write(&settings, refused).unwrap();
        let run = home.doctor(&[], &[]);
        assert_eq!(check(&run, "settings").0, "fail", "{refused}");
        assert!(!run.status.success(), "{refused}");
    }
    std::fs::write(&settings, r#"{"hooks":{},"notARealSetting":true}"#).unwrap();
    let run = home.doctor(&[], &[]);
    let (status, rest) = check(&run, "settings");
    assert_eq!(status, "warn", "{rest}");
    assert!(rest.contains("notARealSetting"), "{rest}");
    assert!(!rest.contains("hooks"), "{rest}");
}

#[test]
fn doctor_names_providers_but_never_prints_a_key() {
    let home = Home::new("secret");
    let saved = "axio-test-key-that-must-never-be-printed";
    let exported = "axio-env-key-that-must-never-be-printed";
    std::fs::write(
        home.agent().join("auth.json"),
        format!(r#"{{"anthropic":{{"apiKey":"{saved}"}}}}"#),
    )
    .unwrap();

    let run = home.doctor(&[], &[("OPENAI_API_KEY", exported)]);
    let all = text(&run);
    assert!(!all.contains(saved), "doctor printed the saved key: {all}");
    assert!(!all.contains(exported), "doctor printed the key: {all}");
    let (status, rest) = check(&run, "sign-ins");
    assert_eq!(status, "ok", "{rest}");
    assert!(rest.contains("anthropic"), "{rest}");
    assert!(rest.contains("OPENAI_API_KEY"), "{rest}");
}

#[test]
fn a_credential_store_that_does_not_parse_fails() {
    let home = Home::new("auth-broken");
    std::fs::write(home.agent().join("auth.json"), "[").unwrap();
    let run = home.doctor(&[], &[]);
    assert_eq!(check(&run, "sign-ins").0, "fail", "{}", text(&run));
    assert!(!run.status.success());
}

#[test]
fn doctor_checks_the_plugin_server_that_would_start_and_skips_an_untrusted_project() {
    let home = Home::new("mcp");
    let plugin = home.agent().join("plugins/demo");
    std::fs::create_dir_all(plugin.join("bin")).unwrap();
    std::fs::write(plugin.join("bin/server"), b"#!/bin/sh\n").unwrap();
    std::fs::write(
        plugin.join(".mcp.json"),
        r#"{"mcpServers":{"local":{"command":"${CLAUDE_PLUGIN_ROOT}/bin/server"}}}"#,
    )
    .unwrap();
    let work = home.root.join("work");
    std::fs::create_dir_all(work.join(".git")).unwrap();
    std::fs::write(
        work.join(".mcp.json"),
        r#"{"mcpServers":{"untrusted-project":{"command":"missing-command-xyz"}}}"#,
    )
    .unwrap();

    let run = home.doctor(&[], &[]);
    let all = text(&run);
    assert!(
        !all.contains("untrusted-project"),
        "checked a server the untrusted project would not start:\n{all}"
    );
    assert_eq!(check(&run, "mcp.local").0, "ok", "{all}");
    assert!(run.status.success(), "{all}");
}

#[test]
fn a_server_command_missing_from_path_fails() {
    let home = Home::new("mcp-missing");
    std::fs::write(
        home.agent().join("mcp.json"),
        r#"{"mcpServers":{"gone":{"command":"missing-command-xyz"}}}"#,
    )
    .unwrap();
    let run = home.doctor(&[], &[]);
    let (status, rest) = check(&run, "mcp.gone");
    assert_eq!(status, "fail", "{rest}");
    assert!(rest.contains("missing-command-xyz"), "{rest}");
    assert!(!run.status.success());
}

#[test]
fn the_session_check_leaves_no_session_behind() {
    let home = Home::new("sessions");
    let run = home.doctor(&[], &[]);
    assert_eq!(check(&run, "session folder").0, "ok", "{}", text(&run));
    let sessions = home.agent().join("sessions");
    let left: Vec<_> = walk(&sessions);
    assert!(left.is_empty(), "doctor left {left:?}");
}

fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

#[test]
fn the_terminal_check_reports_term_without_a_terminal() {
    let home = Home::new("terminal");
    let run = home.doctor(&[], &[]);
    let (status, rest) = check(&run, "terminal");
    assert_eq!(status, "warn", "stdin is not a terminal: {rest}");
    assert!(rest.contains("TERM=xterm-256color"), "{rest}");
}

#[test]
fn an_unknown_option_is_refused() {
    let home = Home::new("option");
    let run = home.doctor(&["--online"], &[]);
    assert!(!run.status.success(), "{}", text(&run));
    assert!(
        text(&run).contains("unknown option --online"),
        "{}",
        text(&run)
    );
}
