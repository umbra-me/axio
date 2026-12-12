pub use crate::output::shorten;
use crate::output::{MAX_BYTES, MAX_LINES};
pub use crate::path::resolve;
pub use crate::process::kill;
pub use crate::text::strip_ansi;
use crate::tool_status::tool_status_text;
pub use crate::tool_types::{Modules, STOPPED, ToolSpec, WEB_SEARCH};
use serde_json::Value;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
const MAX_EDITS: usize = 100;

/// The core tools plus the modules' tools.
pub fn specs_for(m: Modules) -> Vec<ToolSpec> {
    let mut v = specs();
    if m.multi_edit
        && let Some(edit) = v.iter_mut().find(|t| t.name == "Edit")
    {
        edit.description = "Replace exact text using old_string and new_string or an ordered edits batch. Each old_string must match once, whitespace included. Set replace_all for every match. An empty top-level old_string creates a file. A batch writes only if every edit matches.".into();
        edit.schema["properties"]["edits"] = serde_json::from_str(
            r#"{
            "type": "array",
            "minItems": 1,
            "maxItems": null,
            "items": {
                "type": "object",
                "properties": {
                    "old_string": {"type": "string", "minLength": 1},
                    "new_string": {"type": "string"},
                    "replace_all": {"type": "boolean"}
                },
                "required": ["old_string", "new_string"],
                "additionalProperties": false
            }
        }"#,
        )
        .expect("invalid edits schema");
        edit.schema["properties"]["edits"]["maxItems"] = MAX_EDITS.into();
        edit.schema["required"] = Value::Array(vec!["file_path".into()]);
        edit.schema["oneOf"] = serde_json::from_str(r#"[
            {"required": ["edits"], "properties": {"old_string": false, "new_string": false, "replace_all": false}},
            {"required": ["old_string", "new_string"], "properties": {"edits": false}}
        ]"#).expect("invalid replacement variants");
    }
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
        "Grep" if m.search => crate::search::grep(cwd, input, true),
        "Glob" if m.search => crate::search::glob(cwd, input, true),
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
        "Read" | "Write" | "Edit" => run_files(name, input, cwd, &mut Disk),
        "Bash" => bash(cwd, input, poll),
        other => Err(format!("unknown tool: {other}")),
    }
}

