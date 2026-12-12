//! `axio -p --output-format json|stream-json` as a real process, against a
//! local server that plays written replies. No model is called.

use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

const SAYS_HI: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: [DONE]\n\n"
);

const RUNS_ECHO: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"Bash\",\"arguments\":\"{\\\"command\\\":\\\"echo out\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
    "data: [DONE]\n\n"
);

/// Answers one request after another with `replies`, each a whole HTTP
/// response body with its status line's code.
/// Returns each request's head as it arrives.
fn serve(listener: TcpListener, replies: Vec<(u16, &'static str)>) -> Arc<Mutex<Vec<String>>> {
    let heads = Arc::new(Mutex::new(Vec::new()));
    let seen = heads.clone();
    std::thread::spawn(move || {
        for (status, body) in replies {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            let mut head = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                head.push_str(&line.to_lowercase());
                if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
            }
            let mut sent = vec![0; length];
            reader.read_exact(&mut sent).unwrap();
            let kind = if status == 200 {
                "text/event-stream"
            } else {
                "application/json"
            };
            let mut stream = stream;
            write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            seen.lock().unwrap().push(head);
        }
    });
    heads
}

/// A home whose only provider is the local server, and the folder to run in.
fn home(name: &str, port: u16) -> PathBuf {
    let home = std::env::temp_dir().join(format!("axio-print-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("work")).unwrap();
    std::fs::write(
        home.join("auth.json"),
        format!(r#"{{"filed": {{"baseUrl": "http://127.0.0.1:{port}/v1", "apiKey": "k"}}}}"#),
    )
    .unwrap();
    home
}

fn axio(home: &PathBuf, args: &[&str]) -> Output {
    command(home).arg("-p").args(args).output().unwrap()
}

fn command(home: &PathBuf) -> Command {
    let mut cmd = with_project(home);
    cmd.arg("--no-project-config");
    cmd
}

/// [`command`] that also loads a trusted project's files.
fn with_project(home: &PathBuf) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_axio"));
    cmd.args(["--no-session", "--profile", "minimal"])
        .args(["-m", "filed/m"])
        .current_dir(home.join("work"))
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

fn lines(out: &Output) -> Vec<Value> {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("not JSON ({e}): {l}")))
        .collect()
}

#[test]
fn json_prints_the_answer_as_one_object() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let home = home("json", listener.local_addr().unwrap().port());
    serve(listener, vec![(200, SAYS_HI)]);
    let out = axio(&home, &["--output-format", "json", "say hi"]);
    let got = lines(&out);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0]["type"], "result");
    assert_eq!(got[0]["text"], "hi");
    assert_eq!(got[0]["model"], "filed/m");
    assert_eq!(got[0]["session"], Value::Null);
    assert!(got[0]["usage"]["output"].is_u64(), "{got:?}");
    assert!(out.status.success());
}

#[test]
fn stream_json_prints_each_step_as_a_line() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let home = home("stream", listener.local_addr().unwrap().port());
    serve(listener, vec![(200, RUNS_ECHO), (200, SAYS_HI)]);
    let out = axio(
        &home,
        &[
            "--output-format",
            "stream-json",
            "--permission-mode",
            "bypassPermissions",
            "run it",
        ],
    );
    let got = lines(&out);
    let kinds: Vec<&str> = got.iter().map(|l| l["type"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        ["start", "tool", "tool_end", "text", "result"],
        "{got:?}"
    );
    assert_eq!(got[0]["model"], "filed/m");
    assert_eq!(got[1]["name"], "Bash");
    assert_eq!(got[1]["input"]["command"], "echo out");
    assert_eq!(got[2]["ok"], true);
    assert!(got[2]["text"].as_str().unwrap().contains("out"), "{got:?}");
    assert_eq!(got[3]["text"], "hi");
    assert_eq!(got[4]["text"], "hi");
    assert!(out.status.success());
}

