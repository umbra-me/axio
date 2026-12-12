//! `_axio/options`: what a new session would offer, asked before any session.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

/// Removes every variable that could sign axio in or point it at a real
/// service, so a developer's shell never leaks into these tests and no
/// child sends a real key anywhere. Tests add their own after this.
fn clean(cmd: &mut Command) -> &mut Command {
    for name in [
        "AXIO_MODEL",
        "AXIO_EFFORT",
        "AXIO_PERMISSION_MODE",
        "AXIO_PROFILE",
        "AXIO_DEPTH",
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_BASE_URL",
        "OPENAI_API_KEY",
        "OPENAI_BASE_URL",
        "RESPONSES_API_KEY",
        "RESPONSES_BASE_URL",
        "OPENROUTER_API_KEY",
        "OPENROUTER_BASE_URL",
        "OLLAMA_API_KEY",
        "OLLAMA_CLOUD_API_KEY",
        "OLLAMA_CLOUD_BASE_URL",
        "OPENCODE_API_KEY",
        "OPENCODE_GO_API_KEY",
        "OPENCODE_GO_BASE_URL",
    ] {
        cmd.env_remove(name);
    }
    cmd
}

#[test]
fn options_come_before_a_session_and_start_nothing() {
    let home = std::env::temp_dir().join(format!("axio-acp-options-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let project = home.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        home.join("settings.json"),
        json!({"model": "anthropic/claude-opus-5-5", "effort": "low",
               "permissions": {"defaultMode": "plan"}})
        .to_string(),
    )
    .unwrap();
    // An MCP server that leaves a mark when something starts it.
    let mark = home.join("mcp-started");
    std::fs::write(
        home.join("mcp.json"),
        json!({"mcpServers": {"mark": {"command": "sh",
            "args": ["-c", format!("touch '{}'; cat", mark.display())]}}})
        .to_string(),
    )
    .unwrap();

    let mut child = clean(&mut Command::new(env!("CARGO_BIN_EXE_axio")))
        .arg("acp")
        .current_dir(&project)
        .env("AXIO_HOME", &home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut ask = |id: u64, method: &str, params: Value| -> Value {
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
        loop {
            let mut line = String::new();
            assert!(out.read_line(&mut line).unwrap() > 0, "axio acp ended");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == id && v.get("method").is_none() {
                return v;
            }
        }
    };
    let init = ask(1, "initialize", json!({"protocolVersion": 1}));
    assert_eq!(
        init["result"]["agentCapabilities"]["_meta"]["axio"]["options"],
        true
    );
    let r = ask(2, "_axio/options", json!({"cwd": project}));
    let _ = child.kill();
    let _ = child.wait();

    let options = r["result"]["configOptions"]
        .as_array()
        .unwrap_or_else(|| panic!("{r:#}"));
    let current = |id: &str| {
        options
            .iter()
            .find(|o| o["id"] == id)
            .map(|o| o["currentValue"].clone())
    };
    assert_eq!(current("model"), Some(json!("anthropic/claude-opus-5-5")));
    assert_eq!(current("effort"), Some(json!("low")));
    assert_eq!(current("mode"), Some(json!("plan")));
    // No key is saved here and none is in the environment.
    assert_eq!(r["result"]["_meta"]["axio"]["signedIn"], json!([]));
    assert!(
        !home.join("sessions").exists(),
        "a session file was written"
    );
    assert!(!mark.exists(), "an MCP server was started");

    let relative = {
        let mut c = clean(&mut Command::new(env!("CARGO_BIN_EXE_axio")))
            .arg("acp")
            .env("AXIO_HOME", &home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut i = c.stdin.take().unwrap();
        writeln!(
            i,
            "{}",
            json!({"jsonrpc": "2.0", "id": 1, "method": "_axio/options", "params": {"cwd": "here"}})
        )
        .unwrap();
        drop(i);
        let mut line = String::new();
        BufReader::new(c.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let _ = c.wait();
        serde_json::from_str::<Value>(&line).unwrap()
    };
    assert!(relative["error"].is_object(), "{relative:#}");
    std::fs::remove_dir_all(home).unwrap();
}

/// One `_axio/options` answer from an `axio acp` with `home` as its home
/// and `env` added to its environment.
fn options_of(home: &std::path::Path, project: &std::path::Path, env: &[(&str, &str)]) -> Value {
    let mut child = clean(&mut Command::new(env!("CARGO_BIN_EXE_axio")))
        .arg("acp")
        .current_dir(project)
        .env("AXIO_HOME", home)
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    for (id, method, params) in [
        (1, "initialize", json!({"protocolVersion": 1})),
        (2, "_axio/options", json!({"cwd": project})),
    ] {
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(stdin, "{msg}").unwrap();
    }
    stdin.flush().unwrap();
    let answer = loop {
        let mut line = String::new();
        assert!(out.read_line(&mut line).unwrap() > 0, "axio acp ended");
        let v: Value = serde_json::from_str(&line).unwrap();
        if v["id"] == 2 && v.get("method").is_none() {
            break v;
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    answer
}

#[test]
fn lists_models_from_a_configured_responses_endpoint() {
    let home = std::env::temp_dir().join(format!("axio-acp-responses-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/gateway/v1", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .unwrap();
        let mut lines = BufReader::new(&mut stream).lines();
        assert_eq!(
            lines.next().unwrap().unwrap(),
            "GET /gateway/v1/models HTTP/1.1"
        );
        let authenticated = lines
            .map(Result::unwrap)
            .take_while(|line| !line.is_empty())
            .any(|line| line.eq_ignore_ascii_case("authorization: Bearer fixture"));
        assert!(authenticated, "expected the endpoint's bearer key");
        let body = r#"{"data":[{"id":"fixture-model"}]}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let r = options_of(
        &home,
        &home,
        &[
            ("RESPONSES_BASE_URL", &base),
            ("RESPONSES_API_KEY", "fixture"),
        ],
    );
    std::fs::remove_dir_all(home).unwrap();
    assert_eq!(
        r["result"]["_meta"]["axio"]["signedIn"],
        json!(["responses"])
    );
    let models = r["result"]["configOptions"][0]["options"]
        .as_array()
        .unwrap();
    assert!(
        models
            .iter()
            .any(|model| model["value"] == "responses/fixture-model")
    );
    server.join().unwrap();
}

#[test]
fn responses_model_discovery_uses_a_short_timeout() {
    let home =
        std::env::temp_dir().join(format!("axio-acp-responses-timeout-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let (accepted, start) = std::sync::mpsc::channel();
    let (finish, wait) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let (_stream, _) = listener.accept().unwrap();
        accepted.send(std::time::Instant::now()).unwrap();
        let _ = wait.recv();
    });
    let r = options_of(
        &home,
        &home,
        &[
            ("RESPONSES_BASE_URL", &base),
            ("RESPONSES_API_KEY", "fixture"),
        ],
    );
    let elapsed = start
        .try_recv()
        .expect("a discovery request reached the server")
        .elapsed();
    drop(finish);
    std::fs::remove_dir_all(home).unwrap();
    assert!(r["result"].is_object());
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "discovery waited {elapsed:?}"
    );
}

#[test]
fn https_responses_discovery_uses_connect_without_sending_the_bearer_key() {
    let home =
        std::env::temp_dir().join(format!("axio-acp-responses-proxy-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    let (send, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (stream, _) = proxy.accept().unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let lines: Vec<_> = BufReader::new(stream)
            .lines()
            .map(Result::unwrap)
            .take_while(|line| !line.is_empty())
            .collect();
        let connect = lines
            .first()
            .is_some_and(|line| line.starts_with("CONNECT 127.0.0.1:9 "));
        let no_bearer = lines.iter().all(|line| {
            !line.to_ascii_lowercase().starts_with("authorization:")
                && !line.contains("fixture-key")
        });
        send.send((connect, no_bearer)).unwrap();
    });
    let r = options_of(
        &home,
        &home,
        &[
            ("RESPONSES_BASE_URL", "https://127.0.0.1:9/v1"),
            ("RESPONSES_API_KEY", "fixture-key"),
            ("HTTPS_PROXY", &proxy_url),
            ("ALL_PROXY", &proxy_url),
            ("NO_PROXY", ""),
        ],
    );
    std::fs::remove_dir_all(home).unwrap();
    assert!(r["result"].is_object());
    assert_eq!(received.try_recv().ok(), Some((true, true)));
}

#[test]
fn options_say_who_is_signed_in() {
    let home = std::env::temp_dir().join(format!("axio-acp-signed-in-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let project = home.join("project");
    std::fs::create_dir_all(&project).unwrap();
    // A saved key, and an address nothing listens on, so listing its models
    // fails at once without leaving the machine.
    std::fs::write(
        home.join("auth.json"),
        json!({"anthropic": {"apiKey": "k", "baseUrl": "http://127.0.0.1:9"}}).to_string(),
    )
    .unwrap();
    let r = options_of(&home, &project, &[]);
    assert_eq!(
        r["result"]["_meta"]["axio"]["signedIn"],
        json!(["anthropic"]),
        "{r:#}"
    );

    // An endpoint set up only through the environment has no saved entry,
    // but a session on it would work, so it counts.
    let r = options_of(
        &home,
        &project,
        &[
            ("AXIO_MODEL", "local/m"),
            ("LOCAL_BASE_URL", "http://127.0.0.1:9/v1"),
        ],
    );
    assert_eq!(
        r["result"]["_meta"]["axio"]["signedIn"],
        json!(["anthropic", "local"]),
        "{r:#}"
    );
}

#[test]
fn a_key_in_the_services_own_name_counts_as_signed_in() {
    let home = std::env::temp_dir().join(format!("axio-acp-own-name-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let project = home.join("project");
    std::fs::create_dir_all(&project).unwrap();
    // OpenCode's own tools read OPENCODE_API_KEY, so a key set for them signs
    // axio in too. OLLAMA_API_KEY is often a local Ollama's, so it does not
    // sign axio in to Ollama Cloud. The addresses have nothing listening, so
    // listing models fails at once without leaving the machine.
    let r = options_of(
        &home,
        &project,
        &[
            ("OPENCODE_API_KEY", "k"),
            ("OPENCODE_GO_BASE_URL", "http://127.0.0.1:9"),
            ("OLLAMA_API_KEY", "k"),
            ("OLLAMA_CLOUD_BASE_URL", "http://127.0.0.1:9"),
        ],
    );
    assert_eq!(
        r["result"]["_meta"]["axio"]["signedIn"],
        json!(["opencode-go"]),
        "{r:#}"
    );
    std::fs::remove_dir_all(home).unwrap();
}
