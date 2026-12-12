pub use crate::output::shorten;
use crate::output::{MAX_BYTES, MAX_LINES};
pub use crate::path::resolve;
pub use crate::process::kill;
pub use crate::text::strip_ansi;
use crate::tool_status::tool_status_text;
pub use crate::tool_types::{Modules, STOPPED, ToolSpec, WEB_SEARCH};
use serde_json::Value;
use std::io::{BufRead, BufReader, Cursor, Read};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 600_000;

/// The core tools plus the modules' tools.
pub fn specs_for(m: Modules) -> Vec<ToolSpec> {
    let mut v = specs();
    if m.search {
        v.extend(crate::search::specs());
    }
    if m.plan {
        v.push(crate::plan::spec());
    }
    if m.web {
        v.push(crate::web::spec());
    }
    if m.background {
        if let Some(bash) = v.iter_mut().find(|t| t.name == "Bash") {
            crate::background::extend_bash(bash);
        }
        v.push(crate::background::stop_spec());
    }
    v
}

/// Runs a core or module tool. `poll` is called while a command runs, with
/// the newest line it has printed (if any), and says whether to stop.
pub fn run_with(
    m: Modules,
    name: &str,
    input: &Value,
    cwd: &Path,
    poll: &mut dyn FnMut(Option<&str>) -> bool,
) -> Result<String, String> {
    match name {
        "Grep" if m.search => crate::search::grep_polled(cwd, input, true, &mut || poll(None)),
        "Glob" if m.search => crate::search::glob_polled(cwd, input, true, &mut || poll(None)),
        "TodoWrite" if m.plan => crate::plan::write(input),
        "Bash" if m.background && input["run_in_background"] == true => {
            crate::background::start(cwd, input)
        }
        "TaskStop" if m.background => crate::background::stop(input),
        "WebFetch" if m.web => crate::web::fetch(input),
        _ => run_polled(name, input, cwd, poll),
    }
}

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec::with_schema(
            "Read",
            "Read a text file, or look at an image (PNG, JPEG, GIF or WebP). Text is cut at 2000 lines or 50KB; use offset and limit to page through larger files.",
            r#"{
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "File path, relative to the working directory or absolute"},
                    "offset": {"type": "integer", "description": "1-based line to start from"},
                    "limit": {"type": "integer", "description": "Maximum number of lines"}
                },
                "required": ["file_path"],
                "additionalProperties": false
            }"#,
        ),
        ToolSpec::with_schema(
            "Write",
            "Write a file, creating parent directories and replacing any existing content.",
            r#"{
                "type": "object",
                "properties": {
                    "file_path": {"type": "string"},
                    "content": {"type": "string"}
                },
                "required": ["file_path", "content"],
                "additionalProperties": false
            }"#,
        ),
        ToolSpec::with_schema(
            "Edit",
            "Replace exact text in a file. old_string must match exactly once, whitespace included; add surrounding lines to make it unique, or set replace_all to change every occurrence (handy for renames). An empty old_string creates a new file containing new_string.",
            r#"{
                "type": "object",
                "properties": {
                    "file_path": {"type": "string"},
                    "old_string": {"type": "string"},
                    "new_string": {"type": "string"},
                    "replace_all": {"type": "boolean", "description": "Replace every occurrence (default false)"}
                },
                "required": ["file_path", "old_string", "new_string"],
                "additionalProperties": false
            }"#,
        ),
        ToolSpec::with_schema(
            "Bash",
            "Run a bash command in the working directory. Returns stdout and stderr combined. Long output keeps its beginning and end, and the result names a log file holding the full output, which you can read or search.",
            r#"{
                "type": "object",
                "properties": {
                    "command": {"type": "string"},
                    "timeout": {"type": "integer", "description": "Milliseconds before the command is killed (default 120000, at most 600000)"}
                },
                "required": ["command"],
                "additionalProperties": false
            }"#,
        ),
    ]
}

/// Runs a tool call. `Err` becomes an error result the model sees.
/// `stop` is polled while a command runs.
pub fn run(
    name: &str,
    input: &Value,
    cwd: &Path,
    stop: &mut dyn FnMut() -> bool,
) -> Result<String, String> {
    run_polled(name, input, cwd, &mut |_| stop())
}