/// Where Read, Write and Edit find files: the disk, or the buffers of an
/// editor that axio serves over ACP.
pub trait Files {
    fn read(&mut self, path: &Path) -> Result<Vec<u8>, String>;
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

fn read(cwd: &Path, input: &Value, files: &mut dyn Files) -> Result<String, String> {
    let path = resolve(cwd, str_arg(input, "file_path")?);
    if crate::context::image_type(&path).is_some() {
        // The agent attaches the image itself after the tool results.
        let kb = std::fs::metadata(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?
            .len()
            .div_ceil(1024);
        return Ok(format!(
            "[image, {kb} KB: shown to you after the tool results]"
        ));
    }
    let bytes = files.read(&path)?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return Err(format!(
            "{} is a binary file; inspect it with a command such as file or xxd",
            path.display()
        ));
    }
    let text = String::from_utf8_lossy(&bytes);
    let offset = input["offset"].as_u64().unwrap_or(1).max(1) as usize;
    let limit = input["limit"].as_u64().map(|n| n as usize);
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return Ok(String::new());
    }
    if offset > lines.len() {
        return Err(format!(
            "offset {offset} is past the end ({} lines)",
            lines.len()
        ));
    }
    let end = limit
        .map(|l| (offset - 1 + l).min(lines.len()))
        .unwrap_or(lines.len());
    let mut out = String::new();
    let mut shown = 0;
    for line in &lines[offset - 1..end] {
        if shown == MAX_LINES || out.len() + line.len() + 1 > MAX_BYTES {
            break;
        }
        out.push_str(line);
        out.push('\n');
        shown += 1;
    }
    let last = offset - 1 + shown;
    if last < lines.len() {
        out.push_str(&format!(
            "\n[showing lines {offset}-{last} of {}; continue with offset {}]",
            lines.len(),
            last + 1
        ));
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
    if input.get("edits").is_some() {
        let path = edit_batch_path(cwd, input)?;
        let text = read_edit_file(&path, files)?;
        let (after, count) = apply_edit_batch(text, input, &path)?;
        files.write(&path, &after)?;
        return Ok(format!("edited {} ({count} replacements)", path.display()));
    }
    let path = resolve(cwd, str_arg(input, "file_path")?);
    crate::sandbox::check_write(&path)?;
    let (Some(old), Some(new)) = (input["old_string"].as_str(), input["new_string"].as_str())
    else {
        return Err("Edit requires edits or both old_string and new_string".into());
    };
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
    let text = read_edit_file(&path, files)?;
    let all = input["replace_all"].as_bool().unwrap_or(false);
    let (after, n) = replace(&text, old, new, all, &path)?;
    files.write(&path, &after)?;
    let times = if n > 1 {
        format!(" ({n} replacements)")
    } else {
        String::new()
    };
    Ok(format!("edited {}{times}", path.display()))
}

/// Check where the batch target leads, then return the path the editor knows.
pub fn edit_batch_path(cwd: &Path, input: &Value) -> Result<PathBuf, String> {
    let path = resolve(cwd, str_arg(input, "file_path")?);
    let mut ancestor = path.as_path();
    let mut target = loop {
        match ancestor.canonicalize() {
            Ok(real) => break real,
            // A buffer may live only in the editor. A dangling symlink still
            // has metadata, so it cannot be treated as a missing name.
            Err(e)
                if e.kind() == ErrorKind::NotFound
                    && std::fs::symlink_metadata(ancestor)
                        .is_err_and(|e| e.kind() == ErrorKind::NotFound) =>
            {
                ancestor = ancestor
                    .parent()
                    .ok_or_else(|| format!("{}: {e}", path.display()))?;
            }
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    };
    for part in path
        .strip_prefix(ancestor)
        .expect("ancestor is a path prefix")
        .components()
    {
        match part {
            Component::Normal(name) => target.push(name),
            Component::CurDir => {}
            _ => {
                return Err(format!(
                    "{}: cannot tell where this path leads",
                    path.display()
                ));
            }
        }
    }
    let root = crate::settings::project_root(cwd);
    let root = root
        .canonicalize()
        .map_err(|e| format!("{}: {e}", root.display()))?;
    if !target.starts_with(root) {
        return Err(format!("{} is outside the project", path.display()));
    }
    crate::sandbox::check_write(&target)?;
    Ok(path)
}

fn read_edit_file(path: &Path, files: &mut dyn Files) -> Result<String, String> {
    String::from_utf8(files.read(path)?)
        .map_err(|_| format!("{}: stream did not contain valid UTF-8", path.display()))
}

/// Compute the whole batch in memory, for execution and permission previews.
pub fn apply_edit_batch(
    mut text: String,
    input: &Value,
    path: &Path,
) -> Result<(String, usize), String> {
    let edits = edit_batch_items(input)?;
    let mut count = 0;
    for (i, edit) in edits.iter().enumerate() {
        let replaced = || {
            let old = str_arg(edit, "old_string")?;
            if old.is_empty() {
                return Err("old_string must not be empty in a batch".into());
            }
            let new = str_arg(edit, "new_string")?;
            let all = edit
                .get("replace_all")
                .map(Value::as_bool)
                .unwrap_or(Some(false))
                .ok_or("replace_all must be a boolean")?;
            replace(&text, old, new, all, path)
        };
        let (after, n) = replaced().map_err(|e| format!("edit {}: {e}", i + 1))?;
        text = after;
        count += n;
    }
    Ok((text, count))
}

pub(crate) fn edit_batch_items(input: &Value) -> Result<&[Value], String> {
    let edits = input["edits"]
        .as_array()
        .filter(|edits| !edits.is_empty())
        .ok_or("edits must be a non-empty array")?;
    if edits.len() > MAX_EDITS {
        return Err(format!("edits accepts at most {MAX_EDITS} replacements"));
    }
    if ["old_string", "new_string", "replace_all"]
        .iter()
        .any(|key| input.get(key).is_some())
    {
        return Err("choose either edits or the top-level replacement fields".into());
    }
    Ok(edits)
}

fn replace(
    text: &str,
    old: &str,
    new: &str,
    all: bool,
    path: &Path,
) -> Result<(String, usize), String> {
    match text.matches(old).count() {
        0 => Err(format!("old_string not found in {}", path.display())),
        n if n > 1 && !all => Err(format!(
            "old_string matches {n} times in {}; include more context or set replace_all",
            path.display()
        )),
        n => Ok((text.replace(old, new), n)),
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
    mut cmd: std::process::Command,
    cwd: &Path,
    timeout: Duration,
    poll: &mut dyn FnMut(Option<&str>) -> bool,
    output: &mut dyn FnMut(&[u8]),
    stdout_limit: Option<usize>,
) -> Result<String, String> {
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
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let mut readers = Vec::new();
    let stdout = Box::new(child.stdout.take().unwrap()) as Box<dyn Read + Send>;
    let stderr = child
        .stderr
        .take()
        .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>);
    for mut pipe in [Some(stdout), stderr].into_iter().flatten() {
        let tx = tx.clone();
        readers.push(std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        }));
    }
    drop(tx);

