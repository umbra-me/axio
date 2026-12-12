//! With no sign-in, only a terminal asks the first-run questions: `-p`,
//! pipes, `work` and `CI` print one line naming the command to run and exit
//! non-zero, without asking, reading a key or making a network call.
//! `CI` at a terminal is checked in e2e/setup.py.

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};

const HINT: &str = "axio: not signed in; run ax setup or set ANTHROPIC_API_KEY\n";

struct Fixture {
    root: PathBuf,
    /// Stands in as the proxy: a connection to it is a network call.
    proxy: TcpListener,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let root =
            std::env::temp_dir().join(format!("axio-first-run-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["home", "work/.git", "tmp"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        proxy.set_nonblocking(true).unwrap();
        Fixture { root, proxy }
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)], stdin: Option<&str>) -> Output {
        let mut child = self.spawn(args, env, stdin.is_some());
        if let (Some(text), Some(mut input)) = (stdin, child.stdin.take()) {
            // axio may exit before it reads its input.
            let _ = input.write_all(text.as_bytes());
        }
        child.wait_with_output().unwrap()
    }

    fn spawn(&self, args: &[&str], env: &[(&str, &str)], stdin: bool) -> Child {
        let proxy = format!("http://{}", self.proxy.local_addr().unwrap());
        let mut axio = Command::new(env!("CARGO_BIN_EXE_axio"));
        axio.args(args)
            .current_dir(self.root.join("work"))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("TMPDIR", self.root.join("tmp"))
            .env("TEMP", self.root.join("tmp"))
            .env("TMP", self.root.join("tmp"))
            .env("NO_COLOR", "1")
            .env("LC_ALL", "C")
            .envs(env.iter().copied())
            .stdin(if stdin { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for name in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
            axio.env(name, &proxy);
        }
        for name in ["SystemRoot", "WINDIR"] {
            if let Some(value) = std::env::var_os(name) {
                axio.env(name, value);
            }
        }
        axio.spawn().unwrap()
    }

    /// The run printed the hint alone on stderr, asked nothing and exited
    /// non-zero.
    fn hinted(&self, what: &str, out: &Output) {
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{what} succeeded");
        assert!(stderr.ends_with(HINT), "{what}: {stderr:?}");
        assert_eq!(stderr.lines().count(), 1, "{what}: {stderr:?}");
        assert!(out.stdout.is_empty(), "{what}: {:?}", out.stdout);
        assert!(
            !self.root.join("home/.axio/agent/auth.json").exists(),
            "{what} saved a sign-in"
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        assert!(self.proxy.accept().is_err(), "a network call was made");
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn print_mode_with_no_sign_in_names_ax_setup_and_never_asks() {
    let f = Fixture::new("print");
    f.hinted("-p", &f.run(&["-p", "hello"], &[], None));
    // The prompt from stdin is not read either: the hint comes first.
    f.hinted("-p on stdin", &f.run(&["-p"], &[], Some("hello")));
}

#[test]
fn pipes_and_work_with_no_sign_in_name_ax_setup() {
    let f = Fixture::new("pipes");
    f.hinted("a pipe", &f.run(&[], &[], Some("hello")));
    let out = f.run(&["work", "say hello"], &[], None);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "work succeeded");
    assert!(
        stderr.contains("not signed in; run ax setup or set ANTHROPIC_API_KEY"),
        "{stderr}"
    );
    assert!(stderr.trim().lines().count() == 1, "{stderr:?}");
}

#[test]
fn setup_asks_only_at_a_terminal() {
    let f = Fixture::new("setup");
    let out = f.run(&["setup"], &[], Some(""));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(stderr.contains("ax setup asks at a terminal"), "{stderr}");
    let out = f.run(&["setup", "colours"], &[], None);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(stderr.contains("no setup step colours"), "{stderr}");
    assert!(stderr.contains("theme"), "names the steps: {stderr}");
}

#[test]
fn print_resume_names_ax_setup_before_any_session_is_picked() {
    let f = Fixture::new("resume");
    // The pick would read "1" from stdin; the hint comes before it.
    f.hinted("-p -r", &f.run(&["-p", "-r", "hello"], &[], Some("1\n")));
    f.hinted("-p -c", &f.run(&["-p", "-c", "hello"], &[], None));
}

#[test]
fn json_formats_with_no_sign_in_end_in_their_error_record() {
    let f = Fixture::new("json");
    for format in ["json", "stream-json"] {
        let out = f.run(&["-p", "--output-format", format, "hello"], &[], None);
        assert!(!out.status.success(), "{format} succeeded");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let last: Value = serde_json::from_str(stdout.lines().last().unwrap_or_default())
            .unwrap_or_else(|e| panic!("{format}: {e}: {stdout:?}"));
        assert_eq!(last["type"], "error", "{format}: {last}");
        assert_eq!(
            last["message"], "not signed in; run ax setup or set ANTHROPIC_API_KEY",
            "{format}: {last}"
        );
        assert!(
            !f.root.join("home/.axio/agent/auth.json").exists(),
            "{format} saved a sign-in"
        );
    }
}

#[test]
fn listings_need_no_sign_in() {
    let f = Fixture::new("listings");
    let out = f.run(&["agents"], &[], None);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn acp_answers_a_prompt_with_no_sign_in_with_an_error_naming_ax_setup() {
    let f = Fixture::new("acp");
    let mut child = f.spawn(&["acp"], &[], true);
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut call = |id: u64, method: &str, params: Value| -> Value {
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(input, "{line}").unwrap();
        input.flush().unwrap();
        loop {
            let reply: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            if reply["id"] == id {
                return reply;
            }
        }
    };
    // The handshake and a new session need no sign-in, so a client can
    // list and load sessions.
    let init = call(
        1,
        "initialize",
        json!({"protocolVersion": 1, "clientCapabilities": {}}),
    );
    assert_eq!(init["result"]["protocolVersion"], 1, "{init}");
    let new = call(
        2,
        "session/new",
        json!({"cwd": f.root.join("work"), "mcpServers": []}),
    );
    let sid = new["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{new}"))
        .to_string();
    let prompt = call(
        3,
        "session/prompt",
        json!({"sessionId": sid, "prompt": [{"type": "text", "text": "hello"}]}),
    );
    assert_eq!(prompt["error"]["code"], -32000, "{prompt}");
    assert_eq!(
        prompt["error"]["message"], "not signed in; run ax setup or set ANTHROPIC_API_KEY",
        "{prompt}"
    );
    child.kill().unwrap();
    child.wait().unwrap();
}