fn run_polled(
    name: &str,
    input: &Value,
    cwd: &Path,
    poll: &mut dyn FnMut(Option<&str>) -> bool,
) -> Result<String, String> {
    if let Value::String(raw) = input {
        return Err(format!("tool input was not valid JSON: {raw}"));
    }
    match name {
        "Read" => read_disk(
            &resolve(cwd, str_arg(input, "file_path")?),
            input,
            &mut || poll(None),
        ),
        "Write" | "Edit" => run_files(name, input, cwd, &mut Disk),
        "Bash" => bash(cwd, input, poll),
        other => Err(format!("unknown tool: {other}")),
    }
}

/// Where Read, Write and Edit find files: the disk, or the buffers of an
/// editor that axio serves over ACP.
pub trait Files {
    fn read(&mut self, path: &Path) -> Result<Vec<u8>, String>;
    /// Reads one page for the Read tool. Buffer providers already have the
    /// contents in memory, while Disk streams from the file.
    fn read_page(&mut self, path: &Path, input: &Value) -> Result<String, String> {
        read_page(&mut Cursor::new(self.read(path)?), path, input, &mut || {
            false
        })
    }
    /// Writes `text`, making missing folders.
    fn write(&mut self, path: &Path, text: &str) -> Result<(), String>;
    fn exists(&mut self, path: &Path) -> bool {
        self.read(path).is_ok()
    }
}

pub struct Disk;

impl Files for Disk {
    fn read(&mut self, path: &Path) -> Result<Vec<u8>, String> {
        std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
    }
    fn read_page(&mut self, path: &Path, input: &Value) -> Result<String, String> {
        read_disk(path, input, &mut || false)
    }
    fn write(&mut self, path: &Path, text: &str) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
    }
    fn exists(&mut self, path: &Path) -> bool {
        path.exists()
    }
}

/// Read, Write or Edit, with files from `files`.
pub fn run_files(
    name: &str,
    input: &Value,
    cwd: &Path,
    files: &mut dyn Files,
) -> Result<String, String> {
    if let Value::String(raw) = input {
        return Err(format!("tool input was not valid JSON: {raw}"));
    }
    match name {
        "Read" => read(cwd, input, files),
        "Write" => write(cwd, input, files),
        "Edit" => edit(cwd, input, files),
        other => Err(format!("unknown tool: {other}")),
    }
}

fn str_arg<'a>(input: &'a Value, key: &str) -> Result<&'a str, String> {
    input[key]
        .as_str()
        .ok_or_else(|| format!("missing string argument: {key}"))
}

fn read_disk(path: &Path, input: &Value, stop: &mut dyn FnMut() -> bool) -> Result<String, String> {
    if stop() {
        return Err(STOPPED.into());
    }
    let file = crate::path::open_regular(path)?;
    if crate::context::image_type(path).is_some() {
        return image_result(path, &file);
    }
    read_page(&mut BufReader::new(file), path, input, stop)
}

fn read(cwd: &Path, input: &Value, files: &mut dyn Files) -> Result<String, String> {
    let path = resolve(cwd, str_arg(input, "file_path")?);
    if crate::context::image_type(&path).is_some() {
        return image_result(&path, &crate::path::open_regular(&path)?);
    }
    files.read_page(&path, input)
}

fn image_result(path: &Path, file: &std::fs::File) -> Result<String, String> {
    // The agent attaches the image itself after the tool results.
    let kb = file
        .metadata()
        .map_err(|err| format!("{}: {err}", path.display()))?
        .len()
        .div_ceil(1024);
    Ok(format!(
        "[image, {kb} KB: shown to you after the tool results]"
    ))
}

