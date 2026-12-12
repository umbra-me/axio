//! Record with GOLDEN_UPDATE=1 and AXIO_GOLDEN_BIN=/absolute/path/to/axio.
//! Without GOLDEN_UPDATE, compare against the checked-in pre-split snapshots.

use serde_json::{Value, json};
use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LIMIT: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(5);

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        // Parallel tests can read the same clock tick, so a counter keeps
        // their directories apart.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let path = std::env::temp_dir().join(format!(
            "axio-golden-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            now.as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        let mut temp = Self(path);
        // getcwd resolves symlinks such as /var on macOS.
        if cfg!(unix) {
            temp.0 = temp.0.canonicalize().unwrap();
        }
        // Axio reads instructions from cwd's ancestors even with --no-project-config.
        for parent in temp.0.ancestors().skip(1) {
            for name in ["AGENTS.md", "CLAUDE.md"] {
                assert!(
                    !parent.join(name).is_file(),
                    "use a temp directory outside project instructions: {}",
                    parent.join(name).display()
                );
            }
        }
        temp
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove golden test directory");
    }
}

fn request(stream: &mut TcpStream) -> String {
    // BSD can inherit nonblocking mode from the listening socket.
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(LIMIT)).unwrap();
    stream.set_write_timeout(Some(LIMIT)).unwrap();
    let mut input = BufReader::new(stream);
    let mut line = String::new();
    input.read_line(&mut line).unwrap();
    assert_eq!(line, "POST /v1/chat/completions HTTP/1.1\r\n");
    let mut length = None;
    loop {
        line.clear();
        assert!(
            input.read_line(&mut line).unwrap() > 0,
            "short HTTP request"
        );
        if line == "\r\n" {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = Some(value.trim().parse::<usize>().unwrap());
        }
    }
    let mut body = vec![0; length.expect("Content-Length on model request")];
    input.read_exact(&mut body).unwrap();
    String::from_utf8(body).unwrap()
}

fn serve(listener: TcpListener, replies: &[String], exited: Receiver<()>) -> String {
    let mut requests = String::new();
    let mut count = 0;
    loop {
        let mut stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if !matches!(exited.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                    break;
                }
                std::thread::sleep(POLL);
                continue;
            }
            Err(e) => panic!("accept model request: {e}"),
        };
        writeln!(requests, "=== request {} ===", count + 1).unwrap();
        requests.push_str(&request(&mut stream));
        requests.push('\n');
        let body = replies.get(count).expect("unexpected extra model request");
        count += 1;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    }
    assert_eq!(count, replies.len(), "model request count");
    requests
}

fn json_string_contents(value: &str) -> String {
    let quoted = serde_json::to_string(value).unwrap();
    quoted[1..quoted.len() - 1].to_owned()
}

fn normalize_json(text: &str, home: &Path, work: &Path) -> String {
    let mut text = text.to_owned();
    // Only the two absolute fixture paths (including Windows drive/path separators)
    // and the system prompt's UTC calendar date vary across runs. The tools use
    // relative filenames.
    for (path, marker) in [(home, "<AXIO_HOME>"), (work, "<WORK>")] {
        let native = path.to_str().unwrap();
        let escaped = json_string_contents(native);
        if cfg!(windows) {
            // Paths appear in system text, cwd, and tool results. Both native and
            // slash-separated output are possible on Windows (Git Bash/ripgrep).
            for prefix in [format!("{escaped}\\\\"), format!("{escaped}/")] {
                text = text.replace(&prefix, &format!("{marker}/"));
            }
            let forward = native.replace('\\', "/");
            text = text.replace(&forward, marker);
        }
        text = text.replace(&escaped, marker);
    }
    if cfg!(windows) {
        text = strip_git_bash_tmp_warning(&text);
    }
    let date_field = "\\nDate: ";
    let mut start = 0;
    while let Some(offset) = text[start..].find(date_field) {
        let date = start + offset + date_field.len();
        start = date;
        let Some(value) = text.as_bytes().get(date..date + 10) else {
            break;
        };
        if value.iter().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                *b == b'-'
            } else {
                b.is_ascii_digit()
            }
        }) && text[date + 10..].starts_with("\\nWorking directory: ")
        {
            text.replace_range(date..date + 10, "<DATE>");
        }
    }
    text
}

