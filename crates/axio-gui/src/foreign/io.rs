//! Open a log without following a link, and stop at a byte or record cap.

use super::{Limits, Skipped};
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path};

pub(crate) struct Loaded {
    pub lines: Vec<String>,
    pub skipped: Skipped,
    pub capped: bool,
    /// The start of a line the byte cap cut off.
    pub partial: Option<String>,
    /// How many records were kept when the record cap stopped the read.
    pub records: Option<usize>,
}

/// Reads `path`, which must lie inside `root`, the folder the caller chose.
pub(crate) fn load(root: &Path, path: &Path, limits: Limits) -> Result<Loaded, String> {
    let mut file = open_under(root, path)?;
    let cap = usize::try_from(limits.max_bytes).unwrap_or(usize::MAX);
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    while buf.len() < cap {
        let room = (cap - buf.len()).min(chunk.len());
        let read = match file.read(&mut chunk[..room]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        buf.extend_from_slice(&chunk[..read]);
    }
    let extra = buf.len() >= cap && probe(&mut file);
    Ok(split_lines(&buf, limits.max_records, extra))
}

fn probe(file: &mut File) -> bool {
    let mut byte = [0u8; 1];
    match file.read(&mut byte) {
        Ok(0) => false,
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
            matches!(file.read(&mut byte), Ok(n) if n > 0)
        }
        Err(_) => false,
    }
}

fn split_lines(buf: &[u8], max_records: usize, extra: bool) -> Loaded {
    let mut lines = Vec::new();
    let mut skipped = Skipped::default();
    let mut capped = extra;
    let mut partial = None;
    let mut records = None;
    let mut taken = 0usize;
    let mut start = 0usize;
    for (i, byte) in buf.iter().enumerate() {
        if *byte != b'\n' {
            continue;
        }
        if taken == max_records {
            capped = true;
            records = Some(taken);
            return Loaded {
                lines,
                skipped,
                capped,
                partial,
                records,
            };
        }
        if take_line(&buf[start..i], &mut lines, &mut skipped) {
            taken += 1;
        }
        start = i + 1;
    }
    if start < buf.len() {
        if taken == max_records {
            capped = true;
            records = Some(taken);
        } else if extra {
            skipped.truncated += 1;
            capped = true;
            partial = Some(String::from_utf8_lossy(&buf[start..]).into_owned());
        } else {
            // A last line with no newline is still a whole record.
            take_line(&buf[start..], &mut lines, &mut skipped);
        }
    } else if extra {
        capped = true;
        if taken == max_records {
            records = Some(taken);
        }
    }
    Loaded {
        lines,
        skipped,
        capped,
        partial,
        records,
    }
}

/// `true` when the slice was a record (including one that was not valid text).
fn take_line(raw: &[u8], lines: &mut Vec<String>, skipped: &mut Skipped) -> bool {
    let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
    let Ok(text) = std::str::from_utf8(raw) else {
        skipped.malformed += 1;
        return true;
    };
    if text.trim().is_empty() {
        return false;
    }
    lines.push(text.trim().to_string());
    true
}

/// Opens a regular file inside `root` without following a link at any step.
/// `root` itself must not be a link; the folders above it are the caller's
/// choice (on macOS the temporary folder sits under one). Every component
/// below `root` is checked before the open and again after it, and on Unix
/// the opened file must be the one the path names, so a folder swapped for
/// a link during the open is caught.
pub(crate) fn open_under(root: &Path, path: &Path) -> Result<File, String> {
    check_root(root)?;
    let rel = path
        .strip_prefix(root)
        .map_err(|_| format!("{}: outside {}", path.display(), root.display()))?;
    check_below(root, rel, path)?;
    let file = open_regular(path)?;
    check_below(root, rel, path)?;
    same_file(&file, path)?;
    Ok(file)
}

pub(crate) fn check_root(root: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(root).map_err(|e| format!("{}: {e}", root.display()))?;
    if linked(&meta) {
        return Err(format!("{}: not following a link", root.display()));
    }
    if !meta.is_dir() {
        return Err(format!("{}: not a directory", root.display()));
    }
    Ok(())
}

