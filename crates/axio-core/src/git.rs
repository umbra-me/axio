//! The Git snapshot added to the first turn's system prompt.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const SECTION_BYTES: usize = 300;
const COMMAND_BYTES: usize = 256 * 1024;

#[cold]
pub(crate) fn summary(cwd: &Path, trusted: bool) -> Option<String> {
    let git = git_dir(cwd)?;
    let common = read_text(&git.join("commondir"), 4096)
        .map_or_else(|| git.clone(), |path| git.join(path.trim()));
    let (git, common) = (git.as_path(), common.as_path());
    let head = read_text(&git.join("HEAD"), 4096)?;
    let head = head.trim();
    let (label, tip, log) = if let Some(name) = head.strip_prefix("ref: ") {
        let label = name.strip_prefix("refs/heads/").unwrap_or(name);
        (label, ref_tip(git, common, name), name)
    } else {
        let tip = oid(head)?;
        (&tip[..7], Some(tip.to_owned()), "HEAD")
    };
    let label = crate::text::clean(label);
    if label.trim().is_empty() {
        return None;
    }
    let mut section = format!("\n\nGit: {}", label.trim());
    if trusted && let Some(output) = git_output(cwd, &["status", "--porcelain=v1", "-z"]) {
        let (modified, untracked) = dirty_counts(output.as_bytes());
        if modified == 0 && untracked == 0 {
            section.push_str(", clean");
        } else {
            use std::fmt::Write;
            let _ = write!(
                section,
                ", dirty, {modified} modified, {untracked} untracked"
            );
        }
    }
    if let Some(tip) = tip {
        let subjects = if trusted {
            git_output(cwd, &["log", "-3", "--format=%s", "--no-notes", &tip])
        } else {
            None
        };
        if let Some(subjects) = subjects {
            for subject in subjects.lines().take(3) {
                append_subject(&mut section, subject);
            }
        } else {
            reflog_subjects(git, common, log, &tip, &mut section);
        }
    }
    section.truncate(section.floor_char_boundary(SECTION_BYTES));
    Some(section)
}

fn append_subject(section: &mut String, subject: &str) {
    let subject = crate::text::clean(subject);
    let subject = subject.lines().next().unwrap_or("").trim();
    if !subject.is_empty() {
        section.push('\n');
        section.push_str(subject);
    }
}

fn git_dir(cwd: &Path) -> Option<PathBuf> {
    for dir in cwd.ancestors() {
        let path = dir.join(".git");
        if path.is_dir() {
            return Some(path);
        }
        if path.is_file() {
            let text = read_text(&path, 4096)?;
            let git = dir.join(text.trim().strip_prefix("gitdir:")?.trim());
            return git.is_dir().then_some(git);
        }
    }
    None
}

fn oid(text: &str) -> Option<&str> {
    (matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())).then_some(text)
}

fn ref_tip(git: &Path, common: &Path, name: &str) -> Option<String> {
    let mut name = name.to_owned();
    for _ in 0..6 {
        if !name.starts_with("refs/")
            || name
                .split('/')
                .any(|part| matches!(part, "" | "." | "..") || part.contains(['\\', ':']))
        {
            return None;
        }
        let text =
            read_text(&git.join(&name), 4096).or_else(|| read_text(&common.join(&name), 4096));
        if let Some(text) = text {
            let text = text.trim();
            if let Some(next) = text.strip_prefix("ref: ") {
                name = next.trim().to_owned();
                continue;
            }
            return oid(text).map(str::to_owned);
        }
        let packed = read_text(&common.join("packed-refs"), 8 * 1024 * 1024)?;
        return packed.lines().find_map(|line| {
            let (sha, reference) = line.split_once(' ')?;
            (reference == name).then(|| oid(sha).map(str::to_owned))?
        });
    }
    None
}

// Reflogs record local ref updates, so use only consecutive commit entries
// ending at the current tip. Fetches, resets and missing entries can shorten it.
#[inline(never)]
fn reflog_subjects(git: &Path, common: &Path, name: &str, tip: &str, section: &mut String) {
    let logs = common.join("logs");
    let paths = [logs.join(name), git.join("logs/HEAD"), logs.join("HEAD")];
    for path in paths {
        let Some(log) = read_log_tail(&path) else {
            continue;
        };
        let mut expected = tip;
        let mut count = 0;
        for line in log.lines().rev() {
            let Some((ids, action)) = line.split_once('\t') else {
                continue;
            };
            let mut ids = ids.split_whitespace();
            let (Some(old), Some(new)) = (ids.next(), ids.next()) else {
                continue;
            };
            if new != expected {
                continue;
            }
            let Some((kind, subject)) = action.split_once(": ") else {
                continue;
            };
            if kind == "commit" || kind.starts_with("commit (") {
                append_subject(section, subject);
                count += 1;
                if count == 3 || kind == "commit (amend)" {
                    break;
                }
                expected = old;
            }
        }
        if count != 0 {
            return;
        }
    }
}

#[inline(never)]
fn read_text(path: &Path, max: usize) -> Option<String> {
    if !path.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take((max + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= max).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

fn read_log_tail(path: &Path) -> Option<String> {
    let meta = path.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(
        meta.len().saturating_sub(COMMAND_BYTES as u64),
    ))
    .ok()?;
    let mut bytes = Vec::new();
    file.take(COMMAND_BYTES as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[inline(never)]
fn git_output(cwd: &Path, args: &[&str]) -> Option<String> {
    #[cfg(test)]
    crate::context::note_git_spawn();
    let mut cmd = Command::new("git");
    cmd.args(["--no-pager", "-c", "core.fsmonitor=false"])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
    #[cfg(test)]
    if args[0] == "status"
        && let Some(stub) = crate::context::take_status_command()
    {
        cmd = stub;
    }
    crate::tools::run_command(
        cmd,
        cwd,
        Duration::from_millis(300),
        &mut |_| false,
        &mut |_| {},
        Some(COMMAND_BYTES),
    )
    .ok()
}

fn dirty_counts(output: &[u8]) -> (usize, usize) {
    let mut modified = 0;
    let mut untracked = 0;
    let mut records = output.split(|&b| b == 0);
    while let Some([x, y, b' ', ..]) = records.next() {
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            records.next();
        }
        match (x, y) {
            (b'?', b'?') => untracked += 1,
            (b'!', b'!') => {}
            _ => modified += 1,
        }
    }
    (modified, untracked)
}
