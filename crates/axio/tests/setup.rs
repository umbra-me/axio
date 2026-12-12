//! Startup's side effects as the binary shows them: the notices on stderr,
//! their order, where `axio mcp` and `axio agents` stop, the numbered
//! session picker, and the same notices over ACP. No model is called.

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime};

/// A scratch folder with an axio home, a user home and a project, removed
/// when the test ends.
struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let root = std::env::temp_dir().join(format!("axio-setup-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["axio-home", "home", "work/.git", "tmp"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        Fixture { root }
    }

    fn home(&self) -> PathBuf {
        self.root.join("axio-home")
    }

    fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Every kind of startup notice: a duplicate skill, a rule that does not
    /// parse, a hook and an MCP server that cannot load, a server that fails
    /// to start, and a role file with an error. The project's configuration
    /// needs trust.
    fn noisy(&self) {
        self.write(
            "axio-home/settings.json",
            &json!({
                "permissions": {"allow": ["Bash(echo"], "deny": ["Read"]},
                "hooks": {"Nonsense": [{"hooks": [{"type": "command", "command": "true"}]}]},
            })
            .to_string(),
        );
        self.write(
            "axio-home/mcp.json",
            &json!({"mcpServers": {
                "absent": {"command": "axio-setup-no-such-program"},
                "nowhere": {"type": "http"},
            }})
            .to_string(),
        );
        self.write("axio-home/skills/pdf/SKILL.md", "---\nname: pdf\n---\nmine");
        self.write("axio-home/agents/odd.md", "---\nmaxTurns: lots\n---\nbody");
        self.write("work/.axio/settings.json", "{}");
        self.write(
            "work/.axio/skills/pdf/SKILL.md",
            "---\nname: pdf\n---\ntheirs",
        );
    }

    /// A saved key, so a run with no prompt gets as far as finding none
    /// instead of stopping at the sign-in hint. No request is made.
    fn signed_in(&self) {
        self.write(
            "axio-home/auth.json",
            r#"{"anthropic": {"apiKey": "never-sent"}}"#,
        );
    }

    fn command(&self) -> Command {
        let mut axio = Command::new(env!("CARGO_BIN_EXE_axio"));
        axio.current_dir(self.work())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("TMPDIR", self.root.join("tmp"))
            .env("TEMP", self.root.join("tmp"))
            .env("TMP", self.root.join("tmp"))
            .env("AXIO_HOME", self.home())
            .env("NO_COLOR", "1")
            .env("LC_ALL", "C");
        for name in ["SystemRoot", "WINDIR"] {
            if let Some(value) = std::env::var_os(name) {
                axio.env(name, value);
            }
        }
        axio
    }

    fn run(&self, args: &[&str], stdin: &str) -> Output {
        let mut child = self
            .command()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        // axio may exit before reading its input (it refused the arguments,
        // say); the output below is what the test checks.
        match input.write_all(stdin.as_bytes()) {
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
            r => r.unwrap(),
        }
        drop(input);
        child.wait_with_output().unwrap()
    }

    /// Output with this fixture's folders as `<ROOT>` and `/` separators.
    fn text(&self, bytes: &[u8]) -> String {
        let text = String::from_utf8_lossy(bytes);
        let mut roots = vec![self.root.display().to_string()];
        if let Ok(real) = self.root.canonicalize() {
            roots.insert(0, real.display().to_string());
        }
        let mut text = text.into_owned();
        for root in roots {
            text = text.replace(&root, "<ROOT>");
        }
        // The operating system's words for a missing program.
        for missing in [
            "No such file or directory (os error 2)",
            "The system cannot find the file specified. (os error 2)",
            "program not found",
        ] {
            text = text.replace(missing, "<NOT FOUND>");
        }
        text.replace('\\', "/")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn startup_notices_keep_their_order_and_bytes() {
    let f = Fixture::new("notices");
    f.noisy();
    f.signed_in();

    // Trusted for this run: every notice, in startup's order, before the
    // prompt is found missing.
    let out = f.run(&["-p", "--trust", "--no-session"], "");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(f.text(&out.stdout), "");
    assert_eq!(
        f.text(&out.stderr),
        "axio: ignored duplicate skill pdf at <ROOT>/axio-home/skills/pdf/SKILL.md\n\
         axio: ignored the permission rule \"Bash(echo\"\n\
         axio: skipped hook: <ROOT>/axio-home/settings.json: Nonsense has no axio event\n\
         axio: skipped MCP server: <ROOT>/axio-home/mcp.json: nowhere: it has no url\n\
         axio: MCP server failed to start: absent: could not start `axio-setup-no-such-program`: <NOT FOUND>\n\
         axio: skipped role file <ROOT>/axio-home/agents/odd.md: maxTurns must be a number, not lots\n\
         axio: no prompt\n"
    );

    // Not trusted, and nobody to ask: the project's configuration is left
    // out, so its skill is no duplicate.
    let out = f.run(&["-p", "--no-session"], "");
    assert_eq!(out.status.code(), Some(1));
    let err = f.text(&out.stderr);
    assert!(
        err.starts_with(
            "axio: ignoring this project's configuration (not trusted; run with --trust to allow it)\n\
             axio: ignored the permission rule \"Bash(echo\"\n"
        ),
        "{err}"
    );
    assert!(!err.contains("duplicate"), "{err}");
    assert!(
        !f.home().join("trust.json").exists(),
        "a run that cannot ask records nothing"
    );
}

#[test]
fn mcp_commands_round_trip_without_revealing_environment() {
    let f = Fixture::new("mcp-config");
    f.write(
        "axio-home/mcp.json",
        r#"{"extra":42,"mcpServers":{
        "legacy":{"command":"old","enabled":false,"env":{"KEY":"literal-value"}}
    }}"#,
    );
    let run = |args: &[&str]| {
        let out = f.run(args, "");
        assert!(out.status.success(), "{}", f.text(&out.stderr));
        let text = f.text(&out.stdout);
        assert!(!text.contains("literal-value") && !text.contains("${KEY}"));
        text
    };
    let read =
        |file| serde_json::from_slice::<Value>(&fs::read(f.root.join(file)).unwrap()).unwrap();
    run(&[
        "mcp",
        "add",
        "local",
        "--env",
        "KEY",
        "--",
        "stub",
        "--flag",
        "two words",
    ]);
    let user = read("axio-home/mcp.json");
    assert_eq!(user["extra"], 42);
    assert_eq!(
        user["mcpServers"]["local"],
        json!({
            "command":"stub","args":["--flag","two words"],"env":{"KEY":"${KEY}"}
        })
    );
    assert!(!f.work().join(".mcp.json").exists());

    run(&["mcp", "add", "--project", "local", "--", "project-stub"]);
    assert_eq!(
        read("work/.mcp.json")["mcpServers"]["local"]["command"],
        "project-stub"
    );
    assert_eq!(read("axio-home/mcp.json"), user);
    run(&["mcp", "disable", "local"]);
    assert!(run(&["mcp", "list"]).contains("local  disabled"));
    assert!(run(&["mcp", "list", "--project"]).contains("local  project-stub"));
    run(&["mcp", "enable", "local"]);
    assert_eq!(
        read("axio-home/mcp.json")["mcpServers"]["local"],
        user["mcpServers"]["local"]
    );
    run(&["mcp", "enable", "legacy"]);
    assert!(run(&["mcp", "list"]).contains("legacy  old"));
    run(&["mcp", "remove", "--project", "local"]);
    assert!(read("work/.mcp.json")["mcpServers"]["local"].is_null());
    assert_eq!(
        read("axio-home/mcp.json")["mcpServers"]["local"],
        user["mcpServers"]["local"]
    );
}