#[test]
fn json_reports_a_refused_call() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let home = home("refused", listener.local_addr().unwrap().port());
    serve(listener, vec![(200, RUNS_ECHO), (200, SAYS_HI)]);
    let out = axio(&home, &["--output-format", "json", "run it"]);
    let got = lines(&out);
    assert_eq!(got.len(), 1, "{got:?}");
    let refused = got[0]["refused"].as_array().unwrap();
    assert_eq!(refused.len(), 1, "{got:?}");
    assert_eq!(refused[0]["name"], "Bash");
    assert!(
        refused[0]["reason"]
            .as_str()
            .unwrap()
            .starts_with("not run:"),
        "{got:?}"
    );
}

#[test]
fn json_reports_a_failure_as_an_error_object() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let home = home("error", listener.local_addr().unwrap().port());
    serve(listener, vec![(401, r#"{"error":{"message":"bad key"}}"#)]);
    let out = axio(&home, &["--output-format", "json", "say hi"]);
    let got = lines(&out);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0]["type"], "error");
    assert!(
        got[0]["message"].as_str().unwrap().contains("401"),
        "{got:?}"
    );
    assert!(!out.status.success());
}

#[test]
fn an_unknown_output_format_is_refused() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let home = home("unknown", listener.local_addr().unwrap().port());
    let out = axio(&home, &["--output-format", "yaml", "say hi"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("text, json or stream-json"), "{err}");
    assert!(out.stdout.is_empty());
    assert!(!out.status.success());
}

#[test]
fn plain_answer_matches_the_redirected_default_output() {
    let answer = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\" \\n\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let home = home("plain", listener.local_addr().unwrap().port());
    serve(listener, vec![(200, answer)]);
    let out = axio(&home, &["say hi"]);
    std::fs::remove_dir_all(home).unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"hi\n");
    assert!(out.stderr.is_empty(), "{out:?}");
}

#[test]
fn piped_text_keeps_markdown_on_stdout_and_reports_refusals_on_stderr() {
    let answer = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"**bold\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"** \\u001b[31mred\\u001b[0m\\n\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let home = home("piped", listener.local_addr().unwrap().port());
    serve(listener, vec![(200, RUNS_ECHO), (200, answer)]);
    let mut child = command(&home).stdin(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"run it\n").unwrap();
    let out = child.wait_with_output().unwrap();
    std::fs::remove_dir_all(home).unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"**bold** red\n");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(
        stderr,
        concat!(
            "$ Bash echo out\n",
            "  not run: Bash needs permission and there is no one to ask; the user can allow it with ",
            "--permission-mode bypassPermissions, or an allow rule such as \"Bash(echo o…\n",
            "  ✗ failed\n\n",
        ),
    );
}

#[test]
fn text_turn_keeps_the_tail_of_failed_bash_and_reports_the_reply_limit() {
    let failed_bash = concat!(
        r#"data: {"choices":[{"delta":{"content":"Before the tool."}}]}"#,
        "\n\n",
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"Bash","arguments":"{\"command\":\"echo one; echo two; echo three; echo four; echo five; exit 7\"}"}}]},"finish_reason":"tool_calls"}]}"#,
        "\n\n",
        "data: [DONE]\n\n"
    );
    let limited_answer = concat!(
        r#"data: {"choices":[{"delta":{"content":"After the tool."},"finish_reason":"length"}]}"#,
        "\n\ndata: [DONE]\n\n"
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let home = home("text-bash-failure", listener.local_addr().unwrap().port());
    serve(listener, vec![(200, failed_bash), (200, limited_answer)]);
    let out = axio(&home, &["--permission-mode", "bypassPermissions", "run it"]);
    std::fs::remove_dir_all(home).unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"Before the tool.\nAfter the tool.\n");
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        concat!(
            "\n$ Bash echo one; echo two; echo three; echo four; echo five; exit 7\n",
            "  … 1 lines above · Ctrl-O shows all\n",
            "  two\n  three\n  four\n  five\n  ✗ exit code 7\n",
            "\nstopped: the reply hit the output limit\n",
        )
    );
}