fn read_page(
    reader: &mut dyn BufRead,
    path: &Path,
    input: &Value,
    stop: &mut dyn FnMut() -> bool,
) -> Result<String, String> {
    let poll = |stop: &mut dyn FnMut() -> bool| {
        if stop() {
            Err(STOPPED.to_string())
        } else {
            Ok(())
        }
    };
    let error = |err: std::io::Error| format!("{}: {err}", path.display());
    poll(stop)?;
    let first = reader.fill_buf().map_err(error)?;
    if first[..first.len().min(8192)].contains(&0) {
        return Err(format!(
            "{} is a binary file; inspect it with a command such as file or xxd",
            path.display()
        ));
    }
    if first.is_empty() {
        return Ok(String::new());
    }

    // Skip earlier lines without storing them, even if one is very long.
    let offset = input["offset"].as_u64().unwrap_or(1).max(1);
    let mut line = 1;
    let mut unterminated = false;
    while line < offset {
        poll(stop)?;
        let chunk = reader.fill_buf().map_err(error)?;
        if chunk.is_empty() {
            let total = line - 1 + u64::from(unterminated);
            return Err(format!("offset {offset} is past the end ({total} lines)"));
        }
        let mut used = chunk.len();
        for (index, byte) in chunk.iter().enumerate() {
            if *byte == b'\n' {
                line += 1;
                if line == offset {
                    used = index + 1;
                    break;
                }
            }
        }
        unterminated = chunk[used - 1] != b'\n';
        reader.consume(used);
    }

    // One byte beyond the output budget distinguishes a full page from EOF.
    // The BufReader can look ahead by one buffer, regardless of file size.
    let mut bytes = Vec::new();
    while bytes.len() <= MAX_BYTES {
        poll(stop)?;
        let chunk = reader.fill_buf().map_err(error)?;
        if chunk.is_empty() {
            break;
        }
        let used = chunk.len().min(MAX_BYTES + 1 - bytes.len());
        bytes.extend_from_slice(&chunk[..used]);
        reader.consume(used);
    }
    if bytes.is_empty() {
        return Err(format!(
            "offset {offset} is past the end ({} lines)",
            offset - 1
        ));
    }
    let truncated = bytes.len() > MAX_BYTES;
    if truncated {
        let complete = bytes
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |end| end + 1);
        bytes.truncate(complete);
    }
    let text = String::from_utf8_lossy(&bytes);
    let limit = input["limit"]
        .as_u64()
        .unwrap_or(u64::MAX)
        .min(MAX_LINES as u64) as usize;
    let mut out = String::new();
    let mut shown = 0;
    for line in text.lines().take(limit) {
        if out.len() + line.len() + 1 > MAX_BYTES {
            break;
        }
        out.push_str(line);
        out.push('\n');
        shown += 1;
    }
    let last = offset - 1 + shown;
    if truncated || shown < text.lines().count() as u64 {
        if shown == 0 && limit > 0 {
            let next = offset.saturating_add(1);
            out.push_str(&format!(
                "[line {offset} exceeds the 50 KB limit; continue with offset {next}]"
            ));
        } else {
            let suffix = if truncated {
                String::new()
            } else {
                format!(" of {}", offset - 1 + text.lines().count() as u64)
            };
            let next = last + 1;
            out.push_str(&format!(
                "\n[showing lines {offset}-{last}{suffix}; continue with offset {next}]"
            ));
        }
    }
    Ok(out)
}

fn write(cwd: &Path, input: &Value, files: &mut dyn Files) -> Result<String, String> {
    let path = resolve(cwd, str_arg(input, "file_path")?);
    crate::sandbox::check_write(&path)?;
    let content = str_arg(input, "content")?;
    files.write(&path, content)?;
    Ok(format!(
        "wrote {} bytes to {}",
        content.len(),
        path.display()
    ))
}

fn edit(cwd: &Path, input: &Value, files: &mut dyn Files) -> Result<String, String> {
    let path = resolve(cwd, str_arg(input, "file_path")?);
    crate::sandbox::check_write(&path)?;
    let old = str_arg(input, "old_string")?;
    let new = str_arg(input, "new_string")?;
    if old.is_empty() {
        if files.exists(&path) {
            return Err(format!(
                "{} already exists; give old_string, or use Write to replace it",
                path.display()
            ));
        }
        files.write(&path, new)?;
        return Ok(format!("created {}", path.display()));
    }
    let text = String::from_utf8(files.read(&path)?)
        .map_err(|_| format!("{}: stream did not contain valid UTF-8", path.display()))?;
    let all = input["replace_all"].as_bool().unwrap_or(false);
    match text.matches(old).count() {
        0 => Err(format!("old_string not found in {}", path.display())),
        n if n > 1 && !all => Err(format!(
            "old_string matches {n} times in {}; include more context or set replace_all",
            path.display()
        )),
        n => {
            files.write(&path, &text.replace(old, new))?;
            let times = if n > 1 {
                format!(" ({n} replacements)")
            } else {
                String::new()
            };
            Ok(format!("edited {}{times}", path.display()))
        }
    }
}