#[test]
fn concurrent_mcp_adds_preserve_both_entries() {
    let f = Fixture::new("mcp-concurrent");
    std::thread::scope(|scope| {
        for name in ["one", "two"] {
            let f = &f;
            scope.spawn(move || {
                let out = f.run(&["mcp", "add", name, "--", "stub"], "");
                assert!(out.status.success(), "{}", f.text(&out.stderr));
            });
        }
    });
    let out = f.run(&["mcp", "list"], "");
    assert!(out.status.success(), "{}", f.text(&out.stderr));
    assert_eq!(f.text(&out.stdout), "one  stub\ntwo  stub\n");
}

#[test]
fn mcp_and_agents_listings_stop_where_they_did() {
    let f = Fixture::new("listings");
    f.noisy();

    // `axio mcp` lists before any server starts or is reported skipped on
    // stderr; the skipped one is part of its listing.
    let out = f.run(&["mcp", "list"], "");
    assert!(out.status.success(), "{}", f.text(&out.stderr));
    assert_eq!(
        f.text(&out.stdout),
        "absent  axio-setup-no-such-program\n\
         skipped: <ROOT>/axio-home/mcp.json: nowhere: it has no url\n"
    );
    assert_eq!(
        f.text(&out.stderr),
        "axio: ignoring this project's configuration (not trusted; run with --trust to allow it)\n\
         axio: ignored the permission rule \"Bash(echo\"\n\
         axio: skipped hook: <ROOT>/axio-home/settings.json: Nonsense has no axio event\n"
    );

    // `axio agents` lists after servers start and role files load.
    let out = f.run(&["agents"], "");
    assert!(out.status.success(), "{}", f.text(&out.stderr));
    assert_eq!(
        f.text(&out.stderr),
        "axio: ignoring this project's configuration (not trusted; run with --trust to allow it)\n\
         axio: ignored the permission rule \"Bash(echo\"\n\
         axio: skipped hook: <ROOT>/axio-home/settings.json: Nonsense has no axio event\n\
         axio: skipped MCP server: <ROOT>/axio-home/mcp.json: nowhere: it has no url\n\
         axio: MCP server failed to start: absent: could not start `axio-setup-no-such-program`: <NOT FOUND>\n\
         axio: skipped role file <ROOT>/axio-home/agents/odd.md: maxTurns must be a number, not lots\n"
    );
    let listing = f.text(&out.stdout);
    assert!(
        listing
            .starts_with("explore  model inherit · effort inherit · tools Read, Grep, Glob\n    "),
        "{listing}"
    );
    assert_eq!(listing.matches("\n    built in\n").count(), 4, "{listing}");
}