    let started = Instant::now();
    let mut out = Vec::new();
    let mut timed_out = false;
    let mut stopped = false;
    let mut line = String::new();
    let status = loop {
        let before = out.len();
        while let Ok(chunk) = rx.try_recv() {
            output(&chunk);
            out.extend_from_slice(&chunk);
            if stdout_limit.is_some_and(|limit| out.len() > limit) {
                kill(&mut child);
                let _ = child.wait();
                return Err("command output exceeded the limit".into());
            }
        }
        if out.len() != before {
            line = newest_line(&out);
        }
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break Some(status);
        }
        if started.elapsed() >= timeout || poll(Some(line.as_str()).filter(|l| !l.is_empty())) {
            timed_out = started.elapsed() >= timeout;
            stopped = !timed_out;
            kill(&mut child);
            break child.wait().ok();
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    // Background jobs can hold the pipes open; stop waiting once the shell is gone.
    let deadline = Instant::now() + Duration::from_millis(200);
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(chunk) => {
                output(&chunk);
                out.extend_from_slice(&chunk);
                if stdout_limit.is_some_and(|limit| out.len() > limit) {
                    return Err("command output exceeded the limit".into());
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if stdout_limit.is_some() => {
                return Err("command did not close stdout".into());
            }
            Err(_) => break,
        }
    }

    let text = String::from_utf8_lossy(&out);
    let mut text = if stdout_limit.is_some() {
        text.into_owned()
    } else {
        shorten(&text)
    };
    if stopped {
        return Err(format!("{text}\n{STOPPED}"));
    }
    if timed_out {
        text.push_str(&format!("\n[killed after {}s]", timeout.as_secs()));
        return Err(text);
    }
    match status.and_then(|s| s.code()) {
        Some(0) => Ok(text),
        Some(code) => Err(format!(
            concat!("{}\n", tool_status_text!(BASH_EXIT_CODE_PREFIX), "{}]"),
            text, code
        )),
        None => Err(format!("{text}\n[terminated by signal]")),
    }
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

    #[test]
    fn multi_edit_failure_leaves_the_file_unchanged() {
        let dir = tmp();
        let path = dir.join("batch.txt");
        let original = "one\ntwo\nthree\n";
        std::fs::write(&path, original).unwrap();
        let result = run(
            "Edit",
            &json!({"file_path": "batch.txt", "edits": [
                {"old_string": "one", "new_string": "first"},
                {"old_string": "two", "new_string": "second"},
                {"old_string": "absent", "new_string": "third"},
            ]}),
            &dir,
            &mut || false,
        );
        let after = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(after, original);
        let error = result.unwrap_err();
        assert!(
            error.contains("edit 3") && error.contains("old_string not found"),
            "{error}"
        );
    }

    #[test]
    fn multi_edit_rejects_an_ambiguous_match() {
        let dir = tmp();
        let path = dir.join("batch.txt");
        let original = "one\ntwo\ntwo\n";
        std::fs::write(&path, original).unwrap();
        let input = json!({"file_path": "batch.txt", "edits": [
            {"old_string": "one", "new_string": "first"},
            {"old_string": "two", "new_string": "second"},
        ]});
        let result = run("Edit", &input, &dir, &mut || false);
        let after = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(after, original);
        let error = result.unwrap_err();
        assert!(
            error.contains("edit 2") && error.contains("matches 2 times"),
            "{error}"
        );
    }

    #[test]
    fn multi_edit_applies_in_order_and_can_be_rewound() {
        check_multi_edit_rewind("one\ntwo\ntwo\n", "first\nsecond\nsecond\n");
    }

    #[test]
    fn multi_edit_preserves_crlf_and_bom_through_rewind() {
        check_multi_edit_rewind(
            "\u{feff}one\r\ntwo\r\ntwo\r\n",
            "\u{feff}first\r\nsecond\r\nsecond\r\n",
        );
    }

    fn check_multi_edit_rewind(original: &str, expected: &str) {
        use crate::agent::Agent;
        use crate::front_end::{Event, FrontEnd, Permission};
        use crate::message::Block;
        use crate::provider::{Model, Reply, Stop, Usage};

        #[derive(Default)]
        struct Answers(Vec<&'static str>);

        impl FrontEnd for Answers {
            fn can_ask_permission(&self) -> bool {
                true
            }

            fn permission(&mut self, question: Permission<'_>) -> Option<usize> {
                assert_eq!(question.prompt, "Edit batch.txt?");
                self.0.push("asked");
                Some(0)
            }

            fn event(&mut self, event: Event<'_>) {
                match event {
                    Event::PermissionPreview {
                        name: "Edit",
                        input,
                    } => {
                        assert_eq!(input["edits"].as_array().unwrap().len(), 3);
                        self.0.push("previewed");
                    }
                    Event::ToolStart { name: "Edit", .. } => self.0.push("started"),
                    Event::ToolEnd(result) => {
                        assert!(result.as_ref().unwrap().ends_with("(4 replacements)"));
                        self.0.push("ended");
                    }
                    _ => {}
                }
            }
        }

        let dir = tmp();
        let path = dir.join("batch.txt");
        std::fs::write(&path, original).unwrap();
        let mut agent = Agent::new(Model::parse("claude-test"), dir.clone(), String::new());
        agent.set_permissions(crate::permissions::Permissions::default());
        agent.set_tools(
            Modules {
                multi_edit: true,
                ..Modules::default()
            },
            Default::default(),
        );
        agent.set_complete(|request, _| {
            let (content, stop) = if request.messages.len() == 1 {
                (
                    vec![Block::ToolCall {
                        id: "batch".into(),
                        name: "Edit".into(),
                        input: json!({"file_path": "batch.txt", "edits": [
                            {"old_string": "one", "new_string": "intermediate"},
                            {"old_string": "intermediate", "new_string": "first"},
                            {"old_string": "two", "new_string": "second", "replace_all": true},
                        ]}),
                    }],
                    Stop::ToolUse,
                )
            } else {
                (
                    vec![Block::Text {
                        text: "done".into(),
                    }],
                    Stop::EndTurn,
                )
            };
            Ok(Reply {
                content,
                stop,
                usage: Usage::default(),
            })
        });
        let mut ui = Answers::default();
        agent.prompt("edit the file", &mut ui).unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        let (_, restored) = agent.rewind(agent.prompts()[0].0, true).unwrap();
        let rewound = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(ui.0, ["previewed", "asked", "started", "ended"]);
        assert_eq!(after, expected);
        assert_eq!(rewound, original);
        assert_eq!(restored, [(path, true)]);
    }

    #[test]
    fn multi_edit_uses_an_unsaved_buffer_at_the_requested_path() {
        struct Buffer {
            path: PathBuf,
            text: String,
        }

        impl Files for Buffer {
            fn read(&mut self, path: &Path) -> Result<Vec<u8>, String> {
                assert_eq!(path, self.path);
                Ok(self.text.as_bytes().to_vec())
            }

            fn write(&mut self, path: &Path, text: &str) -> Result<(), String> {
                assert_eq!(path, self.path);
                self.text = text.into();
                Ok(())
            }
        }

        let dir = tmp();
        let path = dir.join("unsaved/notes.txt");
        let input = json!({"file_path": "unsaved/notes.txt", "edits": [
            {"old_string": "before", "new_string": "after"},
        ]});
        let verdict = crate::permissions::Permissions::default().decide("Edit", &input, &dir);
        let mut buffer = Buffer {
            path: path.clone(),
            text: "before".into(),
        };
        let result = run_files("Edit", &input, &dir, &mut buffer);
        let on_disk = path.exists();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(
            matches!(verdict, crate::permissions::Verdict::Ask { .. }),
            "{verdict:?}"
        );
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(buffer.text, "after");
        assert!(!on_disk);
    }

    #[test]
    fn multi_edit_rejects_more_than_one_hundred_edits() {
        let edits = vec![json!({"old_string": "a", "new_string": "a"}); 101];
        let error =
            apply_edit_batch("a".into(), &json!({"edits": edits}), Path::new("x")).unwrap_err();
        assert!(error.contains("100"), "{error}");
    }

    #[test]
    fn multi_edit_rejects_an_empty_old_string() {
        let input = json!({"edits": [{"old_string": "", "new_string": "text"}]});
        let error = apply_edit_batch("before".into(), &input, Path::new("x")).unwrap_err();
        assert!(
            error.contains("edit 1: old_string must not be empty"),
            "{error}"
        );
    }

    #[test]
    fn multi_edit_rejects_an_empty_batch() {
        let error =
            apply_edit_batch("before".into(), &json!({"edits": []}), Path::new("x")).unwrap_err();
        assert!(error.contains("edits must be a non-empty array"), "{error}");
    }

    #[test]
    fn multi_edit_schema_requires_one_replacement_shape() {
        let full = crate::profile::load(Path::new("/nonexistent"), "full").unwrap();
        let schema = specs_for(full.modules)
            .into_iter()
            .find(|t| t.name == "Edit")
            .unwrap()
            .schema;
        assert_eq!(schema["oneOf"][0]["required"], json!(["edits"]));
        assert_eq!(
            schema["oneOf"][1]["required"],
            json!(["old_string", "new_string"])
        );
        assert_eq!(schema["properties"]["edits"]["maxItems"], 100);
        let error = run(
            "Edit",
            &json!({"file_path": "x"}),
            Path::new("."),
            &mut || false,
        )
        .unwrap_err();
        assert!(
            error.contains("edits") && error.contains("old_string") && error.contains("new_string"),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn multi_edit_refuses_a_dangling_symlink_ancestor() {
        let dir = tmp();
        std::os::unix::fs::symlink(dir.join("missing"), dir.join("dangling")).unwrap();
        let input = json!({"file_path": "dangling/notes.txt", "edits": [
            {"old_string": "a", "new_string": "b"},
        ]});
        let result = edit_batch_path(&dir, &input);
        std::fs::remove_dir_all(dir).unwrap();
        assert!(result.is_err(), "{result:?}");
    }

    #[cfg(unix)]
    #[test]
    fn multi_edit_refuses_a_symlink_outside_the_project() {
        let dir = tmp();
        let project = dir.join("project");
        std::fs::create_dir(&project).unwrap();
        let outside = dir.join("outside.txt");
        std::fs::write(&outside, "before").unwrap();
        std::os::unix::fs::symlink(&outside, project.join("batch.txt")).unwrap();
        let input = json!({"file_path": "batch.txt", "edits": [
            {"old_string": "before", "new_string": "after"},
        ]});
        let result = run("Edit", &input, &project, &mut || false);
        let verdict = crate::permissions::Permissions::default().decide("Edit", &input, &project);
        let after = std::fs::read_to_string(&outside).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(after, "before");
        assert!(result.unwrap_err().contains("outside the project"));
        assert!(
            matches!(verdict, crate::permissions::Verdict::Deny(why) if why.contains("outside the project"))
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
    fn only_full_advertises_batch_editing_by_default() {
        for name in ["minimal", "standard", "full"] {
            let profile = crate::profile::load(Path::new("/nonexistent"), name).unwrap();
            let edit = specs_for(profile.modules)
                .into_iter()
                .find(|t| t.name == "Edit")
                .unwrap();
            assert_eq!(
                edit.schema["properties"]["edits"].is_object(),
                name == "full"
            );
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
