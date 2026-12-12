use crate::changes::Log;
use crate::compact;
use crate::message::{Block, Message};
use crate::tool_status::INTERRUPTED_BEFORE_RUN;
use serde_json::{Value, json};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub(crate) const MAX_JSONL_RECORD: usize = 16 * 1024 * 1024;

/// Reads one bounded record, discarding an incomplete final append.
pub(crate) fn read_record(reader: &mut impl BufRead, record: &mut Vec<u8>) -> Result<bool, String> {
    record.clear();
    let n = reader
        .take((MAX_JSONL_RECORD + 1) as u64)
        .read_until(b'\n', record)
        .map_err(|e| e.to_string())?;
    let terminated = record.last() == Some(&b'\n');
    if n - usize::from(terminated) > MAX_JSONL_RECORD {
        return Err("session record exceeds 16 MiB".into());
    }
    if !terminated {
        record.clear();
        return Ok(false);
    }
    Ok(true)
}

#[cfg(test)]
#[test]
fn jsonl_reader_skips_crash_cut_and_rejects_oversized_records() {
    let mut record = Vec::new();
    assert!(!read_record(&mut &b"{}"[..], &mut record).unwrap());
    assert!(record.is_empty());
    let mut large = vec![b' '; MAX_JSONL_RECORD + 1];
    assert!(read_record(&mut large.as_slice(), &mut record).is_err());
    large.push(b'\n');
    assert!(read_record(&mut large.as_slice(), &mut record).is_err());
    large.truncate(MAX_JSONL_RECORD);
    assert!(!read_record(&mut large.as_slice(), &mut record).unwrap());
    large.push(b'\n');
    assert!(read_record(&mut large.as_slice(), &mut record).unwrap());
    assert!(read_record(&mut &b"{}\n"[..], &mut record).unwrap());
    assert_eq!(record, b"{}\n");
}

/// An append-only JSONL transcript: a header line, then one line per message.
pub struct Session {
    pub path: PathBuf,
    file: File,
}

impl Session {
    pub(crate) fn from_open_file(path: PathBuf, mut file: File) -> Result<Session, String> {
        let last = last_file_byte(&mut file).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::finish_open(path, file, last != b'\n')
    }

    pub fn create(dir: &Path, cwd: &Path) -> Result<Session, String> {
        crate::private::dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let millis = now.as_millis();
        let pid = std::process::id();
        let mut n = 0u32;
        let path = loop {
            let name = if n == 0 {
                format!("{millis:013}-{pid}.jsonl")
            } else {
                format!("{millis:013}-{pid}-{n}.jsonl")
            };
            let path = dir.join(name);
            if !path.exists() {
                break path;
            }
            n += 1;
            if n > 1000 {
                return Err(format!("{}: could not name a new session", dir.display()));
            }
        };
        let mut session = Session::open(path)?;
        session.write_json(&json!({
            "type": "session",
            "version": 1,
            "cwd": cwd.display().to_string(),
            "created_ms": now.as_millis() as u64,
        }))?;
        Ok(session)
    }

    pub fn open(path: PathBuf) -> Result<Session, String> {
        let err = |e: std::io::Error| format!("{}: {e}", path.display());
        let torn = last_byte(&path).is_some_and(|c| c != b'\n');
        let file = crate::private::append(&path).map_err(err)?;
        Self::finish_open(path, file, torn)
    }