/// The newest line in a command's output so far, for the interface to show:
/// the last non-blank line of its last 512 bytes, cleaned. Empty if none.
fn newest_line(out: &[u8]) -> String {
    let tail = &out[out.len().saturating_sub(512)..];
    let text = strip_ansi(&String::from_utf8_lossy(tail));
    text.split(['\n', '\r'])
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("")
        .to_string()
}

fn bash(
    cwd: &Path,
    input: &Value,
    poll: &mut dyn FnMut(Option<&str>) -> bool,
) -> Result<String, String> {
    let command = str_arg(input, "command")?;
    let timeout = Duration::from_millis(
        input["timeout"]
            .as_u64()
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .min(MAX_TIMEOUT_MS),
    );
    run_command(
        crate::sandbox::bash(command, cwd)?,
        cwd,
        timeout,
        poll,
        &mut |_| {},
        None,
    )
}

/// A command the user typed after `!`: theirs, so outside the sandbox the
/// model's commands run in. `output` gets each piece as it arrives.
pub fn shell(
    command: &str,
    cwd: &Path,
    stop: &mut dyn FnMut() -> bool,
    output: &mut dyn FnMut(&[u8]),
) -> Result<String, String> {
    let mut cmd = std::process::Command::new(crate::sandbox::bash_program());
    cmd.args(["-c", command]);
    let timeout = Duration::from_millis(MAX_TIMEOUT_MS);
    run_command(cmd, cwd, timeout, &mut |_| stop(), output, None)
}

/// What the model is told about a command the user ran in the shell
/// themselves (`!` in the terminal), with their next message.
pub fn shell_note(command: &str, result: &Result<String, String>) -> String {
    let output = match result {
        Ok(t) | Err(t) if t.is_empty() => "(no output)",
        Ok(t) | Err(t) => t,
    };
    format!(
        "[axio] Before this message the user ran a command in the shell themselves:\n$ {command}\n{output}"
    )
}

/// Runs `cmd`, calling `poll` with the newest line of its output until it
/// ends or `poll` says stop. The line belongs to this command alone.
pub(crate) fn run_command(
    cmd: std::process::Command,
    cwd: &Path,
    timeout: Duration,
    poll: &mut dyn FnMut(Option<&str>) -> bool,
    output: &mut dyn FnMut(&[u8]),
    stdout_limit: Option<usize>,
) -> Result<String, String> {
    let run = command_output(cmd, cwd, Some(timeout), false, poll, output, stdout_limit)?;
    let text = String::from_utf8_lossy(&run.stdout);
    let mut text = if stdout_limit.is_some() {
        text.into_owned()
    } else {
        shorten(&text)
    };
    if run.stopped {
        return Err(format!("{text}\n{STOPPED}"));
    }
    if run.timed_out {
        text.push_str(&format!("\n[killed after {}s]", timeout.as_secs()));
        return Err(text);
    }
    match run.status.and_then(|s| s.code()) {
        Some(0) => Ok(text),
        Some(code) => Err(format!(
            concat!("{}\n", tool_status_text!(BASH_EXIT_CODE_PREFIX), "{}]"),
            text, code
        )),
        None => Err(format!("{text}\n[terminated by signal]")),
    }
}

pub(crate) struct CommandOutput {
    pub status: Option<std::process::ExitStatus>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stopped: bool,
    timed_out: bool,
}