/// Some Windows runners' Git Bash warns that it has no /tmp before running a
/// command; that line comes from the runner image, not from axio.
///
/// The warning is the first line of a command's output, so only the start of
/// a JSON string loses it. With no other output, axio's output is the warning
/// alone, and a marker axio adds after a newline ("\n[stopped by the user]")
/// keeps that newline.
fn strip_git_bash_tmp_warning(text: &str) -> String {
    let warning = "\"bash.exe: warning: could not find /tmp, please create!";
    let mut text = text.to_owned();
    for marker in [
        "[stopped by the user]",
        "[exit code ",
        "[killed after ",
        "[terminated by signal]",
    ] {
        text = text.replace(&format!("{warning}\\n{marker}"), &format!("\"\\n{marker}"));
    }
    text.replace(&format!("{warning}\\n"), "\"")
        .replace(&format!("{warning}\""), "\"\"")
}

#[test]
fn git_bash_tmp_warning_leaves_axio_output_as_it_was() {
    let w = "bash.exe: warning: could not find /tmp, please create!";
    // JSON-escaped tool output, as the snapshots hold it.
    for (with_warning, without) in [
        (format!(r#""{w}\nriver\n""#), r#""river\n""#.to_string()),
        // A stopped or failed command that printed nothing: axio's own marker
        // follows a newline, and that newline is axio's, not the warning's.
        (
            format!(r#""{w}\n[stopped by the user]""#),
            r#""\n[stopped by the user]""#.to_string(),
        ),
        (
            format!(r#""{w}\n[exit code 1]""#),
            r#""\n[exit code 1]""#.to_string(),
        ),
        (
            format!(r#""{w}\n[killed after 5s]""#),
            r#""\n[killed after 5s]""#.to_string(),
        ),
        (
            format!(r#""{w}\n[terminated by signal]""#),
            r#""\n[terminated by signal]""#.to_string(),
        ),
        // A command that succeeded silently.
        (format!(r#""text":"{w}""#), r#""text":"""#.to_string()),
        // Only the start of a string: bash prints it before anything else.
        (
            format!(r#""text":"see {w}""#),
            format!(r#""text":"see {w}""#),
        ),
        (
            format!(r#""text":"see {w}\nx""#),
            format!(r#""text":"see {w}\nx""#),
        ),
    ] {
        assert_eq!(strip_git_bash_tmp_warning(&with_warning), without);
    }
}

fn snapshot(name: &str, actual: &str, update: bool) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name);
    if update {
        fs::write(path, actual).unwrap();
        return;
    }
    let expected = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read golden snapshot {}: {e}", path.display()))
        .replace("\r\n", "\n");
    if expected == actual {
        return;
    }
    let line = expected
        .split_inclusive('\n')
        .zip(actual.split_inclusive('\n'))
        .take_while(|(before, after)| before == after)
        .count();
    let excerpt = |s: &str| {
        s.split_inclusive('\n')
            .skip(line.saturating_sub(2))
            .take(6)
            .collect::<String>()
    };
    panic!(
        "{name} differs at line {}\n--- expected\n{}\n+++ actual\n{}",
        line + 1,
        excerpt(&expected),
        excerpt(actual)
    );
}

#[cfg(windows)]
fn windows_git_root() -> PathBuf {
    // The Windows tool runs real Git for Windows Bash. Its grep.exe also makes
    // the Grep fallback work when ripgrep is absent from the runner.
    let output = Command::new("git").arg("--exec-path").output().unwrap();
    assert!(output.status.success(), "git --exec-path failed");
    PathBuf::from(String::from_utf8(output.stdout).unwrap().trim())
        .ancestors()
        .find(|p| p.join("usr/bin/grep.exe").is_file() && p.join("bin/bash.exe").is_file())
        .expect("Git for Windows Bash and grep")
        .to_owned()
}

fn fixture_command(root: &Path, home: &Path, work: &Path, port: u16) -> Command {
    let bin =
        std::env::var_os("AXIO_GOLDEN_BIN").unwrap_or_else(|| env!("CARGO_BIN_EXE_axio").into());
    let mut axio = Command::new(bin);
    axio.current_dir(work)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("TMPDIR", root.join("tmp"))
        .env("TEMP", root.join("tmp"))
        .env("TMP", root.join("tmp"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("AXIO_HOME", home)
        .env("GOLDEN_BASE_URL", format!("http://127.0.0.1:{port}/v1"))
        .env("GOLDEN_API_KEY", "local-test-key")
        .env("LC_ALL", "C");
    #[cfg(windows)]
    {
        let git = windows_git_root();
        let tools = git.join("usr/bin");
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(tools.clone()).chain(std::env::split_paths(&path)),
        )
        .unwrap();
        axio.env("PATH", path)
            .env("AXIO_BASH", git.join("bin/bash.exe"));
        for name in ["SystemRoot", "WINDIR"] {
            if let Some(value) = std::env::var_os(name) {
                axio.env(name, value);
            }
        }
    }

    axio
}

/// Waits for axio to exit, killing it at `deadline`; `root/stderr` says why.
fn wait_for_exit(
    child: &mut std::process::Child,
    root: &Path,
    deadline: Instant,
) -> std::process::ExitStatus {
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!(
                "axio timed out: {}",
                fs::read_to_string(root.join("stderr")).unwrap()
            );
        }
        std::thread::sleep(POLL);
    }
}

#[path = "golden/adapters.rs"]
mod adapters;

#[test]
fn golden_cli_session() {
    let fixture: Value = serde_json::from_str(include_str!("golden/session.json")).unwrap();
    let temp = Temp::new();
    let root = &temp.0;
    let home = root.join("axio-home");
    let work = root.join("work");
    for path in [
        "axio-home/profiles",
        "work",
        "home",
        "tmp",
        "config",
        "cache",
        "data",
        "state",
    ] {
        fs::create_dir_all(root.join(path)).unwrap();
    }
    fs::write(
        home.join("AGENTS.md"),
        fixture["instructions"].as_str().unwrap(),
    )
    .unwrap();
    fs::write(
        home.join("profiles/golden.json"),
        fixture["profile"].to_string(),
    )
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let deadline = Instant::now() + LIMIT;
    let replies: Vec<String> = fixture["replies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|reply| {
            let mut body = String::new();
            for event in reply.as_array().unwrap() {
                writeln!(body, "data: {event}\n").unwrap();
            }
            body.push_str("data: [DONE]\n\n");
            body
        })
        .collect();
    let (running, exited) = mpsc::channel();
    let server = std::thread::spawn(move || serve(listener, &replies, exited));

    let mut axio = fixture_command(root, &home, &work, port);
    axio.args([
        "--no-project-config",
        "--profile",
        "golden",
        "-m",
        "golden/fixture",
        "--permission-mode",
        "bypassPermissions",
        "-p",
        "--output-format",
        "stream-json",
        fixture["prompt"].as_str().unwrap(),
    ])
    .stdin(Stdio::null())
    .stdout(fs::File::create(root.join("stdout")).unwrap())
    .stderr(fs::File::create(root.join("stderr")).unwrap());
    let mut child = axio.spawn().expect("launch axio");
    let status = wait_for_exit(&mut child, root, deadline);
    drop(running);
    let stderr = fs::read_to_string(root.join("stderr")).unwrap();
    let stdout = fs::read_to_string(root.join("stdout")).unwrap();
    assert!(
        status.success() && stderr.is_empty(),
        "axio {status}\n{stderr}\n{stdout}"
    );

    let requests = normalize_json(&server.join().expect("model server"), &home, &work);
    let start: Value = serde_json::from_str(stdout.lines().next().unwrap()).unwrap();
    let path = Path::new(start["session"].as_str().expect("saved session"));
    let session = fs::read_to_string(path).unwrap();
    let (header, _) = session.split_once('\n').expect("session header");
    let header: Value = serde_json::from_str(header).unwrap();
    let created = header["created_ms"].as_u64().expect("session timestamp");
    let session = normalize_json(&session, &home, &work).replacen(
        &format!("\"created_ms\":{created}"),
        "\"created_ms\":0",
        1,
    );
    // Edit and Write record the identity assigned by the local filesystem.
    // Check the pair before replacing just its numbers in the byte snapshot.
    let session: String = session
        .split_inclusive('\n')
        .map(|line| {
            if !line.starts_with(r#"{"type":"change","#) {
                return line.to_owned();
            }
            let change: Value = serde_json::from_str(line).unwrap();
            let [device, inode]: [u64; 2] = serde_json::from_value(change["file"].clone()).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let name = change["path"]
                    .as_str()
                    .unwrap()
                    .strip_prefix("<WORK>/")
                    .unwrap();
                let file = fs::metadata(work.join(name)).unwrap();
                assert_eq!((device, inode), (file.dev(), file.ino()));
            }
            line.replacen(
                &format!(r#""file":[{device},{inode}]"#),
                r#""file":[0,0]"#,
                1,
            )
        })
        .collect();
    let stdout = normalize_json(
        &stdout.replace(&json_string_contents(path.to_str().unwrap()), "<SESSION>"),
        &home,
        &work,
    );
    let mut files = std::collections::BTreeMap::new();
    for entry in fs::read_dir(work).unwrap() {
        let entry = entry.unwrap();
        files.insert(
            entry.file_name().into_string().unwrap(),
            fs::read_to_string(entry.path())
                .unwrap_or_else(|e| panic!("read workspace file {}: {e}", entry.path().display())),
        );
    }
    let files = serde_json::to_string_pretty(&files).unwrap() + "\n";
    let update = std::env::var("GOLDEN_UPDATE").as_deref() == Ok("1");
    snapshot("requests.txt", &requests, update);
    snapshot("session.jsonl", &session, update);
    snapshot("stream.jsonl", &stdout, update);
    snapshot("files.json", &files, update);
}

/// The fixed overhead of every turn: the system prompt and the tool list
/// the first request carries, for the built-in minimal and standard
/// profiles and for `axio work` with Read, Edit and Grep, in an empty
/// project. Sized at four bytes a token, as /context
/// and compaction estimate. `bench/ratchet.json` holds each at what it is:
/// lower it there when it shrinks; raising it needs a reason
/// (bench/README.md, "Ratchets").
#[test]
fn fixed_overhead_per_turn() {
    let ratchet: Value = serde_json::from_str(include_str!("../../../bench/ratchet.json")).unwrap();
    let mut wrong = Vec::new();
    for name in ["minimal", "standard", "worker"] {
        let measured = if name == "worker" {
            first_request(&[
                "work",
                "-m",
                "golden/fixture",
                "--tools",
                "Read,Edit,Grep",
                "hi",
            ])
            .0
        } else {
            first_request_overhead(name)
        };
        let key = format!("overhead.{name}.tokens");
        let held = ratchet["measures"][&key]["held"]
            .as_u64()
            .unwrap_or_else(|| panic!("bench/ratchet.json has no {key}"));
        if measured > held {
            wrong.push(format!(
                "{key}: {measured} tokens, over the {held} held; raise it in bench/ratchet.json only with a \"raised\" reason"
            ));
        } else if measured < held {
            wrong.push(format!(
                "{key}: {measured} tokens, under the {held} held; lower it in bench/ratchet.json to {measured}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn first_request_overhead(profile: &str) -> u64 {
    first_request(&[
        "--no-session",
        "--no-project-config",
        "--profile",
        profile,
        "-m",
        "golden/fixture",
        "-p",
        "--output-format",
        "stream-json",
        "hi",
    ])
    .0
}

/// Runs axio with `args` against a stand-in that answers "ok" once, and
/// returns the first request's fixed overhead in tokens and axio's stdout.
fn first_request(args: &[&str]) -> (u64, String) {
    let reply = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2}}\n\n",
        "data: [DONE]\n\n"
    );
    let run = run_axio(args, &[reply.to_owned()], |_| {});
    assert!(run.status.success(), "axio {}\n{}", run.status, run.stderr);
    let body = run
        .requests
        .strip_prefix("=== request 1 ===\n")
        .expect("one model request");
    let request: Value = serde_json::from_str(body.trim_end()).unwrap();
    let system: usize = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "system")
        .map(|m| m["content"].as_str().unwrap().len())
        .sum();
    let tools = request.get("tools").map_or(0, |t| t.to_string().len());
    (((system + tools) / 4) as u64, run.stdout)
}

struct Run {
    status: std::process::ExitStatus,
    requests: String,
    stdout: String,
    stderr: String,
    /// The working directory's files after the run, by path.
    files: std::collections::BTreeMap<String, String>,
}

/// Runs axio with `args` in an empty project that `prepare` fills, against
/// a stand-in that sends `replies` in turn.
fn run_axio(args: &[&str], replies: &[String], prepare: impl FnOnce(&Path)) -> Run {
    let temp = Temp::new();
    let root = &temp.0;
    let home = root.join("axio-home");
    let work = root.join("work");
    for path in [
        "axio-home",
        "work",
        "home",
        "tmp",
        "config",
        "cache",
        "data",
        "state",
    ] {
        fs::create_dir_all(root.join(path)).unwrap();
    }
    prepare(&work);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let replies = replies.to_vec();
    let (running, exited) = mpsc::channel();
    let server = std::thread::spawn(move || serve(listener, &replies, exited));
    let mut axio = fixture_command(root, &home, &work, port);
    axio.args(args)
        .stdin(Stdio::null())
        .stdout(fs::File::create(root.join("stdout")).unwrap())
        .stderr(fs::File::create(root.join("stderr")).unwrap());
    let mut child = axio.spawn().expect("launch axio");
    let deadline = Instant::now() + LIMIT;
    let status = wait_for_exit(&mut child, root, deadline);
    drop(running);
    let requests = normalize_json(&server.join().expect("model server"), &home, &work);
    let mut files = std::collections::BTreeMap::new();
    let mut dirs = vec![work.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                let name = path.strip_prefix(&work).unwrap().display().to_string();
                files.insert(
                    name.replace('\\', "/"),
                    fs::read_to_string(&path).unwrap_or_default(),
                );
            }
        }
    }
    Run {
        status,
        requests,
        stdout: fs::read_to_string(root.join("stdout")).unwrap(),
        stderr: fs::read_to_string(root.join("stderr")).unwrap(),
        files,
    }
}

/// One stand-in reply that calls `tool` with `input`.
fn tool_call(n: usize, tool: &str, input: Value) -> String {
    let event = json!({"choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0,
        "id": format!("call-{n}"), "function": {"name": tool, "arguments": input.to_string()}}]},
        "finish_reason": "tool_calls"}], "usage": {"prompt_tokens": 10, "completion_tokens": 2}});
    format!("data: {event}\n\ndata: [DONE]\n\n")
}

#[test]
fn ask_user_returns_immediately_without_an_interactive_front_end() {
    let replies = [
        tool_call(
            1,
            "AskUser",
            json!({
                "question": "Which format?",
                "options": [{"label":"JSON"}, {"label":"Text"}]
            }),
        ),
        answer("done"),
    ];
    for (args, offered) in [
        (
            &[
                "-m",
                "golden/fixture",
                "--no-session",
                "--profile",
                "standard",
                "-p",
                "pick",
            ][..],
            true,
        ),
        (
            &[
                "-m",
                "golden/fixture",
                "--no-session",
                "--profile",
                "minimal",
                "-p",
                "pick",
            ][..],
            false,
        ),
        (
            &["work", "-m", "golden/fixture", "--json", "pick"][..],
            false,
        ),
    ] {
        let run = run_axio(args, &replies, |_| {});
        assert!(run.status.success(), "{}", run.stderr);
        let (_, body) = run.requests.split_once("=== request 1 ===\n").unwrap();
        let (first, next) = body.split_once("=== request 2 ===\n").unwrap();
        let first: Value = serde_json::from_str(first).unwrap();
        let next: Value = serde_json::from_str(next).unwrap();
        let tools = first["tools"].as_array().unwrap();
        assert_eq!(
            tools.iter().any(|t| t["function"]["name"] == "AskUser"),
            offered
        );
        assert_eq!(
            next["messages"].as_array().unwrap().last().unwrap()["content"],
            "AskUser: no user available"
        );
    }
}

fn answer(text: &str) -> String {
    let event = json!({"choices": [{"index": 0, "delta": {"content": text}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 2}});
    format!("data: {event}\n\ndata: [DONE]\n\n")
}

/// `axio work --read/--write`: the brief carries the scope and the lines
/// asked for; the file tools are refused paths outside it, and the result
/// lists the refusals, reads past the inlined lines, and the diff.
#[test]
fn work_keeps_the_file_tools_to_the_scope() {
    let run = run_axio(
        &[
            "work",
            "-m",
            "golden/fixture",
            "--read",
            "src/a.rs:1-2",
            "--write",
            "src/b.rs",
            "--json",
            "copy it",
        ],
        &[
            tool_call(1, "Read", json!({"file_path": "other/secret.txt"})),
            tool_call(
                2,
                "Write",
                json!({"file_path": "other/secret.txt", "content": "x"}),
            ),
            tool_call(3, "Read", json!({"file_path": "src/a.rs"})),
            tool_call(
                4,
                "Write",
                json!({"file_path": "src/b.rs", "content": "b\n"}),
            ),
            answer("copied"),
        ],
        |work| {
            fs::create_dir_all(work.join("src")).unwrap();
            fs::create_dir_all(work.join("other")).unwrap();
            fs::write(work.join("src/a.rs"), "one\ntwo\nthree\n").unwrap();
            fs::write(work.join("other/secret.txt"), "secret\n").unwrap();
        },
    );
    assert!(run.status.success(), "axio {}\n{}", run.status, run.stderr);
    let result: Value = serde_json::from_str(run.stdout.trim())
        .unwrap_or_else(|e| panic!("one JSON object on stdout ({e}): {}", run.stdout));
    assert_eq!(result["answer"], "copied");
    assert_eq!(result["tools"], json!(["Read", "Write", "Edit"]));
    assert_eq!(
        result["scope"],
        json!({"read": ["src/a.rs:1-2"], "write": ["src/b.rs"]})
    );
    let refused = result["refused"].as_array().unwrap();
    assert_eq!(refused.len(), 2, "{result}");
    assert_eq!(refused[0]["tool"], "Read");
    assert_eq!(refused[1]["tool"], "Write");
    assert_eq!(refused[1]["path"], "other/secret.txt");
    assert_eq!(
        result["read_outside_sections"],
        json!([{"path": "src/a.rs", "offset": 1, "limit": null, "sections": ["1-2"]}])
    );
    assert_eq!(
        result["diff"],
        "--- /dev/null\n+++ b/src/b.rs\n@@ -0,0 +1,1 @@\n+b\n"
    );
    assert_eq!(run.files["other/secret.txt"], "secret\n");
    assert_eq!(run.files["src/b.rs"], "b\n");
    assert!(
        run.requests
            .contains(r#"<file path=\"src/a.rs\" lines=\"1-2\">\none\ntwo\n</file>"#),
        "{}",
        run.requests
    );
    assert!(
        !run.requests.contains("secret\\n"),
        "the secret reached the model:\n{}",
        run.requests
    );
    assert!(
        run.requests
            .contains("Refused by axio work's scope: other/secret.txt")
    );
}

/// Lines put in the brief are data: an `@path` in them attaches nothing,
/// and neither does one in the task, since it would skip the scope.
#[test]
fn work_does_not_attach_mentions_with_a_scope() {
    let run = run_axio(
        &[
            "work",
            "-m",
            "golden/fixture",
            "--read",
            "src/a.rs:1-1",
            "--json",
            "see @other/key.txt",
        ],
        &[answer("ok")],
        |work| {
            fs::create_dir_all(work.join("src")).unwrap();
            fs::create_dir_all(work.join("other")).unwrap();
            fs::write(work.join("src/a.rs"), "@other/secret.txt\n").unwrap();
            fs::write(work.join("other/secret.txt"), "hidden-one\n").unwrap();
            fs::write(work.join("other/key.txt"), "hidden-two\n").unwrap();
        },
    );
    assert!(run.status.success(), "axio {}\n{}", run.status, run.stderr);
    assert!(
        !run.requests.contains("hidden-"),
        "an out-of-scope file reached the model:\n{}",
        run.requests
    );
}

/// A tool that the scope cannot judge is refused before any model call.
#[test]
fn work_refuses_bash_with_a_scope() {
    let run = run_axio(
        &[
            "work",
            "-m",
            "golden/fixture",
            "--write",
            "src",
            "--tools",
            "Read,Bash",
            "--json",
            "t",
        ],
        &[],
        |work| fs::create_dir_all(work.join("src")).unwrap(),
    );
    assert_eq!(run.status.code(), Some(4), "{}", run.stderr);
    let result: Value = serde_json::from_str(run.stdout.trim()).unwrap();
    assert_eq!(result["stopped"], "refused");
    assert!(
        result["error"]
            .as_str()
            .unwrap()
            .starts_with("Bash cannot be kept"),
        "{result}"
    );
    assert!(run.requests.is_empty());
}

/// `axio work --json`: one JSON object with the answer, how the run ended,
/// its turns, tokens and the model that ran.
#[test]
fn work_reports_one_json_result() {
    let (_, stdout) = first_request(&[
        "work",
        "-m",
        "golden/fixture",
        "--tools",
        "Read",
        "--json",
        "say ok",
    ]);
    let result: Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("one JSON object on stdout ({e}): {stdout}"));
    assert_eq!(result["answer"], "ok");
    assert_eq!(result["stopped"], "done");
    assert_eq!(result["turns"], 1);
    assert_eq!(result["model"], "golden/fixture");
    assert_eq!(result["tokens"]["input"], 10);
    assert_eq!(result["tokens"]["output"], 2);
    assert_eq!(result["tools"], json!(["Read"]));
    assert!(result["seconds"].is_number(), "{result}");
}