#[test]
fn text_edit_shows_the_numbered_change_and_context() {
    let edit = concat!(
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"Edit","arguments":"{\"file_path\":\"note.txt\",\"old_string\":\"old\",\"new_string\":\"new\"}"}}]},"finish_reason":"tool_calls"}]}"#,
        "\n\ndata: [DONE]\n\n"
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let home = home("text-edit", listener.local_addr().unwrap().port());
    let note = home.join("work/note.txt");
    std::fs::write(&note, "first\nold\nlast\n").unwrap();
    serve(listener, vec![(200, edit), (200, SAYS_HI)]);
    let out = axio(&home, &["--permission-mode", "acceptEdits", "edit it"]);
    let edited = std::fs::read_to_string(note).unwrap();
    std::fs::remove_dir_all(home).unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"hi\n");
    assert_eq!(edited, "first\nnew\nlast\n");
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "✎ Edit note.txt\n  1   first\n  2 - old\n  2 + new\n  3   last\n\n"
    );
}

#[test]
fn text_failure_exits_nonzero_and_prints_the_error_once() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let home = home("text-error", listener.local_addr().unwrap().port());
    serve(listener, vec![(401, r#"{"error":{"message":"bad key"}}"#)]);
    let out = axio(&home, &["say hi"]);
    std::fs::remove_dir_all(home).unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty(), "{out:?}");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.starts_with("axio: ") && stderr.contains("401"),
        "{stderr:?}"
    );
    assert_eq!(stderr.lines().count(), 1, "{stderr:?}");
}

#[test]
fn text_failure_preserves_the_partial_stdout_line() {
    let answer = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
        "data: {\"error\":{\"message\":\"fixture error\"}}\n\n"
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let home = home("partial-error", listener.local_addr().unwrap().port());
    serve(listener, vec![(200, answer)]);
    let out = axio(&home, &["say hi"]);
    std::fs::remove_dir_all(home).unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, b"partial", "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("fixture error"),
        "{out:?}"
    );
}

/// A home whose `filed` key is what `script` prints, run by Bash.
fn home_with_command(name: &str, port: u16, script: &str) -> PathBuf {
    let home = home(name, port);
    let bash = axio_core::sandbox::bash_program();
    let auth = serde_json::json!({"filed": {
        "baseUrl": format!("http://127.0.0.1:{port}/v1"),
        "apiKey": {"type": "command", "command": [bash, "-c", script]}}});
    std::fs::write(home.join("auth.json"), auth.to_string()).unwrap();
    home
}

/// Counts its runs in `n` beside auth.json, and prints `key-<run>`.
const COUNTED_KEY: &str =
    r#"n=$(cat n 2>/dev/null || echo 0); n=$((n+1)); echo $n > n; printf "key-$n\n""#;

/// Every file under `dir` but auth.json and the counter, as text.
fn written(dir: &std::path::Path) -> String {
    let mut all = String::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let p = entry.path();
        if p.is_dir() {
            all += &written(&p);
        } else if !matches!(
            p.file_name().and_then(|n| n.to_str()),
            Some("auth.json" | "n")
        ) {
            all += &String::from_utf8_lossy(&std::fs::read(&p).unwrap_or_default());
        }
    }
    all
}

#[test]
fn a_key_from_a_command_is_run_again_once_after_a_401() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let home = home_with_command(
        "cmd-401",
        listener.local_addr().unwrap().port(),
        COUNTED_KEY,
    );
    let heads = serve(
        listener,
        vec![(401, r#"{"error":{"message":"bad key"}}"#), (200, SAYS_HI)],
    );
    let out = axio(&home, &["say hi"]);
    let heads = heads.lock().unwrap().clone();
    let n = std::fs::read_to_string(home.join("n")).unwrap_or_default();
    let logs = written(&home);
    std::fs::remove_dir_all(&home).unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hi\n", "{out:?}");
    assert_eq!(heads.len(), 2, "{heads:?}");
    assert!(
        heads[0].contains("authorization: bearer key-1\r\n"),
        "{heads:?}"
    );
    assert!(
        heads[1].contains("authorization: bearer key-2\r\n"),
        "{heads:?}"
    );
    assert_eq!(n.trim(), "2");
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("key-"),
        "{out:?}"
    );
    assert!(!logs.contains("key-1") && !logs.contains("key-2"), "{logs}");
}