/// Each folder between `root` and the file is a real folder, not a link.
fn check_below(root: &Path, rel: &Path, path: &Path) -> Result<(), String> {
    let mut parts = Vec::new();
    for component in rel.components() {
        match component {
            Component::Normal(part) => parts.push(part),
            Component::CurDir => {}
            _ => return Err(format!("{}: outside {}", path.display(), root.display())),
        }
    }
    let Some((_, folders)) = parts.split_last() else {
        return Err(format!("{}: not a regular file", path.display()));
    };
    let mut at = root.to_path_buf();
    for part in folders {
        at.push(part);
        let meta = std::fs::symlink_metadata(&at).map_err(|e| format!("{}: {e}", at.display()))?;
        if linked(&meta) {
            return Err(format!("{}: not following a link", at.display()));
        }
        if !meta.is_dir() {
            return Err(format!("{}: not a directory", at.display()));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn same_file(file: &File, path: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let opened = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let named = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if (opened.dev(), opened.ino()) != (named.dev(), named.ino()) {
        return Err(format!("{}: changed while opening", path.display()));
    }
    Ok(())
}

// Windows has no stable file identity in std; the reparse-point open and the
// second component check stand in for it.
#[cfg(not(unix))]
fn same_file(_: &File, _: &Path) -> Result<(), String> {
    Ok(())
}

fn open_regular(path: &Path) -> Result<File, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if linked(&meta) {
        return Err(format!("{}: not following a link", path.display()));
    }
    if !meta.is_file() {
        return Err(format!("{}: not a regular file", path.display()));
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NOFOLLOW | O_NONBLOCK. A swapped link fails; a swapped fifo does not block.
        #[cfg(target_os = "macos")]
        const FLAGS: i32 = 0x100 | 0x4;
        #[cfg(all(target_os = "linux", any(target_arch = "arm", target_arch = "aarch64")))]
        const FLAGS: i32 = 0x8000 | 0x800;
        #[cfg(all(
            target_os = "linux",
            not(any(target_arch = "arm", target_arch = "aarch64"))
        ))]
        const FLAGS: i32 = 0x20000 | 0x800;
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        const FLAGS: i32 = 0;
        options.custom_flags(FLAGS);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let opened = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if linked(&opened) {
        return Err(format!("{}: not following a link", path.display()));
    }
    if !opened.is_file() {
        return Err(format!("{}: not a regular file", path.display()));
    }
    Ok(file)
}

pub(crate) fn linked(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink() || reparse(meta)
}

#[cfg(windows)]
fn reparse(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn reparse(_: &std::fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::foreign::{Temp, link_dir, link_file};

    #[test]
    fn refuses_a_link_and_a_directory() {
        let tmp = Temp::new();
        let real = tmp.file("real.jsonl", "{}\n");
        let link = tmp.path.join("link.jsonl");
        link_file(&real, &link);
        let err = open_regular(&link).unwrap_err();
        assert!(err.contains("not following a link"), "{err}");
        let dangling = tmp.path.join("dangling.jsonl");
        link_file(&tmp.path.join("missing.jsonl"), &dangling);
        let err = open_regular(&dangling).unwrap_err();
        assert!(err.contains("not following a link"), "{err}");
        let err = open_regular(&tmp.path).unwrap_err();
        assert!(err.contains("not a regular file"), "{err}");
    }

    #[test]
    fn a_log_under_a_linked_folder_is_refused() {
        let tmp = Temp::new();
        tmp.file("real/sub/log.jsonl", "{}\n");
        link_dir(&tmp.path.join("real/sub"), &tmp.path.join("real/linked"));
        let root = tmp.path.join("real");
        let err = open_under(&root, &root.join("linked/log.jsonl")).unwrap_err();
        assert!(err.contains("not following a link"), "{err}");
        assert!(open_under(&root, &root.join("sub/log.jsonl")).is_ok());
        let err = open_under(&root, &root.join("sub/../sub/log.jsonl")).unwrap_err();
        assert!(err.contains("outside"), "{err}");
        let err = open_under(&root.join("sub"), &root.join("linked/log.jsonl")).unwrap_err();
        assert!(err.contains("outside"), "{err}");
        link_dir(&root, &tmp.path.join("root-link"));
        let link_root = tmp.path.join("root-link");
        let err = open_under(&link_root, &link_root.join("sub/log.jsonl")).unwrap_err();
        assert!(err.contains("not following a link"), "{err}");
    }

    #[test]
    fn a_hard_link_is_the_file() {
        let tmp = Temp::new();
        let real = tmp.file("real.jsonl", "{\"a\":1}\n");
        let hard = tmp.path.join("hard.jsonl");
        std::fs::hard_link(&real, &hard).unwrap();
        let loaded = load(&tmp.path, &hard, Limits::default()).unwrap();
        assert_eq!(loaded.lines, vec!["{\"a\":1}".to_string()]);
        assert!(!loaded.capped);
    }

    #[test]
    fn caps_cut_a_partial_line_and_later_records() {
        let tmp = Temp::new();
        let body = "aaaa\nbbbbbbbb\ncccc\n";
        let path = tmp.file("cap.jsonl", body);
        let loaded = load(
            &tmp.path,
            &path,
            Limits {
                max_bytes: 7,
                max_records: 10,
            },
        )
        .unwrap();
        assert_eq!(loaded.lines, vec!["aaaa".to_string()]);
        assert_eq!(loaded.skipped.truncated, 1);
        assert!(loaded.capped);

        let loaded = load(
            &tmp.path,
            &path,
            Limits {
                max_bytes: 100,
                max_records: 1,
            },
        )
        .unwrap();
        assert_eq!(loaded.lines, vec!["aaaa".to_string()]);
        assert_eq!(loaded.skipped.truncated, 0);
        assert!(loaded.capped);
    }

    #[test]
    fn invalid_text_is_malformed_and_blank_lines_are_not_records() {
        let tmp = Temp::new();
        let mut body = b"\n\n".to_vec();
        body.extend_from_slice(&[0xff, 0xfe]);
        body.push(b'\n');
        body.extend_from_slice(b"{\"ok\":true}\n");
        let path = tmp.path.join("bad.jsonl");
        std::fs::write(&path, body).unwrap();
        let loaded = load(&tmp.path, &path, Limits::default()).unwrap();
        assert_eq!(loaded.lines, vec!["{\"ok\":true}".to_string()]);
        assert_eq!(loaded.skipped.malformed, 1);
        assert!(!loaded.capped);
    }
}
