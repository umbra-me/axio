//! A small JSON file written whole and atomically. A file that cannot be
//! read is moved aside, never overwritten, so nothing in it is lost.

use serde_json::Value;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Past this a file is not read, and a write is refused.
pub const MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Read {
    Missing,
    Found(Value),
    /// Unreadable; its bytes are now at `aside`.
    Corrupt {
        aside: PathBuf,
    },
    /// Unreadable, and it could not be moved: nothing may write over it.
    Stuck,
}

pub fn read(path: &Path) -> Read {
    match fs::metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Read::Missing,
        Ok(meta) if meta.len() > MAX_BYTES as u64 => return aside(path),
        _ => {}
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Read::Missing,
        Err(_) => return aside(path),
    };
    match serde_json::from_slice(&bytes) {
        Ok(value) => Read::Found(value),
        Err(_) => aside(path),
    }
}

/// Moves an unreadable file to the first free `<name>.corrupt[-n]` beside
/// it.
pub fn aside(path: &Path) -> Read {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    for n in 1..1000 {
        let suffix = if n == 1 {
            String::new()
        } else {
            format!("-{n}")
        };
        let to = path.with_file_name(format!("{name}.corrupt{suffix}"));
        if !to.exists() {
            return match fs::rename(path, &to) {
                Ok(()) => Read::Corrupt { aside: to },
                Err(_) => Read::Stuck,
            };
        }
    }
    Read::Stuck
}

/// Writes `value` to a temporary file beside `path`, then renames it over
/// `path`, so a crash leaves the old file or the new one, never half.
pub fn write(path: &Path, value: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > MAX_BYTES {
        return Err(io::Error::other("the composer file is over its size cap"));
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let written = fs::File::create(&temp).and_then(|mut file| {
        file.write_all(&bytes)?;
        file.sync_all()
    });
    let renamed = written.and_then(|()| fs::rename(&temp, path));
    if renamed.is_err() {
        let _ = fs::remove_file(&temp);
    }
    renamed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composer::attach::tests::Scratch;
    use serde_json::json;

    #[test]
    fn writes_whole_and_reads_back() {
        let scratch = Scratch::new("store");
        let path = scratch.0.join("gui/composer.json");
        assert_eq!(read(&path), Read::Missing);
        write(&path, &json!({"a": 1})).unwrap();
        write(&path, &json!({"a": 2})).unwrap();
        assert_eq!(read(&path), Read::Found(json!({"a": 2})));
        // No temporary file is left beside it.
        let names: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["composer.json"]);
    }

    #[test]
    fn a_corrupt_file_is_kept_aside_and_not_overwritten() {
        let scratch = Scratch::new("store");
        let path = scratch.file("composer.json", b"{not json");
        let Read::Corrupt { aside } = read(&path) else {
            panic!("read a corrupt file");
        };
        assert_eq!(fs::read(&aside).unwrap(), b"{not json");
        assert!(!path.exists());
        write(&path, &json!({"fresh": true})).unwrap();
        // A second bad file goes to a new place, beside the first.
        fs::write(&path, b"\xff\xfe").unwrap();
        let Read::Corrupt { aside: second } = read(&path) else {
            panic!("read a corrupt file");
        };
        assert_ne!(aside, second);
        assert_eq!(fs::read(&aside).unwrap(), b"{not json");
        assert_eq!(fs::read(&second).unwrap(), b"\xff\xfe");
    }

    #[cfg(unix)]
    #[test]
    fn a_corrupt_file_that_cannot_move_is_stuck() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::new("store");
        let dir = scratch.0.join("locked");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("composer.json");
        fs::write(&path, b"nope").unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        let got = read(&path);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(got, Read::Stuck);
        assert_eq!(fs::read(&path).unwrap(), b"nope");
    }

    #[test]
    fn an_oversized_file_is_kept_aside_and_an_oversized_write_refused() {
        let scratch = Scratch::new("store");
        let path = scratch.file("composer.json", &vec![b' '; MAX_BYTES + 1]);
        assert!(matches!(read(&path), Read::Corrupt { .. }));
        let big = Value::String("x".repeat(MAX_BYTES));
        assert!(write(&path, &big).is_err());
        assert!(!path.exists());
    }
}