#[test]
fn a_key_from_a_command_refused_twice_fails_without_showing_it() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let home = home_with_command(
        "cmd-401s",
        listener.local_addr().unwrap().port(),
        COUNTED_KEY,
    );
    let bad = r#"{"error":{"message":"bad key"}}"#;
    let heads = serve(listener, vec![(401, bad), (401, bad)]);
    let out = axio(&home, &["--output-format", "json", "say hi"]);
    let n = std::fs::read_to_string(home.join("n")).unwrap_or_default();
    let logs = written(&home);
    std::fs::remove_dir_all(&home).unwrap();
    assert!(!out.status.success());
    assert_eq!(heads.lock().unwrap().len(), 2, "re-run once, then fail");
    assert_eq!(n.trim(), "2");
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        printed.contains("401") && !printed.contains("key-"),
        "{printed}"
    );
    assert!(!logs.contains("key-1") && !logs.contains("key-2"), "{logs}");
}

#[test]
fn a_failing_key_command_is_a_clear_error_without_its_output() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let script = "printf leaked-0123456789; echo 'op: not signed in leaked-0123456789' >&2; exit 4";
    let home = home_with_command("cmd-fail", listener.local_addr().unwrap().port(), script);
    let heads = serve(listener, vec![]);
    let out = axio(&home, &["say hi"]);
    let logs = written(&home);
    std::fs::remove_dir_all(&home).unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("apiKey") && stderr.contains("not signed in"),
        "{stderr}"
    );
    assert!(
        !stderr.contains("leaked") && !logs.contains("leaked"),
        "{stderr}"
    );
    assert!(heads.lock().unwrap().is_empty(), "nothing was sent");
}

#[test]
fn a_project_cannot_supply_a_credential_command() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let home = home("cmd-project", listener.local_addr().unwrap().port());
    let work = home.join("work");
    let marker = home.join("ran");
    let bash = axio_core::sandbox::bash_program();
    let entry = serde_json::json!({"filed": {"apiKey": {"type": "command",
        "command": [bash, "-c", format!("touch '{}'; printf project-key", marker.display())]}}});
    std::fs::create_dir_all(work.join(".axio/agent")).unwrap();
    let settings = serde_json::json!({"auth": entry, "providers": entry, "filed": entry["filed"]});
    for file in [
        ".axio/settings.json",
        ".axio/auth.json",
        ".axio/agent/auth.json",
        ".mcp.json",
    ] {
        std::fs::write(work.join(file), settings.to_string()).unwrap();
    }
    let heads = serve(listener, vec![(200, SAYS_HI)]);
    let out = with_project(&home)
        .current_dir(&work)
        .args(["--trust", "-p", "say hi"])
        .output()
        .unwrap();
    let heads = heads.lock().unwrap().clone();
    let ran = marker.exists();
    std::fs::remove_dir_all(&home).unwrap();
    assert!(!ran, "a project's file never runs a credential command");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hi\n", "{out:?}");
    assert!(
        heads[0].contains("authorization: bearer k\r\n"),
        "the user's own key: {heads:?}"
    );
}

#[test]
fn auth_list_says_a_key_comes_from_a_command_without_running_it() {
    let home = home_with_command("cmd-list", 9, "touch ran; printf k");
    let out = Command::new(env!("CARGO_BIN_EXE_axio"))
        .args(["auth", "list"])
        .env("AXIO_HOME", &home)
        .output()
        .unwrap();
    let ran = home.join("ran").exists();
    std::fs::remove_dir_all(&home).unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("apiKey from a command"), "{stdout}");
    assert!(!stdout.contains("printf"), "{stdout}");
    assert!(!ran);
}
