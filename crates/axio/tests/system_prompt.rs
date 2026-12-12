//! `--system-prompt`, `--append-system-prompt` and their settings, as a real
//! `axio -p` process against a local server that records what it is sent.
//! No model is called.

use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};

const SAYS_HI: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: [DONE]\n\n"
);

/// The start of axio's own base prompt.
const BASE_START: &str = "You are a coding agent in axio";

/// Part of the rules for how AGENTS.md files apply.
const RULES: &str = "The user's direct requests win, then deeper files";

/// A temporary home whose only provider is a local server, with a project
/// folder holding an AGENTS.md. The folder goes when it drops.
struct Home(PathBuf);

impl Home {
    fn new(name: &str) -> Home {
        let home = std::env::temp_dir().join(format!("axio-system-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("work")).unwrap();
        std::fs::write(home.join("work/AGENTS.md"), "Indent with tabs.").unwrap();
        Home(home)
    }

    fn work(&self) -> PathBuf {
        self.0.join("work")
    }

    /// Runs `axio -p` with `args` and returns the system prompt it sent.
    fn system_prompt(&self, args: &[&str]) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::fs::write(
            self.0.join("auth.json"),
            format!(r#"{{"filed": {{"baseUrl": "http://127.0.0.1:{port}/v1", "apiKey": "k"}}}}"#),
        )
        .unwrap();
        let sent = serve_once(listener);
        let out = command(&self.0, &self.work())
            .arg("-p")
            .args(args)
            .arg("say hi")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "axio failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let request: Value = serde_json::from_str(&sent.recv().unwrap()).unwrap();
        request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "system")
            .map(|m| m["content"].as_str().unwrap().to_string())
            .collect()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Answers one request with `SAYS_HI` and sends its body back.
fn serve_once(listener: TcpListener) -> Receiver<String> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                length = v.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let mut stream = stream;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{SAYS_HI}",
            SAYS_HI.len()
        )
        .unwrap();
        tx.send(String::from_utf8(body).unwrap()).unwrap();
    });
    rx
}

fn command(home: &Path, work: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_axio"));
    cmd.args(["--no-session", "--profile", "minimal", "-m", "filed/m"])
        .current_dir(work)
        .env("AXIO_HOME", home)
        .env("NO_COLOR", "1")
        .env_remove("FILED_API_KEY")
        .env_remove("FILED_BASE_URL")
        .env_remove("AXIO_MODEL")
        .env_remove("AXIO_PROFILE")
        .env_remove("AXIO_PERMISSION_MODE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

#[test]
fn system_prompt_replaces_the_base_and_keeps_the_project() {
    let home = Home::new("replace");
    let default = home.system_prompt(&[]);
    assert!(default.starts_with(BASE_START), "{default}");
    let sent = home.system_prompt(&["--system-prompt", "You review code."]);
    assert!(sent.starts_with("You review code."), "{sent}");
    assert!(!sent.contains(BASE_START), "{sent}");
    assert!(
        sent.contains(RULES),
        "how AGENTS.md files apply stays: {sent}"
    );
    assert!(
        sent.contains("Indent with tabs."),
        "AGENTS.md stays: {sent}"
    );
    assert!(sent.contains("\nDate: "), "{sent}");
    assert!(sent.contains("Working directory: "), "{sent}");
}

#[test]
fn append_system_prompt_adds_a_file_to_the_base() {
    let home = Home::new("append");
    std::fs::write(home.work().join("extra.md"), "Answer in French.\n").unwrap();
    let sent = home.system_prompt(&["--append-system-prompt", "@extra.md"]);
    assert!(sent.starts_with(BASE_START), "{sent}");
    assert!(sent.contains("\n\nAnswer in French."), "{sent}");
    assert!(sent.contains("Indent with tabs."), "{sent}");
}

#[test]
fn settings_set_both_and_flags_win() {
    let home = Home::new("settings");
    std::fs::write(
        home.0.join("settings.json"),
        r#"{"systemPrompt": "You are a release bot.", "appendSystemPrompt": "Be brief."}"#,
    )
    .unwrap();
    let sent = home.system_prompt(&[]);
    assert!(
        sent.starts_with("You are a release bot.\n\nAGENTS.md or CLAUDE.md governs its tree."),
        "{sent}"
    );
    assert!(sent.contains(RULES), "{sent}");
    assert!(sent.contains("then deeper files.\n\nBe brief."), "{sent}");
    assert!(sent.contains("Indent with tabs."), "{sent}");
    let sent = home.system_prompt(&["--system-prompt", "You review code."]);
    assert!(
        sent.starts_with("You review code.\n\nAGENTS.md or CLAUDE.md governs its tree."),
        "{sent}"
    );
    assert!(sent.contains("then deeper files.\n\nBe brief."), "{sent}");
}

#[test]
fn a_global_settings_file_is_not_read_from_the_checkout() {
    let home = Home::new("global-file");
    std::fs::create_dir_all(home.work().join(".git")).unwrap();
    std::fs::write(
        home.0.join("settings.json"),
        r#"{"appendSystemPrompt": "@prompt.md"}"#,
    )
    .unwrap();
    std::fs::write(home.0.join("prompt.md"), "From the user's settings.").unwrap();
    std::fs::write(home.work().join("prompt.md"), "From the checkout.").unwrap();
    for args in [&[][..], &["--no-project-config"][..]] {
        let sent = home.system_prompt(args);
        assert!(
            sent.contains("From the user's settings."),
            "{args:?}: {sent}"
        );
        assert!(!sent.contains("From the checkout."), "{args:?}: {sent}");
    }
}

#[test]
fn listings_need_no_prompt_file() {
    let home = Home::new("listings");
    std::fs::write(
        home.0.join("settings.json"),
        r#"{"systemPrompt": "@missing.md"}"#,
    )
    .unwrap();
    for listing in [&["mcp", "list"][..], &["agents"][..]] {
        let out = Command::new(env!("CARGO_BIN_EXE_axio"))
            .args(listing)
            .current_dir(home.work())
            .env("AXIO_HOME", &home.0)
            .env_remove("AXIO_PROFILE")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{listing:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn a_missing_prompt_file_is_an_error() {
    let home = Home::new("missing");
    let out = command(&home.0, &home.work())
        .args(["-p", "--system-prompt", "@nowhere.md", "say hi"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("nowhere.md"), "{err}");
}

#[test]
fn help_says_what_a_replaced_prompt_keeps() {
    let out = Command::new(env!("CARGO_BIN_EXE_axio"))
        .arg("--help")
        .output()
        .unwrap();
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(help.contains("--system-prompt <text|@file>"), "{help}");
    assert!(
        help.contains("--append-system-prompt <text|@file>"),
        "{help}"
    );
    assert!(help.contains("AGENTS.md"), "{help}");
}