/// Collects byte output while polling for cancellation. Shell calls stream
/// both pipes together, while searches distinguish results from diagnostics.
pub(crate) fn command_output(
    mut cmd: std::process::Command,
    cwd: &Path,
    timeout: Option<Duration>,
    split_stderr: bool,
    poll: &mut dyn FnMut(Option<&str>) -> bool,
    output: &mut dyn FnMut(&[u8]),
    stdout_limit: Option<usize>,
) -> Result<CommandOutput, String> {
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(if stdout_limit.is_some() {
            Stdio::null()
        } else {
            Stdio::piped()
        });
    #[cfg(unix)]
    {
        // Own process group, so a timeout kills the whole pipeline.
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("could not start bash: {e}"))?;
    let (tx, rx) = std::sync::mpsc::channel();
    let stdout = Box::new(child.stdout.take().unwrap()) as Box<dyn Read + Send>;
    let stderr = child
        .stderr
        .take()
        .map(|pipe| (Box::new(pipe) as Box<dyn Read + Send>, split_stderr));
    for (mut pipe, stderr) in std::iter::once((stdout, false)).chain(stderr) {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 || tx.send((buf[..n].to_vec(), stderr)).is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);

    let started = Instant::now();
    let mut run = CommandOutput {
        status: None,
        stdout: Vec::new(),
        stderr: Vec::new(),
        stopped: false,
        timed_out: false,
    };
    let mut collect = |run: &mut CommandOutput, bytes: Vec<u8>, stderr: bool| {
        if stderr {
            run.stderr.extend(bytes);
        } else {
            output(&bytes);
            run.stdout.extend(bytes);
        }
        run.stdout.len()
    };
    let mut size = 0;
    let mut line = String::new();
    let status = loop {
        let before = size;
        while let Ok((bytes, stderr)) = rx.try_recv() {
            size = collect(&mut run, bytes, stderr);
            if stdout_limit.is_some_and(|limit| size > limit) {
                kill(&mut child);
                let _ = child.wait();
                return Err("command output exceeded the limit".into());
            }
        }
        if !split_stderr && size != before {
            line = newest_line(&run.stdout);
        }
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break Some(status);
        }
        if timeout.is_some_and(|timeout| started.elapsed() >= timeout)
            || poll(Some(line.as_str()).filter(|l| !l.is_empty()))
        {
            run.timed_out = timeout.is_some_and(|timeout| started.elapsed() >= timeout);
            run.stopped = !run.timed_out;
            kill(&mut child);
            break child.wait().ok();
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    // Background jobs can hold the pipes open; stop waiting once the shell is gone.
    let deadline = Instant::now() + Duration::from_millis(200);
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok((bytes, stderr)) => {
                let size = collect(&mut run, bytes, stderr);
                if stdout_limit.is_some_and(|limit| size > limit) {
                    return Err("command output exceeded the limit".into());
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if stdout_limit.is_some() => {
                return Err("command did not close stdout".into());
            }
            Err(_) => break,
        }
    }
    run.status = status;
    Ok(run)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn tmp() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "axio-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[test]
    fn read_refuses_a_fifo_without_waiting_for_input() {
        let dir = std::env::temp_dir().join(format!("axio-read-fifo-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("note.txt");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let writer = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let (send, result) = std::sync::mpsc::channel();
        let worker_dir = dir.clone();
        std::thread::spawn(move || {
            let input = json!({"file_path": "note.txt"});
            let direct = run("Read", &input, &worker_dir, &mut || false);
            let adapter = run_files("Read", &input, &worker_dir, &mut Disk);
            let _ = send.send([direct, adapter]);
        });
        let result = result.recv_timeout(Duration::from_secs(2));
        drop(writer);
        std::fs::remove_dir_all(dir).unwrap();
        for result in result.expect("Read waited for FIFO input") {
            let error = result.unwrap_err();
            assert!(error.contains("not a regular file"), "{error}");
        }
    }

    #[test]
    fn read_pages_a_large_file_without_counting_the_rest() {
        use std::io::Seek;
        let dir = tmp();
        let path = dir.join("large.txt");
        let input = json!({"file_path": "large.txt"});
        let content = "line\n".repeat(MAX_LINES + 20_000);
        std::fs::write(&path, &content).unwrap();
        let result = run("Read", &input, &dir, &mut || false);
        let disk_adapter = run_files("Read", &input, &dir, &mut Disk);
        let mut polls = 0;
        let cancelled = run("Read", &input, &dir, &mut || {
            polls += 1;
            polls == 4
        });
        let mut reader = BufReader::new(std::fs::File::open(&path).unwrap());
        let streamed = read_page(&mut reader, &path, &input, &mut || false);
        let consumed = reader.get_mut().stream_position().unwrap() as usize;
        drop(reader);
        std::fs::remove_dir_all(dir).unwrap();
        let result = result.unwrap();
        assert_eq!(result, disk_adapter.unwrap());
        assert_eq!(result, streamed.unwrap());
        assert_eq!(cancelled.unwrap_err(), STOPPED);
        assert!(
            consumed <= MAX_BYTES + 8193 && consumed < content.len(),
            "{consumed} bytes"
        );
        assert!(result.starts_with(&"line\n".repeat(MAX_LINES)));
        assert!(
            result.ends_with("[showing lines 1-2000; continue with offset 2001]"),
            "{}",
            result.lines().last().unwrap()
        );
    }

    #[test]
    fn read_refuses_binary_files() {
        let dir = std::env::temp_dir().join(format!("axio-binary-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.bin"), [0u8, 1, 2, 0]).unwrap();
        let err = read(&dir, &json!({"file_path": "a.bin"}), &mut Disk).unwrap_err();
        assert!(err.contains("is a binary file"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_edit_read_round_trip() {
        let dir = tmp();
        run(
            "Write",
            &json!({"file_path": "a/b.txt", "content": "one\ntwo\ntwo\n"}),
            &dir,
            &mut || false,
        )
        .unwrap();
        let dup = run(
            "Edit",
            &json!({"file_path": "a/b.txt", "old_string": "two", "new_string": "2"}),
            &dir,
            &mut || false,
        );
        assert!(dup.unwrap_err().contains("matches 2 times"));
        run(
            "Edit",
            &json!({"file_path": "a/b.txt", "old_string": "one\n", "new_string": "1\n"}),
            &dir,
            &mut || false,
        )
        .unwrap();
        let out = run(
            "Read",
            &json!({"file_path": "a/b.txt", "offset": 2, "limit": 1}),
            &dir,
            &mut || false,
        )
        .unwrap();
        assert_eq!(
            out,
            "two\n\n[showing lines 2-2 of 3; continue with offset 3]"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bash_reports_exit_codes_and_timeouts() {
        let dir = tmp();
        assert_eq!(
            run(
                "Bash",
                &json!({"command": "echo hi; echo err >&2"}),
                &dir,
                &mut || false
            )
            .unwrap()
            .lines()
            .count(),
            2
        );
        assert!(
            run("Bash", &json!({"command": "exit 3"}), &dir, &mut || false)
                .unwrap_err()
                .ends_with("[exit code 3]")
        );
        let started = Instant::now();
        let err = run(
            "Bash",
            &json!({"command": "sleep 5 | cat", "timeout": 1000}),
            &dir,
            &mut || false,
        )
        .unwrap_err();
        assert!(err.contains("killed after 1s"));
        assert!(started.elapsed() < Duration::from_secs(4));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn running_commands_report_their_newest_line() {
        let mut seen: Vec<String> = Vec::new();
        bash(
            &std::env::temp_dir(),
            &json!({"command": "printf 'one\\n\\033[32mtwo\\033[0m\\n'; sleep 0.3; printf 'three\\r'; sleep 0.3"}),
            &mut |line| {
                if let Some(l) = line
                    && seen.last().map(String::as_str) != Some(l)
                {
                    seen.push(l.into());
                }
                false
            },
        )
        .unwrap();
        assert_eq!(seen, ["two", "three"]);
        // The line is the command's own: the next command starts without it.
        let mut next = Vec::new();
        bash(
            &std::env::temp_dir(),
            &json!({"command": "sleep 0.1"}),
            &mut |line| {
                next.push(line.map(String::from));
                false
            },
        )
        .unwrap();
        assert!(
            !next.is_empty() && next.iter().all(Option::is_none),
            "{next:?}"
        );
    }

    #[test]
    fn the_users_own_commands_stream_their_output() {
        let dir = tmp();
        let mut seen = Vec::new();
        let err = shell(
            // Two pipes, two readers: a pause keeps the order fixed.
            "printf 'a\\n'; sleep 0.2; printf 'b\\n' >&2; exit 3",
            &dir,
            &mut || false,
            &mut |chunk| seen.extend_from_slice(chunk),
        )
        .unwrap_err();
        assert_eq!(err, "a\nb\n[exit code 3]");
        assert_eq!(String::from_utf8(seen).unwrap(), "a\nb\n");
        std::fs::write(dir.join("here.txt"), "marker").unwrap();
        assert_eq!(
            shell("cat here.txt", &dir, &mut || false, &mut |_| {}).unwrap(),
            "marker",
            "runs in the session's folder"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bash_stops_when_asked() {
        let dir = tmp();
        let started = Instant::now();
        let mut polls = 0;
        let err = run(
            "Bash",
            &json!({"command": "echo begun; sleep 5"}),
            &dir,
            &mut || {
                polls += 1;
                polls > 20
            },
        )
        .unwrap_err();
        assert!(err.ends_with(STOPPED), "{err}");
        assert!(started.elapsed() < Duration::from_secs(3));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn uses_claude_code_tool_names_and_parameters() {
        let specs = specs();
        let shape: Vec<(&str, Vec<&str>)> = specs
            .iter()
            .map(|t| {
                let props = t.schema["properties"].as_object().unwrap();
                (t.name.as_str(), props.keys().map(|k| k.as_str()).collect())
            })
            .collect();
        assert_eq!(
            shape,
            [
                ("Read", vec!["file_path", "limit", "offset"]),
                ("Write", vec!["content", "file_path"]),
                (
                    "Edit",
                    vec!["file_path", "new_string", "old_string", "replace_all"]
                ),
                ("Bash", vec!["command", "timeout"]),
            ]
        );
    }

    #[test]
    fn profiles_choose_the_tool_set() {
        let names = |m: Modules| specs_for(m).into_iter().map(|t| t.name).collect::<Vec<_>>();
        assert_eq!(names(Modules::default()), ["Read", "Write", "Edit", "Bash"]);
        let standard = Modules {
            search: true,
            plan: true,
            background: true,
            ..Modules::default()
        };
        assert_eq!(
            names(standard),
            [
                "Read",
                "Write",
                "Edit",
                "Bash",
                "Grep",
                "Glob",
                "TodoWrite",
                "TaskStop"
            ]
        );
        let bash = specs_for(standard)
            .into_iter()
            .find(|t| t.name == "Bash")
            .unwrap();
        assert!(bash.schema["properties"]["run_in_background"].is_object());
        let off = run_with(
            Modules::default(),
            "Grep",
            &json!({"pattern": "x"}),
            Path::new("."),
            &mut |_| false,
        );
        assert_eq!(off, Err("unknown tool: Grep".into()));
    }

    #[test]
    fn the_full_profile_adds_web_and_sandbox() {
        let full = crate::profile::load(Path::new("/nonexistent"), "full")
            .unwrap()
            .modules;
        assert!(full.sandbox);
        let names: Vec<String> = specs_for(full).into_iter().map(|t| t.name).collect();
        assert_eq!(
            names,
            [
                "Read",
                "Write",
                "Edit",
                "Bash",
                "Grep",
                "Glob",
                "TodoWrite",
                "WebFetch",
                "TaskStop"
            ]
        );
    }

    #[test]
    fn optional_tools_keep_their_wire_schemas() {
        let tools = specs_for(Modules {
            plan: true,
            web: true,
            background: true,
            ..Modules::default()
        });
        for (name, expected) in [
            (
                "TodoWrite",
                r#"{"type":"object","properties":{"todos":{"type":"array","items":{"type":"object","properties":{"content":{"type":"string"},"status":{"type":"string","enum":["pending","in_progress","completed"]},"activeForm":{"type":"string"}},"required":["content","status"]}}},"required":["todos"],"additionalProperties":false}"#,
            ),
            (
                "WebFetch",
                r#"{"type":"object","properties":{"url":{"type":"string","description":"An http or https URL"},"prompt":{"type":"string","description":"What to find on the page; leave out for the whole text"}},"required":["url"],"additionalProperties":false}"#,
            ),
            (
                "TaskStop",
                r#"{"type":"object","properties":{"task_id":{"type":"string"}},"required":["task_id"],"additionalProperties":false}"#,
            ),
        ] {
            let tool = tools.iter().find(|tool| tool.name == name).unwrap();
            let expected: Value = serde_json::from_str(expected).unwrap();
            assert_eq!(tool.schema.to_string(), expected.to_string(), "{name}");
        }
    }

    #[test]
    fn rejects_unparsed_input() {
        assert!(
            run(
                "Read",
                &Value::String("{\"pa".into()),
                Path::new("."),
                &mut || false
            )
            .is_err()
        );
    }

    #[test]
    fn long_output_keeps_both_ends_and_saves_the_rest() {
        let long = (0..3000)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let t = shorten(&long);
        assert!(t.starts_with("0\n1\n"));
        assert!(t.ends_with("2999"));
        assert!(t.contains("[… 1000 lines omitted; full output: "));
        let path = t
            .split("full output: ")
            .nth(1)
            .unwrap()
            .split(" …]")
            .next()
            .unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), long);
        std::fs::remove_file(path).unwrap();
        assert_eq!(shorten("short"), "short");
    }

    // Windows has no SIGTERM to clean up on: taskkill ends the tree at once.
    #[cfg(unix)]
    #[test]
    fn stopping_lets_the_command_clean_up_first() {
        let dir = tmp();
        let mut polls = 0;
        let err = run(
            "Bash",
            &json!({"command": "trap 'echo cleaned up; exit 0' TERM; sleep 5 & wait"}),
            &dir,
            &mut || {
                polls += 1;
                polls > 20
            },
        )
        .unwrap_err();
        assert!(err.contains("cleaned up"), "{err}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn edit_replaces_all_and_creates_files() {
        let dir = tmp();
        let no = &mut || false;
        run(
            "Edit",
            &json!({"file_path": "n/new.txt", "old_string": "", "new_string": "a a"}),
            &dir,
            no,
        )
        .unwrap();
        assert!(
            run(
                "Edit",
                &json!({"file_path": "n/new.txt", "old_string": "", "new_string": "x"}),
                &dir,
                no
            )
            .is_err()
        );
        let out = run(
            "Edit",
            &json!({"file_path": "n/new.txt", "old_string": "a", "new_string": "b", "replace_all": true}),
            &dir,
            no,
        )
        .unwrap();
        assert!(out.ends_with("(2 replacements)"));
        assert_eq!(
            std::fs::read_to_string(dir.join("n/new.txt")).unwrap(),
            "b b"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn web_search_is_a_module_of_its_own_with_no_tool_of_axios() {
        let m = Modules::from_names(&["websearch"]).unwrap();
        assert!(m.websearch && !m.web);
        assert_eq!(m.names(), ["websearch"]);
        // The provider runs it: axio has nothing to offer or to run.
        assert_eq!(specs_for(m).len(), specs().len());
        let modules = |profile: &str| {
            crate::profile::load(Path::new("/nonexistent"), profile)
                .unwrap()
                .modules
        };
        assert!(modules("standard").websearch && !modules("standard").web);
        assert!(modules("full").websearch);
        assert!(!modules("minimal").websearch);
    }

    #[test]
    fn a_shell_command_reaches_the_model_with_the_next_message() {
        assert_eq!(
            shell_note("ls", &Ok("a\nb".into())),
            "[axio] Before this message the user ran a command in the shell themselves:\n$ ls\na\nb"
        );
        assert_eq!(
            shell_note("true", &Ok(String::new())),
            "[axio] Before this message the user ran a command in the shell themselves:\n$ true\n(no output)"
        );
        assert!(
            shell_note("false", &Err("\n[exit code 1]".into()))
                .ends_with("$ false\n\n[exit code 1]")
        );
    }
}