    fn finish_open(path: PathBuf, mut file: File, torn: bool) -> Result<Session, String> {
        // Keep the next append separate from the crash-cut record.
        if torn {
            file.write_all(b"\n")
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Ok(Session { path, file })
    }

    pub fn append(&mut self, m: &Message) -> Result<(), String> {
        self.write_json(&json!({"type": "message", "message": m}))
    }

    /// The conversation goes back to its first `keep` messages, and with
    /// `files` the files changed since were put back.
    pub fn rewind(&mut self, keep: usize, files: bool) -> Result<(), String> {
        let mut line = json!({"type": "rewind", "keep": keep});
        if files {
            line["files"] = true.into();
        }
        self.write_json(&line)
    }

    pub fn compaction(&mut self, summary: &str) -> Result<(), String> {
        self.write_json(&json!({"type": "compaction", "summary": summary}))
    }

    /// Stores `title` beside the transcript, never inside it. Another handle
    /// can keep appending to the session file while this one renames.
    pub fn set_title(&mut self, title: &str) -> Result<(), String> {
        let title = sanitize_title(title);
        if title.is_empty() {
            return Err("a session name cannot be empty".into());
        }
        write_sidecar(&self.path, &title)
    }

    fn write_json(&mut self, v: &Value) -> Result<(), String> {
        #[cfg(feature = "ordered-json")]
        let v = &crate::sorted_json(v);
        self.write_line(v)
    }

    pub(crate) fn write_line(&mut self, v: &dyn std::fmt::Display) -> Result<(), String> {
        writeln!(self.file, "{v}").map_err(|e| format!("{}: {e}", self.path.display()))
    }
}

/// One step of a session as it was said, for reading back.
pub enum Entry {
    Said(Message),
    /// The history before this was replaced by this summary.
    Compacted(String),
}

/// Loads a transcript. Compaction entries replay the same summary the live
/// session applied, and a tool call left without a result by an interrupted
/// run is closed wherever it sits, so the provider accepts the history.
pub fn load(path: &Path) -> Result<Vec<Message>, String> {
    Ok(replay(path, false, None)?.0)
}

/// `load`, with the file changes the session recorded.
pub fn load_all(path: &Path) -> Result<(Vec<Message>, Log), String> {
    let mut log = Log::default();
    let messages = replay(path, false, Some(&mut log))?.0;
    log.loaded();
    Ok((messages, log))
}

/// Everything said in a session, in order: what came before a compaction is
/// kept and the compaction marked, and what a rewind took back is left out.
/// `load` gives the history the model continues from instead.
pub fn history(path: &Path) -> Result<Vec<Entry>, String> {
    Ok(replay(path, true, None)?.1)
}

/// Reads a transcript once for both views, so they cannot disagree about
/// what a line means. `said` is filled only when `keep_said`, and `log`
/// takes the file changes, through the calls the live agent made.
fn replay(
    path: &Path,
    keep_said: bool,
    log: Option<&mut Log>,
) -> Result<(Vec<Message>, Vec<Entry>), String> {
    let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut reader = BufReader::new(file);
    // Terminal resume repairs interrupted appends after replaying the last line.
    replay_records(keep_said, log, |line| {
        let n = reader.read_until(b'\n', line).map_err(|e| e.to_string())?;
        if std::str::from_utf8(line).is_err() {
            *line = String::from_utf8_lossy(line).into_owned().into_bytes();
        }
        Ok(n != 0)
    })
    .map_err(|e| format!("{}: {e}", path.display()))
}

pub(crate) fn replay_reader(
    mut reader: impl BufRead,
    keep_said: bool,
    log: Option<&mut Log>,
) -> Result<(Vec<Message>, Vec<Entry>), String> {
    replay_records(keep_said, log, |line| read_record(&mut reader, line))
}

fn replay_records(
    keep_said: bool,
    mut log: Option<&mut Log>,
    mut read: impl FnMut(&mut Vec<u8>) -> Result<bool, String>,
) -> Result<(Vec<Message>, Vec<Entry>), String> {
    let mut messages = Vec::new();
    // Each entry with the history's length once it was in, which is what a
    // rewind counts in.
    let mut said: Vec<(usize, Entry)> = Vec::new();
    // Entries before this predate the last compaction; no rewind reaches them.
    let mut floor = 0;
    let mut line = Vec::new();
    loop {
        line.clear();
        if !read(&mut line)? {
            break;
        }
        let Ok(mut v) = serde_json::from_slice::<Value>(&line) else {
            continue; // A crash can leave a partial record.
        };
        // The tag is copied into a word before the message is taken out,
        // so the strings in the message are moved, not cloned.
        enum Kind {
            Message,
            Compaction,
            Rewind,
            Change,
            Other,
        }
        let kind = match v.get("type").and_then(Value::as_str) {
            Some("message") => Kind::Message,
            Some("compaction") => Kind::Compaction,
            Some("rewind") => Kind::Rewind,
            Some("change") => Kind::Change,
            _ => Kind::Other,
        };
        match kind {
            Kind::Message => {
                let Some(raw) = v.as_object_mut().and_then(|o| o.remove("message")) else {
                    continue;
                };
                if let Some(m) = Message::from_stored(raw) {
                    close_open_calls(&mut messages, Some(&m));
                    let prompt = crate::agent::prompt_text(&m).is_some();
                    if keep_said {
                        compact::append(&mut messages, m.clone());
                        said.push((messages.len(), Entry::Said(m)));
                    } else {
                        compact::append(&mut messages, m);
                    }
                    if let (Some(log), true) = (log.as_deref_mut(), prompt) {
                        log.prompt(messages.len() - 1);
                    }
                }
            }
            Kind::Compaction => {
                if let Some(summary) = v["summary"].as_str() {
                    close_open_calls(&mut messages, None);
                    compact::apply(&mut messages, summary);
                    if let Some(log) = log.as_deref_mut() {
                        log.compact();
                    }
                    if keep_said {
                        said.push((messages.len(), Entry::Compacted(summary.into())));
                        floor = said.len();
                    }
                }
            }
            Kind::Rewind => {
                if let Some(keep) = v["keep"].as_u64() {
                    messages.truncate(keep as usize);
                    if let Some(log) = log.as_deref_mut() {
                        log.rewind(keep as usize, v["files"] == true);
                    }
                    let cut = said[floor..]
                        .iter()
                        .position(|(len, _)| *len > keep as usize)
                        .map_or(said.len(), |i| floor + i);
                    said.truncate(cut);
                }
            }
            Kind::Change => {
                if let Some(log) = log.as_deref_mut() {
                    log.load(&v);
                }
            }
            _ => {}
        }
    }
    close_open_calls(&mut messages, None);
    Ok((messages, said.into_iter().map(|(_, e)| e).collect()))
}

/// Adds error results for calls in the last message that `next` does not answer.
fn close_open_calls(messages: &mut Vec<Message>, next: Option<&Message>) {
    let Some(last) = messages.last() else { return };
    let answered: Vec<&str> = match next {
        Some(Message::User { content }) => content
            .iter()
            .filter_map(|b| match b {
                Block::ToolResult { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let open: Vec<Block> = last
        .tool_calls()
        .into_iter()
        .filter(|(id, _, _)| !answered.contains(id))
        .map(|(id, _, _)| Block::ToolResult {
            id: id.to_string(),
            output: INTERRUPTED_BEFORE_RUN.into(),
            is_error: true,
        })
        .collect();
    if !open.is_empty() {
        messages.push(Message::User { content: open });
    }
}

/// Session `id`'s transcript, in whichever working directory's folder.
pub fn find(home: &Path, id: &str) -> Option<PathBuf> {
    let folders = std::fs::read_dir(home.join("sessions")).ok()?;
    folders
        .flatten()
        .map(|f| f.path().join(format!("{id}.jsonl")))
        .find(|p| p.is_file())
}

/// The session `--session` names: a transcript's path, or a session's id as
/// `axio acp` and the session list give it.
pub fn named(home: &Path, given: &Path) -> Result<PathBuf, String> {
    if given.is_file() {
        return Ok(given.to_path_buf());
    }
    let id = given.to_str().filter(|id| {
        !id.is_empty()
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    });
    id.and_then(|id| find(home, id)).ok_or_else(|| {
        format!(
            "no session {}: give a session file or a session's id",
            given.display()
        )
    })
}

/// A new session for `cwd` that starts with `parent`'s history: its own
/// header, then the parent's lines as they are. The parent is only read.
/// The copy is titled `<title> (fork)`, or the first prompt when the parent
/// was never named.
pub fn fork(home: &Path, parent: &Path, cwd: &Path) -> Result<PathBuf, String> {
    use std::io::Read;
    let captured = std::fs::metadata(parent)
        .map_err(|e| format!("{}: {e}", parent.display()))?
        .len() as usize;
    let mut file = File::open(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    let mut snapshot = vec![0u8; captured];
    let mut got = 0;
    while got < captured {
        match file.read(&mut snapshot[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("{}: {e}", parent.display())),
        }
    }
    snapshot.truncate(got);
    // Only complete records. A line the parent is still writing stays there.
    if let Some(i) = snapshot.iter().rposition(|b| *b == b'\n') {
        snapshot.truncate(i + 1);
    } else {
        snapshot.clear();
    }
    let body = match snapshot.iter().position(|b| *b == b'\n') {
        Some(i) => &snapshot[i + 1..],
        None => &[][..],
    };
    let dir = dir_for(home, cwd);
    let child = reserve_session(&dir)?;
    if child == parent {
        let _ = std::fs::remove_file(&child);
        return Err("the fork would write over its parent".into());
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let header = json!({
        "type": "session",
        "version": 1,
        "cwd": cwd.display().to_string(),
        "created_ms": now.as_millis() as u64,
    });
    let mut out = Vec::new();
    writeln!(out, "{header}").map_err(|e| e.to_string())?;
    out.extend_from_slice(body);
    let tmp_name = format!(
        ".{}.{}.tmp",
        child
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("session.jsonl"),
        std::process::id()
    );
    let tmp = child.with_file_name(tmp_name);
    if let Err(e) = crate::private::write(&tmp, &out) {
        let _ = std::fs::remove_file(&child);
        return Err(format!("{}: {e}", tmp.display()));
    }
    if let Err(e) = replace_file(&tmp, &child) {
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_file(&child);
        return Err(e);
    }
    write_sidecar(&child, &fork_title(parent, &snapshot))?;
    Ok(child)
}

/// The title stored beside the session, or on its header for an older file.
pub fn title(path: &Path) -> Result<Option<String>, String> {
    if let Some(title) = read_sidecar(path) {
        return Ok(Some(title));
    }
    let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut buf = Vec::new();
    use std::io::Read;
    let mut byte = [0u8; 1];
    loop {
        match file.read(&mut byte) {
            Ok(0) => break,
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) => buf.push(byte[0]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    let Ok(text) = std::str::from_utf8(&buf) else {
        return Ok(None);
    };
    Ok(header_title(text))
}

/// Sessions are grouped by working directory, like `--Users-me-project--`.
pub fn dir_for(home: &Path, cwd: &Path) -> PathBuf {
    let slug: String = cwd
        .display()
        .to_string()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    home.join("sessions").join(format!("-{slug}-"))
}

/// The per-project session folders under `home`, newest first.
pub fn folders(home: &Path) -> Vec<PathBuf> {
    try_folders(home).unwrap_or_default()
}

/// As [`folders`], with listing errors for a view that can display them.
pub fn try_folders(home: &Path) -> std::io::Result<Vec<PathBuf>> {
    let dir = home.join("sessions");
    match std::fs::read_dir(dir) {
        Ok(entries) => Ok(newest(entries, true)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// The session in `dir` used most recently.
pub fn latest(dir: &Path) -> Option<PathBuf> {
    by_last_use(dir).into_iter().next()
}

/// Session files in `dir`, most recently used first, without reading them.
fn by_last_use(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|entries| newest(entries, false))
        .unwrap_or_default()
}

fn newest(entries: std::fs::ReadDir, folders: bool) -> Vec<PathBuf> {
    let mut paths: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !folders && path.extension().is_none_or(|x| x != "jsonl") {
                return None;
            }
            // DirEntry metadata describes the entry itself, including a link.
            let meta = entry.metadata().ok()?;
            let include = if folders {
                meta.is_dir()
            } else {
                meta.is_file()
            };
            if !include {
                return None;
            }
            Some((meta.modified().ok()?, path))
        })
        .collect();
    paths.sort_by(|a, b| b.cmp(a));
    paths.into_iter().map(|(_, path)| path).collect()
}

fn last_byte(path: &Path) -> Option<u8> {
    last_file_byte(&mut File::open(path).ok()?).ok()
}

fn last_file_byte(file: &mut File) -> std::io::Result<u8> {
    file.seek(SeekFrom::End(-1))?;
    let mut b = [0u8];
    file.read_exact(&mut b)?;
    Ok(b[0])
}

/// A saved session, for choosing one to continue.
pub struct Summary {
    pub path: PathBuf,
    pub modified: std::time::SystemTime,
    /// Set with `/name` or `--name`. Absent on sessions written before titles.
    pub title: Option<String>,
    /// The working directory from the session header.
    pub cwd: Option<String>,
    pub first_prompt: String,
    /// Count in the preview. The numbered picker uses zero for a truncated file.
    pub messages: usize,
}

impl Summary {
    /// The title, the first prompt, or the session id when neither was readable.
    pub fn label(&self) -> String {
        if let Some(title) = self.title.as_deref().filter(|t| !t.is_empty()) {
            return title.to_string();
        }
        if !self.first_prompt.is_empty() {
            return self.first_prompt.clone();
        }
        self.path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("session")
            .to_string()
    }
}

/// One line, with control characters removed, for a label printed at the terminal.
pub fn plain(text: &str) -> String {
    let cleaned = crate::text::clean(text);
    let mut out = String::with_capacity(cleaned.len());
    let mut gap = false;
    for c in cleaned.chars() {
        if c == '\n' || c == '\r' || c == '\t' {
            gap = true;
            continue;
        }
        if gap {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            gap = false;
        }
        out.push(c);
    }
    out
}

/// The sessions in `dir`, most recently used first.
pub fn recent(dir: &Path, limit: usize) -> Vec<Summary> {
    list_recent(dir, limit, false)
}

pub(crate) fn list_recent(dir: &Path, limit: usize, count: bool) -> Vec<Summary> {
    page(dir, limit, count, |_| None).unwrap_or_default().0
}

/// Return a page and the number of older files left unopened. A client
/// may recover a display title from the last partial record at the byte cap.
pub fn recent_page(
    dir: &Path,
    limit: usize,
    partial_title: fn(&[u8]) -> Option<String>,
) -> std::io::Result<(Vec<Summary>, usize)> {
    page(dir, limit, false, partial_title)
}

fn page(
    dir: &Path,
    limit: usize,
    count: bool,
    partial_title: fn(&[u8]) -> Option<String>,
) -> std::io::Result<(Vec<Summary>, usize)> {
    let mut files = newest(std::fs::read_dir(dir)?, false).into_iter();
    let rows = files
        .by_ref()
        .filter_map(|path| preview(&path, count, partial_title).map(|found| found.summary))
        .take(limit)
        .collect();
    Ok((rows, files.len()))
}

/// Sessions in `dir` whose title or first prompt contains `query`,
/// case-insensitively. Later messages are not searched, and are not read.
pub fn search(dir: &Path, query: &str) -> Vec<Summary> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    by_last_use(dir)
        .into_iter()
        .filter_map(|path| preview(&path, false, |_| None))
        .filter(|found| {
            found
                .summary
                .title
                .as_deref()
                .unwrap_or("")
                .to_lowercase()
                .contains(&q)
                || found.prompt.to_lowercase().contains(&q)
        })
        .map(|found| found.summary)
        .collect()
}

/// Newlines become a single space, then the ends are trimmed. A title stays
/// one line in the picker.
fn sanitize_title(title: &str) -> String {
    let mut out = String::with_capacity(title.len().min(SUMMARY_CAP));
    let mut gap = false;
    for c in title.chars() {
        if c.is_control() {
            gap = true;
            continue;
        }
        if gap {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            gap = false;
        }
        out.push(c);
        if out.len() >= SUMMARY_CAP {
            break;
        }
    }
    cap_summary(out.trim())
}

fn header_title(line: &str) -> Option<String> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    if v["type"] != "session" {
        return None;
    }
    v["title"]
        .as_str()
        .map(sanitize_title)
        .filter(|t| !t.is_empty())
}

fn fork_title(parent: &Path, snapshot: &[u8]) -> String {
    let stored = read_sidecar(parent).or_else(|| {
        let header = snapshot.split(|b| *b == b'\n').next().unwrap_or_default();
        let text = std::str::from_utf8(header).ok()?;
        header_title(text)
    });
    let prompt = if stored.is_none() {
        snapshot.split(|b| *b == b'\n').skip(1).find_map(|line| {
            let text = std::str::from_utf8(line).ok()?;
            let v = serde_json::from_str::<Value>(text).ok()?;
            user_text_of(&v)
        })
    } else {
        None
    };
    let base = stored.or(prompt).unwrap_or_default();
    let named = if base.is_empty() {
        "(fork)".into()
    } else {
        format!("{base} (fork)")
    };
    sanitize_title(&named)
}

fn sidecar_path(session: &Path) -> PathBuf {
    let stem = session
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("session");
    session.with_file_name(format!("{stem}.title"))
}

fn write_sidecar(session: &Path, title: &str) -> Result<(), String> {
    let dest = sidecar_path(session);
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("session.title");
    let tmp = dest.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    crate::private::write(&tmp, title.as_bytes()).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let replaced = replace_file(&tmp, &dest);
    if replaced.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    replaced
}

fn listed_file(path: &Path) -> Option<File> {
    let listed = std::fs::symlink_metadata(path).ok()?;
    if !listed.is_file() {
        return None;
    }
    let file = File::open(path).ok()?;
    let opened = file.metadata().ok()?;
    if !opened.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if listed.dev() != opened.dev() || listed.ino() != opened.ino() {
            return None;
        }
    }
    Some(file)
}

fn read_sidecar(session: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    listed_file(&sidecar_path(session))?
        .take(LIST_BYTES as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let title = sanitize_title(text);
    (!title.is_empty()).then_some(title)
}

/// An empty session file created exclusively, so two forks cannot share a path.
fn reserve_session(dir: &Path) -> Result<PathBuf, String> {
    crate::private::dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let millis = now.as_millis();
    let pid = std::process::id();
    for n in 0..1000 {
        let name = if n == 0 {
            format!("{millis:013}-{pid}.jsonl")
        } else {
            format!("{millis:013}-{pid}-{n}.jsonl")
        };
        let path = dir.join(name);
        match crate::private::options()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => {
                drop(file);
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    Err(format!("{}: could not name a new session", dir.display()))
}

/// Moves `tmp` onto `dest`. Unix rename replaces `dest`. Windows will not,
/// so the previous file steps aside and comes back if the move fails.
fn replace_file(tmp: &Path, dest: &Path) -> Result<(), String> {
    match std::fs::rename(tmp, dest) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            let aside = dest.with_extension("jsonl.aside");
            std::fs::rename(dest, &aside).map_err(|e| format!("{}: {e}", dest.display()))?;
            if let Err(e) = std::fs::rename(tmp, dest) {
                let _ = std::fs::rename(&aside, dest);
                return Err(format!("{}: {e}", dest.display()));
            }
            let _ = std::fs::remove_file(&aside);
            Ok(())
        }
        Err(err) => Err(format!("{}: {err}", dest.display())),
    }
}

/// Listing a session never reads more than this much of its file.
const LIST_BYTES: usize = 64 * 1024;

/// A listed title or first prompt. Cut on a character boundary.
const SUMMARY_CAP: usize = 1024;

fn cap_summary(text: &str) -> String {
    if text.len() <= SUMMARY_CAP {
        return text.to_string();
    }
    let mut end = SUMMARY_CAP;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// Title, directory and first prompt from the start of the file. Metadata
/// comes only from physical line 1, and only when that line is valid UTF-8.
/// Only the numbered picker needs counts. Search and other lists stop at
/// the first prompt. No caller reads past [`LIST_BYTES`].
/// `prompt` is the first user text before it is clipped for display.
fn preview(path: &Path, count: bool, partial_title: fn(&[u8]) -> Option<String>) -> Option<Found> {
    let file = listed_file(path)?;
    let meta = file.metadata().ok()?;
    let modified = meta.modified().ok()?;
    let oversized = meta.len() > LIST_BYTES as u64;
    let count_full_file = count && !oversized;
    let mut reader = BufReader::new(file.take(LIST_BYTES as u64));
    let mut title = read_sidecar(path);
    let mut cwd = None;
    let mut prompt = String::new();
    let mut messages = 0usize;
    let mut last_user = false;
    let mut line_no = 0usize;
    while let Some(raw) = read_capped_line(&mut reader).ok().flatten() {
        if raw.is_empty() {
            continue;
        }
        line_no += 1;
        if oversized
            && reader.buffer().is_empty()
            && reader.get_ref().limit() == 0
            && prompt.is_empty()
            && let Some(text) = partial_title(&raw)
        {
            prompt = text;
            break;
        }
        let Ok(text) = std::str::from_utf8(&raw) else {
            // A damaged header contributes no cwd or title. Later bad lines
            // are skipped; the records after them can still be listed.
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(text.trim()) else {
            continue;
        };
        if line_no == 1 && v["type"] == "session" {
            if title.is_none() {
                title = header_title(text);
            }
            cwd = v["cwd"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            continue;
        }
        if v["type"] == "session" {
            continue;
        }
        note_value(&v, &mut messages, &mut last_user);
        if prompt.is_empty()
            && let Some(text) = user_text_of(&v)
        {
            prompt = text;
            if !count_full_file {
                break;
            }
        }
    }
    if messages == 0 && title.is_none() && prompt.is_empty() && !oversized {
        return None;
    }
    Some(Found {
        summary: Summary {
            path: path.to_path_buf(),
            modified,
            title,
            cwd,
            first_prompt: cap_summary(&prompt),
            messages: if count && oversized { 0 } else { messages },
        },
        prompt,
    })
}

struct Found {
    summary: Summary,
    /// The first user text before the display cap, so search can match it.
    prompt: String,
}

/// The next line. `reader` is already limited, and a short `read` is fine:
/// the buffer asks again until a newline or the end.
fn read_capped_line(reader: &mut impl BufRead) -> std::io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    enum Step {
        End,
        Newline(usize),
        More(usize),
    }
    loop {
        let step = {
            let available = reader.fill_buf()?;
            if available.is_empty() {
                Step::End
            } else if let Some(i) = available.iter().position(|b| *b == b'\n') {
                line.extend_from_slice(&available[..i]);
                Step::Newline(i + 1)
            } else {
                let n = available.len();
                line.extend_from_slice(available);
                Step::More(n)
            }
        };
        match step {
            Step::End => {
                if line.is_empty() {
                    return Ok(None);
                }
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(Some(line));
            }
            Step::Newline(n) => {
                reader.consume(n);
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(Some(line));
            }
            Step::More(n) => reader.consume(n),
        }
    }
}

fn note_value(v: &Value, messages: &mut usize, last_user: &mut bool) {
    match v["type"].as_str() {
        Some("message") => {
            let user = v["message"]["role"] == "user";
            if !(user && *last_user) {
                *messages += 1;
            }
            *last_user = user;
        }
        Some("compaction") => {
            *messages = 1;
            *last_user = true;
        }
        Some("rewind") => {
            if let Some(keep) = v["keep"].as_u64() {
                *messages = (keep as usize).min(*messages);
                *last_user = false;
            }
        }
        _ => {}
    }
}

fn user_text_of(v: &Value) -> Option<String> {
    if v["type"] != "message" || v["message"]["role"] != "user" {
        return None;
    }
    let content = v["message"]["content"].as_array()?;
    for block in content {
        if block["type"] == "text" {
            let text = block["text"].as_str()?;
            if !text.is_empty() && !text.starts_with('[') {
                return Some(text.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn sessions_are_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("axio-session-perm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let s = Session::create(&dir.join("sessions/-x-"), &dir).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&s.path), 0o600);
        assert_eq!(mode(&dir.join("sessions/-x-")), 0o700);
    }

    use crate::message::Message as M;

    #[test]
    fn a_session_is_named_by_its_path_or_its_id() {
        let home = std::env::temp_dir().join(format!("axio-named-session-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let cwd = home.join("work");
        let s = Session::create(&dir_for(&home, &cwd), &cwd).unwrap();
        let id = s.path.file_stem().unwrap().to_str().unwrap().to_string();
        assert_eq!(named(&home, &s.path).unwrap(), s.path);
        assert_eq!(named(&home, Path::new(&id)).unwrap(), s.path);
        let missing = named(&home, Path::new("nope")).unwrap_err();
        assert!(missing.contains("no session nope"), "{missing}");
        assert!(named(&home, Path::new("../escape")).is_err());
        assert!(named(&home, Path::new("")).is_err());
    }

    #[test]
    fn a_rewind_line_replays_on_load() {
        let dir = std::env::temp_dir().join(format!("axio-rewind-session-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Session::create(&dir, &dir).unwrap();
        for m in [
            M::user_text("one"),
            M::Assistant {
                content: vec![crate::message::Block::Text { text: "a".into() }],
            },
            M::user_text("two"),
        ] {
            s.append(&m).unwrap();
        }
        s.rewind(2, false).unwrap();
        s.append(&M::user_text("three")).unwrap();
        let loaded = load(&s.path).unwrap();
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[2].text(), "three");
    }
    use super::*;

    #[test]
    fn latest_is_the_one_used_last() {
        let dir = std::env::temp_dir().join(format!("axio-latest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (old, new) = (dir.join("100-1.jsonl"), dir.join("200-1.jsonl"));
        std::fs::write(&new, "{}\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&old, "{}\n").unwrap();
        assert_eq!(
            latest(&dir),
            Some(old),
            "used after the newer-named one was created"
        );
        assert_eq!(last_byte(&new), Some(b'\n'));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crash_cut_last_line_is_skipped_and_earlier_records_replay() {
        let dir = std::env::temp_dir().join(format!("axio-session-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Session::create(&dir, Path::new("/w")).unwrap();
        s.append(&Message::user_text("hi")).unwrap();
        s.append(&Message::Assistant {
            content: vec![Block::ToolCall {
                id: "t1".into(),
                name: "bash".into(),
                input: json!({"command": "ls"}),
            }],
        })
        .unwrap();
        let path = s.path.clone();
        drop(s);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"type\":\"mess")
            .unwrap();

        let (loaded, _) =
            replay_reader(BufReader::new(File::open(&path).unwrap()), false, None).unwrap();
        assert_eq!(loaded, load(&path).unwrap());
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[0], Message::user_text("hi"));
        assert!(matches!(
            &loaded[2],
            Message::User { content } if matches!(&content[0], Block::ToolResult { id, is_error: true, .. } if id == "t1")
        ));
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .append(true)
            .open(&path)
            .unwrap();
        // A crash can also split a UTF-8 character within that last record.
        file.write_all(b"age\",\"message\":\"\xc3").unwrap();
        let mut resumed = Session::from_open_file(path.clone(), file).unwrap();
        resumed.append(&Message::user_text("continued")).unwrap();
        drop(resumed);
        let (loaded, _) =
            replay_reader(BufReader::new(File::open(&path).unwrap()), false, None).unwrap();
        assert_eq!(loaded.last().unwrap().text(), "continued");
        assert_eq!(latest(&dir), Some(path));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_bad_message_is_skipped_and_a_compaction_still_applies() {
        let dir = std::env::temp_dir().join(format!("axio-session-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let s = Session::create(&dir, Path::new("/w")).unwrap();
        let path = s.path.clone();
        drop(s);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(
                b"{\"type\":\"message\",\"message\":1}\n\
                  {\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"kept\"}]}}\n\
                  {\"type\":\"compaction\",\"summary\":\"sum\",\"message\":1}\n",
            )
            .unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].text().contains("sum"), "{}", loaded[0].text());
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn readers_agree(line: &str) -> bool {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return true;
        };
        if v.get("type").and_then(Value::as_str) != Some("message") {
            return true;
        }
        let raw = v.get("message").cloned().unwrap_or(Value::Null);
        let via_serde = serde_json::from_value::<Message>(raw.clone());
        let via_reader = Message::from_stored(raw);
        match (via_serde, via_reader) {
            (Ok(a), Some(b)) => a == b,
            (Err(_), None) => true,
            _ => false,
        }
    }

    fn bench_shaped_transcript(turns: usize) -> String {
        let prose = "The parser reads one token at a time and keeps a small stack of open brackets so that it can report the first unbalanced one. ";
        let listing = (0..60)
            .map(|n| format!("{n:4} | let value_{n} = compute(input, {n}) + offset; // keep"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut out = String::from(
            "{\"type\":\"session\",\"version\":1,\"cwd\":\"/work\",\"created_ms\":1}\n",
        );
        for t in 0..turns {
            let call = format!("call_{t}");
            for message in [
                json!({"role": "user", "content": [{"type": "text", "text": format!("Step {t}: {prose}{prose}")}]}),
                json!({"role": "assistant", "content": [{"type": "tool_call", "id": call, "name": "Bash", "input": {"command": format!("sed -n 1,60p src/part_{t}.rs")}}]}),
                json!({"role": "user", "content": [{"type": "tool_result", "id": call, "output": listing, "is_error": false}]}),
                json!({"role": "assistant", "content": [{"type": "text", "text": format!("## Step {t}\n\n{prose}{prose}{prose}{prose}{prose}{prose}")}]}),
            ] {
                out.push_str(
                    &serde_json::to_string(&json!({"type": "message", "message": message}))
                        .unwrap(),
                );
                out.push('\n');
            }
        }
        out
    }

    #[test]
    fn saved_sessions_decode_like_serde() {
        let mut compared = 0;
        let golden = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../crates/axio-gui/tests/sessions");
        let mut files = Vec::new();
        for entry in std::fs::read_dir(&golden).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                files.push(path);
            }
        }
        files.sort();
        assert!(
            !files.is_empty(),
            "no golden sessions in {}",
            golden.display()
        );
        for path in &files {
            let text = std::fs::read_to_string(path).unwrap();
            for (n, line) in text.lines().enumerate() {
                if !line.contains("\"message\"") {
                    continue;
                }
                assert!(readers_agree(line), "{}:{} {line}", path.display(), n + 1);
                compared += 1;
            }
        }
        let shaped = bench_shaped_transcript(2);
        for (n, line) in shaped.lines().enumerate() {
            assert!(readers_agree(line), "bench shape line {n}");
            if line.contains("\"message\"") {
                compared += 1;
            }
        }
        // A message field that is not an object is rejected by both.
        assert!(readers_agree(r#"{"type":"message","message":1}"#));
        assert!(compared > 8, "compared {compared} messages");
    }

    fn call(id: &str) -> Message {
        Message::Assistant {
            content: vec![Block::ToolCall {
                id: id.into(),
                name: "bash".into(),
                input: json!({"command": "ls"}),
            }],
        }
    }

    #[test]
    fn closes_calls_left_open_mid_history_and_replays_compaction() {
        let dir = std::env::temp_dir().join(format!("axio-session-mid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Session::create(&dir, Path::new("/w")).unwrap();
        s.append(&Message::user_text("one")).unwrap();
        s.append(&call("t1")).unwrap();
        let path = s.path.clone();
        drop(s);
        // A crash mid-line, then a resumed run carries on in the same file.
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"ty")
            .unwrap();
        let mut s = Session::open(path.clone()).unwrap();
        s.append(&Message::user_text("two")).unwrap();
        s.append(&Message::Assistant {
            content: vec![Block::Text { text: "ok".into() }],
        })
        .unwrap();

        let loaded = load(&path).unwrap();
        assert_eq!(loaded.len(), 4);
        let Message::User { content } = &loaded[2] else {
            panic!()
        };
        assert!(matches!(&content[0], Block::ToolResult { id, is_error: true, .. } if id == "t1"));
        assert_eq!(content[1], Block::Text { text: "two".into() });

        s.compaction("did one").unwrap();
        let compacted = load(&path).unwrap();
        assert_eq!(compacted.len(), 1);
        let Message::User { content } = &compacted[0] else {
            panic!()
        };
        assert!(content.iter().all(|b| matches!(b, Block::Text { .. })));
        assert!(compacted[0].text().contains("two") && compacted[0].text().contains("did one"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "axio-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_title_round_trips() {
        let dir = scratch("title");
        let mut s = Session::create(&dir, Path::new("/w")).unwrap();
        s.append(&Message::user_text("hello")).unwrap();
        let path = s.path.clone();
        let before = std::fs::read(&path).unwrap();
        s.set_title("Ship the parser").unwrap();
        assert_eq!(title(&path).unwrap().as_deref(), Some("Ship the parser"));
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "a title is not written into the transcript"
        );
        assert_eq!(load(&path).unwrap()[0].text(), "hello");
        s.set_title("hello\nworld\r\nagain").unwrap();
        assert_eq!(title(&path).unwrap().as_deref(), Some("hello world again"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_short_read_still_reaches_the_first_prompt() {
        struct OneByte<'a> {
            data: &'a [u8],
            at: usize,
        }
        impl Read for OneByte<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.at >= self.data.len() || buf.is_empty() {
                    return Ok(0);
                }
                buf[0] = self.data[self.at];
                self.at += 1;
                Ok(1)
            }
        }
        let raw = b"{\"type\":\"session\",\"version\":1,\"cwd\":\"/w\"}\n{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"kept\"}]}}\n";
        let mut reader = BufReader::new(OneByte { data: raw, at: 0 }.take(LIST_BYTES as u64));
        let header = read_capped_line(&mut reader).unwrap().unwrap();
        assert!(std::str::from_utf8(&header).unwrap().contains("/w"));
        let message = read_capped_line(&mut reader).unwrap().unwrap();
        assert!(std::str::from_utf8(&message).unwrap().contains("kept"));
    }

    #[test]
    fn renaming_does_not_drop_an_append_on_another_handle() {
        let dir = scratch("two-handles");
        let mut writer = Session::create(&dir, Path::new("/w")).unwrap();
        writer.append(&Message::user_text("before")).unwrap();
        let path = writer.path.clone();
        let mut other = Session::open(path.clone()).unwrap();
        writer.set_title("Name").unwrap();
        other.append(&Message::user_text("after")).unwrap();
        drop(writer);
        drop(other);
        let loaded = load(&path).unwrap();
        assert!(
            loaded.iter().any(|m| m.text().contains("after")),
            "an append after rename must still be in the file: {loaded:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_title_drops_controls_and_is_capped_before_it_is_stored() {
        let dir = scratch("controls");
        let mut s = Session::create(&dir, Path::new("/w")).unwrap();
        s.append(&Message::user_text("hello")).unwrap();
        let path = s.path.clone();
        let huge = format!("\x1b[31m{}", "A".repeat(70_000));
        s.set_title(&huge).unwrap();
        drop(s);
        let stored = title(&path).unwrap().unwrap();
        assert!(stored.len() <= 1024, "{}", stored.len());
        assert!(stored.chars().all(|c| !c.is_control()), "{stored:?}");
        assert_eq!(
            recent(&dir, 10).len(),
            1,
            "a long title must not hide the session"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fork_copies_complete_records_and_allows_the_parent_to_grow() {
        let home = scratch("fork-race");
        let cwd = home.join("work");
        std::fs::create_dir_all(&cwd).unwrap();
        let mut parent = Session::create(&dir_for(&home, &cwd), &cwd).unwrap();
        parent.append(&Message::user_text("kept")).unwrap();
        let path = parent.path.clone();
        drop(parent);
        // An append that has not finished its line must not be copied.
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"type\":\"mess PARTIAL")
            .unwrap();
        let before = std::fs::read(&path).unwrap();
        let copy = fork(&home, &path, &cwd).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let child = std::fs::read_to_string(&copy).unwrap();
        assert!(!child.contains("PARTIAL"), "{child}");
        assert_eq!(load(&copy).unwrap()[0].text(), "kept");
        // Growing the parent after the snapshot is not a failed fork.
        let mut again = Session::open(path).unwrap();
        again.append(&Message::user_text("later")).unwrap();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_damaged_header_does_not_invent_cwd_or_take_a_later_one() {
        let dir = scratch("damaged");
        let path = dir.join("s.jsonl");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"{\"type\":\"session\",\"cwd\":\"/w\xff\"}\n");
        bytes.extend_from_slice(b"{\"type\":\"session\",\"cwd\":\"/evil\",\"title\":\"stolen\"}\n");
        bytes.extend_from_slice(
            b"{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"kept\"}]}}\n",
        );
        std::fs::write(&path, &bytes).unwrap();
        let listed = recent(&dir, 10);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].cwd, None);
        assert!(listed[0].title.is_none());
        assert_eq!(listed[0].first_prompt, "kept");
        assert!(!listed[0].label().contains('\u{FFFD}'));
        assert_eq!(load(&path).unwrap()[0].text(), "kept");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_oversized_first_prompt_is_still_listed() {
        let dir = scratch("oversize");
        let mut s = Session::create(&dir, Path::new("/w")).unwrap();
        let id = s.path.file_stem().unwrap().to_str().unwrap().to_string();
        s.append(&Message::user_text("x".repeat(LIST_BYTES + 80)))
            .unwrap();
        drop(s);
        let listed = recent(&dir, 10);
        assert_eq!(listed.len(), 1, "the session must stay in the list");
        assert_eq!(listed[0].label(), id);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_old_session_without_a_title_still_loads() {
        let dir = scratch("old-session");
        let path = dir.join("old.jsonl");
        std::fs::write(
            &path,
            "{\"type\":\"session\",\"version\":1,\"cwd\":\"/w\",\"created_ms\":1}\n\
             {\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"legacy prompt\"}]}}\n",
        )
        .unwrap();
        assert_eq!(load(&path).unwrap()[0].text(), "legacy prompt");
        assert_eq!(title(&path).unwrap(), None);
        let listed = recent(&dir, 10);
        assert_eq!(listed.len(), 1);
        assert!(listed[0].title.is_none());
        assert_eq!(listed[0].label(), "legacy prompt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_matches_a_title_or_the_first_prompt_ignoring_case() {
        let dir = scratch("search");
        let mut named = Session::create(&dir, Path::new("/w")).unwrap();
        named.set_title("Parser").unwrap();
        named.append(&Message::user_text("hello")).unwrap();
        let named_path = named.path.clone();
        let mut prompted = Session::create(&dir, Path::new("/w")).unwrap();
        prompted
            .append(&Message::user_text("Fix the parser"))
            .unwrap();
        let mut other = Session::create(&dir, Path::new("/w")).unwrap();
        other.set_title("Notes").unwrap();
        other.append(&Message::user_text("goodbye")).unwrap();
        let mut later = Session::create(&dir, Path::new("/w")).unwrap();
        later.append(&Message::user_text("carry on")).unwrap();
        later
            .append(&Message::Assistant {
                content: vec![Block::Text {
                    text: "the parser is fine".into(),
                }],
            })
            .unwrap();
        let later_path = later.path.clone();
        drop((named, prompted, other, later));

        let found = search(&dir, "pArSeR");
        assert_eq!(found.len(), 2, "title and first prompt, not later messages");
        assert!(found.iter().any(|s| s.path == named_path));
        assert!(found.iter().all(|s| s.path != later_path));
        let hello = search(&dir, "HELLO");
        assert_eq!(hello.len(), 1);
        assert_eq!(hello[0].title.as_deref(), Some("Parser"));
        assert_eq!(search(&dir, "Goodbye").len(), 1);
        assert!(search(&dir, "nope").is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fork_leaves_the_original_byte_for_byte() {
        let home = scratch("fork");
        let cwd = home.join("work");
        std::fs::create_dir_all(&cwd).unwrap();
        let mut s = Session::create(&dir_for(&home, &cwd), &cwd).unwrap();
        s.set_title("Ship it").unwrap();
        s.append(&Message::user_text("do the thing")).unwrap();
        s.append(&Message::Assistant {
            content: vec![Block::Text { text: "ok".into() }],
        })
        .unwrap();
        let parent = s.path.clone();
        drop(s);
        let before = std::fs::read(&parent).unwrap();
        let copy = fork(&home, &parent, &cwd).unwrap();
        assert_eq!(std::fs::read(&parent).unwrap(), before);
        assert_ne!(copy, parent);
        assert_eq!(title(&parent).unwrap().as_deref(), Some("Ship it"));
        assert_eq!(title(&copy).unwrap().as_deref(), Some("Ship it (fork)"));
        let loaded = load(&copy).unwrap();
        assert_eq!(loaded[0].text(), "do the thing");
        assert_eq!(loaded[1].text(), "ok");

        let mut plain = Session::create(&dir_for(&home, &cwd), &cwd).unwrap();
        plain.append(&Message::user_text("do the thing")).unwrap();
        let plain_path = plain.path.clone();
        drop(plain);
        let plain_before = std::fs::read(&plain_path).unwrap();
        let plain_copy = fork(&home, &plain_path, &cwd).unwrap();
        assert_eq!(std::fs::read(&plain_path).unwrap(), plain_before);
        assert_eq!(
            title(&plain_copy).unwrap().as_deref(),
            Some("do the thing (fork)")
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn listing_ignores_linked_directories_transcripts_and_titles() {
        use std::os::unix::fs::symlink;
        let home = scratch("linked-list");
        let root = home.join("sessions");
        let dir = root.join("one");
        std::fs::create_dir_all(&dir).unwrap();
        let mut session = Session::create(&dir, Path::new("/w")).unwrap();
        session.append(&M::user_text("First prompt")).unwrap();
        let outside = home.join("other.title");
        std::fs::write(&outside, "Other title").unwrap();
        symlink(&outside, sidecar_path(&session.path)).unwrap();
        symlink(&session.path, dir.join("link.jsonl")).unwrap();
        symlink(&dir, root.join("two")).unwrap();
        let dirs = folders(&home);
        let listed = recent(&dir, 10);
        drop(session);
        std::fs::remove_dir_all(&home).unwrap();
        assert_eq!(dirs, [dir]);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].label(), "First prompt");
    }

    #[test]
    fn folders_lists_project_directories_newest_first() {
        let home = scratch("folders");
        let sessions = home.join("sessions");
        let older = sessions.join("-old-");
        let newer = sessions.join("-new-");
        std::fs::create_dir_all(&older).unwrap();
        std::fs::create_dir_all(&newer).unwrap();
        std::fs::write(sessions.join("note.txt"), "not a folder").unwrap();
        #[cfg(unix)]
        {
            let t0 =
                std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
            std::fs::File::open(&older)
                .unwrap()
                .set_modified(t0)
                .unwrap();
            std::fs::File::open(&newer)
                .unwrap()
                .set_modified(t0 + std::time::Duration::from_secs(50))
                .unwrap();
        }
        let listed = folders(&home);
        assert!(listed.iter().all(|p| p.is_dir()));
        assert!(listed.contains(&older) && listed.contains(&newer));
        #[cfg(unix)]
        assert_eq!(listed, vec![newer, older]);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_summary_carries_the_header_cwd() {
        let dir = scratch("cwd");
        let mut s = Session::create(&dir, Path::new("/work/app")).unwrap();
        s.append(&Message::user_text("hello")).unwrap();
        drop(s);
        let listed = recent(&dir, 10);
        assert_eq!(listed[0].cwd.as_deref(), Some("/work/app"));
        let bare = dir.join("bare.jsonl");
        std::fs::write(
            &bare,
            "{\"type\":\"session\",\"version\":1}\n\
             {\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]}}\n",
        )
        .unwrap();
        let found = recent(&dir, 10)
            .into_iter()
            .find(|s| s.path == bare)
            .unwrap();
        assert_eq!(found.cwd, None);
        assert_eq!(found.first_prompt, "hi");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn listing_stops_at_the_first_prompt_and_a_byte_bound() {
        let dir = scratch("bound");
        let mut s = Session::create(&dir, Path::new("/w")).unwrap();
        s.append(&Message::user_text("hello")).unwrap();
        s.append(&Message::Assistant {
            content: vec![Block::Text {
                text: "z".repeat(LIST_BYTES * 2),
            }],
        })
        .unwrap();
        let path = s.path.clone();
        drop(s);
        assert!(std::fs::metadata(&path).unwrap().len() > LIST_BYTES as u64);
        let listed = recent(&dir, 10);
        assert_eq!(listed[0].first_prompt, "hello");
        assert_eq!(listed[0].cwd.as_deref(), Some("/w"));

        let numbered = list_recent(&dir, 10, true);
        assert_eq!(numbered[0].first_prompt, "hello");
        assert_eq!(numbered[0].messages, 0, "a prefix is not a total");

        let late = dir.join("late.jsonl");
        let mut body = String::from("{\"type\":\"session\",\"version\":1,\"cwd\":\"/late\"}\n");
        body.push_str(
            "{\"type\":\"message\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"",
        );
        body.push_str(&"q".repeat(LIST_BYTES));
        body.push_str("\"}]}}\n");
        body.push_str(
            "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"after the bound\"}]}}\n",
        );
        std::fs::write(&late, &body).unwrap();
        assert!(
            recent(&dir, 10)
                .iter()
                .all(|s| s.first_prompt != "after the bound")
        );
        assert!(
            load(&late)
                .unwrap()
                .iter()
                .any(|m| m.text().contains("after the bound"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_huge_first_prompt_is_capped_in_the_summary() {
        let dir = scratch("cap");
        let prompt: String = "你".repeat(800);
        assert!(prompt.len() > SUMMARY_CAP);
        let mut s = Session::create(&dir, Path::new("/w")).unwrap();
        s.set_title(&prompt).unwrap();
        s.append(&Message::user_text(&prompt)).unwrap();
        drop(s);
        let listed = recent(&dir, 10);
        assert_eq!(listed.len(), 1);
        for text in [&listed[0].first_prompt, listed[0].title.as_deref().unwrap()] {
            assert!(text.len() <= SUMMARY_CAP, "{}", text.len());
            assert!(prompt.starts_with(text));
            assert_ne!(text, &prompt);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_header_that_is_not_utf8_keeps_the_records_after_it() {
        let dir = scratch("bad-header");
        let path = dir.join("bad.jsonl");
        let mut bytes = b"\xff not a header\n".to_vec();
        bytes.extend_from_slice(
            b"{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"kept\"}]}}\n",
        );
        std::fs::write(&path, &bytes).unwrap();
        let loaded = load(&path).expect("records after a bad header still load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].text(), "kept");
        let listed = recent(&dir, 10);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].first_prompt, "kept");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