#[test]
#[cfg(not(feature = "tui"))]
fn cli_only_help_explains_how_to_send_a_prompt() {
    let f = Fixture::new("help");
    let out = f.run(&["--help"], "");
    assert!(out.status.success(), "{out:?}");
    let help = String::from_utf8(out.stdout).unwrap();
    assert!(
        help.contains("without the terminal UI") && help.contains("or pipe a prompt"),
        "{help}"
    );
    for interactive in ["Interactive:", "Shift+Tab", "Commands: /new"] {
        assert!(!help.contains(interactive), "{help}");
    }
    assert!(
        help.contains("--resume") && help.contains("--output-format"),
        "{help}"
    );
    let out = f.run(&["--version"], "");
    assert!(out.status.success(), "{out:?}");
    assert!(out.stdout.starts_with(b"axio "), "{out:?}");
}

/// Two saved sessions in the fixture's project, the newer one first.
fn saved_sessions(f: &Fixture) {
    // axio names the folder after its working directory as the system
    // reports it: macOS adds /private, and Windows may keep or expand short
    // names. Every spelling gets the same sessions.
    let real = f.work().canonicalize().unwrap();
    let real = PathBuf::from(real.display().to_string().trim_start_matches(r"\\?\"));
    let now = SystemTime::now();
    for work in [f.work(), real] {
        let slug: String = work
            .display()
            .to_string()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let dir = f.home().join("sessions").join(format!("-{slug}-"));
        fs::create_dir_all(&dir).unwrap();
        for (name, prompt, replies, age) in [
            ("older", "fix the parser", 1, 3),
            ("newer", "write the docs", 2, 1),
        ] {
            let mut lines = vec![json!({"type": "session", "version": 1, "cwd": work})];
            lines.push(json!({"type": "message", "message":
                {"role": "user", "content": [{"type": "text", "text": prompt}]}}));
            for i in 0..replies {
                lines.push(json!({"type": "message", "message":
                    {"role": "assistant", "content": [{"type": "text", "text": format!("ok {i}")}]}}));
            }
            let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
            let path = dir.join(format!("{name}.jsonl"));
            fs::write(&path, text).unwrap();
            let file = fs::File::options().append(true).open(&path).unwrap();
            file.set_modified(now - Duration::from_secs(age)).unwrap();
        }
    }
}

#[test]
fn the_session_picker_keeps_its_prompt_and_errors() {
    let f = Fixture::new("pick");
    f.signed_in();
    let empty = f.run(&["-p", "-r", "--no-session"], "1\n");
    assert_eq!(
        f.text(&empty.stderr),
        "axio: no saved sessions in this directory\n"
    );
    assert_eq!(empty.status.code(), Some(1));

    saved_sessions(&f);
    let listing = "\u{20}1  just now  write the docs  \x1b[2m(3 messages)\x1b[0m\n\
                   \u{20}2  just now  fix the parser  \x1b[2m(2 messages)\x1b[0m\n\
                   Continue which? [1] ";
    for (answer, then) in [
        // Picked: startup goes on and finds no prompt in the rest of stdin.
        ("2\n", "axio: no prompt\n"),
        // End of input picks the newest.
        ("", "axio: no prompt\n"),
        ("\n", "axio: no prompt\n"),
        ("9\n", "axio: there is no session 9\n"),
        ("0\n", "axio: there is no session 0\n"),
        ("x\n", "axio: not a number: x\n"),
    ] {
        let out = f.run(&["-p", "-r", "--no-session"], answer);
        assert_eq!(out.status.code(), Some(1), "{answer:?}");
        assert_eq!(f.text(&out.stdout), "", "{answer:?}");
        assert_eq!(
            f.text(&out.stderr),
            format!("{listing}{then}"),
            "{answer:?}"
        );
    }
}

/// `axio acp` with its stdin, its stdout as frames and its stderr in a file.
struct Acp {
    child: std::process::Child,
    out: BufReader<std::process::ChildStdout>,
    stderr: PathBuf,
}

impl Acp {
    fn start(f: &Fixture) -> Acp {
        let stderr = f.root.join("acp-stderr");
        let mut child = f
            .command()
            .arg("acp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(fs::File::create(&stderr).unwrap())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        Acp { child, out, stderr }
    }

    fn line(&mut self, line: &str) {
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{line}").unwrap();
        input.flush().unwrap();
    }

    fn ask(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.line(
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string(),
        );
        loop {
            let mut line = String::new();
            assert!(self.out.read_line(&mut line).unwrap() > 0, "axio acp ended");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == id && v.get("method").is_none() {
                return v;
            }
        }
    }

    fn finish(mut self) -> String {
        drop(self.child.stdin.take());
        let status = self.child.wait().unwrap();
        assert!(status.success(), "{status}");
        fs::read_to_string(&self.stderr).unwrap()
    }
}

#[test]
fn acp_reports_bad_lines_and_startup_notices_on_stderr() {
    let f = Fixture::new("acp");
    f.noisy();
    let mut acp = Acp::start(&f);
    acp.line("");
    acp.line("not json");
    let init = acp.ask(1, "initialize", json!({"protocolVersion": 1}));
    assert_eq!(init["result"]["protocolVersion"], 1);

    // The preview reports what loads but starts no server.
    let options = acp.ask(2, "_axio/options", json!({"cwd": f.work()}));
    assert!(options["result"]["configOptions"].is_array(), "{options}");
    let new = acp.ask(3, "session/new", json!({"cwd": f.work(), "mcpServers": []}));
    assert!(new["result"]["sessionId"].is_string(), "{new}");
    let err = f.text(acp.finish().as_bytes());

    let prepared = "axio: ignoring this project's configuration (not trusted; run with --trust to allow it)\n\
                    axio: ignored the permission rule \"Bash(echo\"\n\
                    axio: skipped hook: <ROOT>/axio-home/settings.json: Nonsense has no axio event\n\
                    axio: skipped MCP server: <ROOT>/axio-home/mcp.json: nowhere: it has no url\n";
    let roles = "axio: skipped role file <ROOT>/axio-home/agents/odd.md: maxTurns must be a number, not lots\n";
    assert_eq!(
        err,
        format!(
            "axio acp: ignored a line that is not JSON: expected ident at line 1 column 2\n\
             {prepared}{roles}\
             {prepared}\
             axio: MCP server failed to start: absent: could not start `axio-setup-no-such-program`: <NOT FOUND>\n\
             {roles}"
        )
    );
}
