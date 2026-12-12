//! What Write and Edit changed, call by call: the records `/undo`, `/rewind`
//! and a front end's review read, the session lines that keep them, and the
//! one checked way core writes a file back. Only bytes and hashes cross this
//! API; hunks are a front end's concern, with `merge` for those without
//! their own.

use crate::crypto::sha256;
use serde_json::Value;
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub type Hash = [u8; 32];

/// A file's identity: its device or volume, and its number there.
pub type FileId = (u64, u64);

/// The most bytes of one file's old contents a session line keeps, and of
/// all of them in one session file. Past either, a line keeps only the hash;
/// the live session still has the bytes.
const FILE_BOUND: usize = 1 << 20;
const SESSION_BOUND: usize = 32 << 20;

/// What a path held before a call.
#[derive(Clone, Debug, PartialEq)]
pub enum Base {
    Absent,
    /// The bytes, so it can be put back.
    Kept(Hash, Arc<[u8]>),
    /// Only their hash: a later call of the same turn, or bytes the session
    /// file did not keep.
    Hashed(Hash),
}

/// One call that changed a file's bytes, or one write back of a turn.
#[derive(Clone, Debug, PartialEq)]
pub struct FileChange {
    /// The session's sequence number: the key, as call ids can repeat.
    pub n: u64,
    /// The index of the user message whose turn made it.
    pub at: usize,
    /// The provider's tool-call id, or `review:<n>` for a write back.
    pub call: String,
    pub path: PathBuf,
    pub before: Base,
    /// The SHA-256 the path had after it; `None`: absent.
    pub after: Option<Hash>,
    /// The file the path named after it.
    pub file: Option<FileId>,
    /// Written through an ACP client's buffers: that client owns its undo.
    pub remote: bool,
    /// For a write back: the turn it put back.
    pub of: Option<usize>,
}

/// A session's records and where its turns begin. The live agent and a
/// replayed session file drive it through the same methods, so a resumed
/// session holds what the live one did.
#[derive(Debug, Default, PartialEq)]
pub struct Log {
    pub changes: Vec<FileChange>,
    /// The index of the user message the latest turn answers.
    pub at: usize,
    next: u64,
    /// The latest turn's first record number.
    turn: u64,
    /// Records numbered below this predate the last compaction.
    floor: u64,
    /// Records numbered below this are in the session file.
    saved: u64,
    /// Bytes of old file contents the session file holds.
    kept: usize,
}

/// One path's records: what it held before the first, what the last left.
#[derive(Clone, Debug)]
pub(crate) struct Group {
    pub path: PathBuf,
    pub before: Base,
    pub expected: Option<Hash>,
    /// The file the last record left at the path.
    pub file: Option<FileId>,
    pub remote: bool,
    pub calls: Vec<String>,
}

/// Why a file was not written back.
#[derive(Clone, Debug, PartialEq)]
pub enum Refusal {
    /// It no longer holds what the turn left.
    Changed {
        expected: Option<Hash>,
        found: Option<Hash>,
    },
    Symlink,
    HardLinked,
    /// Another file is at the path now, even with the same bytes.
    Replaced,
    /// Only the hash of what it held was kept.
    NotKept,
    /// An editor wrote it through its buffers.
    Remote,
    /// The turn did not write or edit it.
    NotInTurn,
    Io(String),
}

/// Where a turn's file stands now against what the turn left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Now {
    Same,
    Changed,
    Gone,
    Symlink,
    /// Another file with the same bytes.
    Replaced,
}

/// A file one turn changed, for a front end's review.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnFile {
    pub path: PathBuf,
    /// The nearest folder with a `.git` folder or file.
    pub root: Option<PathBuf>,
    pub created: bool,
    /// What the file must hold for a write back.
    pub expected: Option<Hash>,
    pub now: Now,
    /// What it held before is kept, and it was written here.
    pub restorable: bool,
    pub calls: Vec<String>,
}

impl Base {
    /// What a path held, from its bytes (`None`: absent), keeping them or
    /// only their hash.
    fn of(old: Option<Vec<u8>>, keep: bool) -> Base {
        let Some(b) = old else {
            return Base::Absent;
        };
        let h = sha256(&b);
        if keep {
            Base::Kept(h, b.into())
        } else {
            Base::Hashed(h)
        }
    }

    fn hash(&self) -> Option<Hash> {
        match self {
            Base::Absent => None,
            Base::Kept(h, _) | Base::Hashed(h) => Some(*h),
        }
    }
}

impl Group {
    /// What the path held before the first record (`None`: absent).
    pub(crate) fn old(&self) -> Result<Option<&[u8]>, Refusal> {
        match &self.before {
            Base::Absent => Ok(None),
            Base::Kept(_, b) => Ok(Some(b)),
            Base::Hashed(_) => Err(Refusal::NotKept),
        }
    }

    /// What to write back: `None` removes the file.
    pub(crate) fn bytes(&self) -> Result<Option<&[u8]>, Refusal> {
        if self.remote {
            return Err(Refusal::Remote);
        }
        self.old()
    }

    /// The row a front end lists, with the disk as it is now.
    pub(crate) fn file(self) -> TurnFile {
        let now = match std::fs::symlink_metadata(&self.path) {
            Ok(m) if m.file_type().is_symlink() => Now::Symlink,
            _ => match std::fs::read(&self.path).ok().map(|b| sha256(&b)) {
                None if self.expected.is_some() => Now::Gone,
                h if h != self.expected => Now::Changed,
                Some(_) if identity(&self.path) != self.file => Now::Replaced,
                _ => Now::Same,
            },
        };
        TurnFile {
            root: (self.path.ancestors().skip(1))
                .find(|d| d.join(".git").exists())
                .map(Path::to_path_buf),
            created: self.before == Base::Absent,
            restorable: !self.remote && !matches!(self.before, Base::Hashed(_)),
            expected: self.expected,
            now,
            calls: self.calls,
            path: self.path,
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Refusal::Changed { .. } => "changed since the turn",
            Refusal::Symlink => "is a symbolic link",
            Refusal::HardLinked => "has other hard links",
            Refusal::Replaced => "was replaced by another file since the turn",
            Refusal::NotKept => "cannot be put back: only its hash was kept",
            Refusal::Remote => "was written through the editor; undo it there",
            Refusal::NotInTurn => "was not changed by that turn",
            Refusal::Io(e) => return write!(f, "failed: {e}"),
        })
    }
}

impl Log {
    /// A turn begins at message `at`.
    pub(crate) fn prompt(&mut self, at: usize) {
        self.at = at;
        self.turn = self.next;
    }

    pub(crate) fn push(&mut self, mut c: FileChange) {
        c.n = self.next;
        self.next += 1;
        self.changes.push(c);
    }

    /// A call of the latest turn wrote or edited `path`, which held `old`.
    /// It is recorded when the bytes changed, or when an editor's buffer
    /// took it; the turn's first record of a path keeps the old bytes.
    pub(crate) fn record(&mut self, call: &str, path: PathBuf, old: Option<Vec<u8>>, remote: bool) {
        let first = !self
            .changes
            .iter()
            .any(|c| c.n >= self.turn && c.path == path);
        let before = Base::of(old, first);
        let after = std::fs::read(&path).ok().map(|b| sha256(&b));
        if remote || before.hash() != after {
            self.push(FileChange {
                n: 0,
                at: self.at,
                call: call.into(),
                file: identity(&path),
                path,
                before,
                after,
                remote,
                of: None,
            });
        }
    }

    /// A write back of turn `of`, made after message `at`. It keeps what it
    /// replaced, so a rewind past it puts that back.
    pub(crate) fn review(
        &mut self,
        of: usize,
        at: usize,
        path: &Path,
        old: Option<Vec<u8>>,
        bytes: Option<&[u8]>,
    ) {
        let call = format!("review:{}", self.next);
        self.push(FileChange {
            n: 0,
            at,
            call,
            path: path.into(),
            before: Base::of(old, true),
            after: bytes.map(sha256),
            file: identity(path),
            remote: false,
            of: Some(of),
        });
    }

    /// The conversation goes back to message `keep`. With `files` the
    /// records since are gone, as their files were put back; without, they
    /// count as made just before it, so a deeper rewind still has them.
    pub(crate) fn rewind(&mut self, keep: usize, files: bool) {
        let floor = self.floor;
        self.retain(&mut |c| {
            let later = c.at >= keep;
            c.at = c.at.min(keep);
            c.n >= floor && !(later && files)
        });
        self.turn = self.next;
    }

    /// Message indexes start again after a compaction: only the latest
    /// turn's records stay, for /undo, and rewind and review stop at it.
    pub(crate) fn compact(&mut self) {
        let turn = self.turn;
        self.retain(&mut |c| c.n >= turn);
        self.floor = self.next;
    }

    /// The records `keep` takes, which it may relabel. One copy for rewind
    /// and compact: each of their own took about 400 bytes.
    #[inline(never)]
    fn retain(&mut self, keep: &mut dyn FnMut(&mut FileChange) -> bool) {
        self.changes.retain_mut(keep);
    }

    /// Each path's records among those `pick` takes, first touched first.
    fn groups(&self, pick: &dyn Fn(&FileChange) -> bool) -> Vec<Group> {
        let mut out: Vec<Group> = Vec::new();
        for c in self.changes.iter().filter(|c| pick(c)) {
            match out.iter_mut().find(|g| g.path == c.path) {
                Some(g) => {
                    g.expected = c.after;
                    g.file = c.file;
                    g.remote |= c.remote;
                    g.calls.push(c.call.clone());
                }
                None => out.push(Group {
                    path: c.path.clone(),
                    before: c.before.clone(),
                    expected: c.after,
                    file: c.file,
                    remote: c.remote,
                    calls: vec![c.call.clone()],
                }),
            }
        }
        out
    }

    /// The latest turn's files with its write backs: what /undo puts back.
    pub(crate) fn latest(&self) -> Vec<Group> {
        self.groups(&|c| c.n >= self.turn && c.of.is_none_or(|of| of == self.at))
    }

    /// Turn `at`'s files with its write backs.
    pub(crate) fn turn(&self, at: usize) -> Vec<Group> {
        self.groups(&|c| c.n >= self.floor && c.of.unwrap_or(c.at) == at)
    }

    /// Every file changed since message `at`, as a rewind there puts back.
    pub(crate) fn since(&self, at: usize) -> Vec<Group> {
        self.groups(&|c| c.n >= self.floor && c.at >= at)
    }

    /// Session lines, one per line of the text, for the records not
    /// written yet; with `want` false they are only marked written.
    pub(crate) fn unsaved(&mut self, want: bool) -> String {
        let saved = std::mem::replace(&mut self.saved, self.next);
        let mut lines = String::new();
        for c in self.changes.iter().filter(|c| want && c.n >= saved) {
            if !lines.is_empty() {
                lines.push('\n');
            }
            lines += &line(c, &mut self.kept);
        }
        lines
    }

    /// Replays a session's `change` line.
    pub(crate) fn load(&mut self, v: &Value) {
        let (Some(n), Some(at), Some(path)) =
            (v["n"].as_u64(), v["at"].as_u64(), v["path"].as_str())
        else {
            return;
        };
        let before = match (hash_of(&v["before"]), v["before"]["text"].as_str()) {
            (None, _) => Base::Absent,
            (Some(h), Some(text)) => {
                self.kept += text.len();
                // Only bytes that still hash to the record are put back.
                if sha256(text.as_bytes()) == h {
                    Base::Kept(h, text.as_bytes().into())
                } else {
                    Base::Hashed(h)
                }
            }
            (Some(h), None) => Base::Hashed(h),
        };
        self.changes.push(FileChange {
            n,
            at: at as usize,
            call: v["call"].as_str().unwrap_or_default().into(),
            path: path.into(),
            before,
            after: hash_of(&v["after"]),
            file: (v["file"].as_array())
                .and_then(|f| Some((f.first()?.as_u64()?, f.get(1)?.as_u64()?))),
            remote: v["remote"] == true,
            of: v["of"].as_u64().map(|o| o as usize),
        });
        self.next = n + 1;
    }

    /// A replayed session file holds every record.
    pub(crate) fn loaded(&mut self) {
        self.saved = self.next;
    }
}

/// A record's `{"sha256": hex}` as a hash. Kept out of line: replay is
/// built at opt-level 3, which would copy the loop into each use.
#[inline(never)]
fn hash_of(v: &Value) -> Option<Hash> {
    let s = v["sha256"].as_str()?.as_bytes();
    let mut h = [0; 32];
    (s.len() == 64).then_some(())?;
    for (b, [hi, lo]) in h.iter_mut().zip(s.as_chunks::<2>().0) {
        let digit = |c: &u8| char::from(*c).to_digit(16);
        *b = (digit(hi)? * 16 + digit(lo)?) as u8;
    }
    Some(h)
}

/// A record as a session line. The old bytes go in while the bounds allow,
/// counted in `kept`; otherwise the line says why only the hash is there.
/// It is written out by hand: a `serde_json` map cost about 1 KB more code.
fn line(c: &FileChange, kept: &mut usize) -> String {
    let hash = |h: &Hash| format!(r#"{{"sha256":"{}"}}"#, crate::crypto::hex(h));
    let before = match &c.before {
        Base::Absent => "null".into(),
        Base::Hashed(h) => hash(h),
        Base::Kept(h, bytes) => {
            let (key, value) = match std::str::from_utf8(bytes) {
                Err(_) => ("not_kept", "not UTF-8"),
                Ok(_) if bytes.len() > FILE_BOUND => ("not_kept", "over 1 MiB"),
                Ok(_) if *kept + bytes.len() > SESSION_BOUND => {
                    ("not_kept", "over 32 MiB in this session")
                }
                Ok(text) => {
                    *kept += text.len();
                    ("text", text)
                }
            };
            let h = crate::crypto::hex(h);
            format!(r#"{{"sha256":"{h}","{key}":{}}}"#, Value::from(value))
        }
    };
    let of = c.of.map_or(String::new(), |of| format!(r#","of":{of}"#));
    format!(
        r#"{{"type":"change","n":{},"at":{},"call":{},"path":{},"before":{before},"after":{},"file":{},"remote":{}{of}}}"#,
        c.n,
        c.at,
        Value::from(c.call.as_str()),
        Value::from(c.path.display().to_string()),
        c.after.as_ref().map_or("null".into(), hash),
        c.file.map_or("null".into(), |(d, i)| format!("[{d},{i}]")),
        c.remote,
    )
}

/// A file's identity, and its link count.
type Id = (u64, u64, u64);

/// The file `path` names now, if any.
fn identity(path: &Path) -> Option<FileId> {
    let i = File::open(path).and_then(|f| id(&f)).ok()?;
    Some((i.0, i.1))
}

/// The one way core writes a file back: `bytes` replace `path` (`None`
/// removes it) only while it is still the file a record left, `file`,
/// holding `expected`. The bytes go to a temporary file in the same folder,
/// with the old file's permissions but not its owner or group, and a rename
/// puts it in place, so a failure leaves the old file whole. Symbolic links,
/// hard-linked and read-only files are refused. With `write` false it only
/// checks. `Ok(None)`: the path already holds `bytes`; otherwise what it
/// held (`None`: nothing).
///
/// The identity and hash are checked again just before the rename, but
/// not atomically with it: a process of the same user that writes the file
/// in that window, a few system calls wide, is written over. Nothing is
/// flushed to disk, as Write and Edit do not flush either: on macOS a flush
/// is F_FULLFSYNC, which stalled /undo for over a second on a busy disk.
pub(crate) fn replace(
    path: &Path,
    expected: Option<Hash>,
    file: Option<FileId>,
    bytes: Option<&[u8]>,
    write: bool,
) -> Result<Option<Option<Vec<u8>>>, Refusal> {
    if is_link(path) {
        return Err(Refusal::Symlink);
    }
    // The bytes hashed are read through the handle whose identity is
    // checked, so they are the file the path itself names.
    let mut open = match File::open(path) {
        Ok(f) => Some((id(&f).map_err(io)?, f)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(io(e)),
    };
    let old = match &mut open {
        Some((id, _)) if id.2 > 1 => return Err(Refusal::HardLinked),
        Some((id, _)) if !same(path, *id) => return Err(Refusal::Symlink),
        Some((_, f)) => Some(contents(f).map_err(io)?),
        None => None,
    };
    let found = old.as_deref().map(sha256);
    if found == bytes.map(sha256) {
        return Ok(None);
    }
    if found != expected {
        return Err(Refusal::Changed { expected, found });
    }
    if let Some((id, f)) = &open {
        if file != Some((id.0, id.1)) {
            return Err(Refusal::Replaced);
        }
        if f.metadata().map_err(io)?.permissions().readonly() {
            return Err(io(std::io::ErrorKind::PermissionDenied.into()));
        }
    }
    if !write {
        return Ok(Some(old));
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    match bytes {
        Some(b) => {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let tmp = dir.join(format!(".{name}.axio-{}-{n}.tmp", std::process::id()));
            let done = swap(&tmp, path, b, open, expected);
            if done.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            done?;
        }
        None => {
            recheck(path, open, expected)?;
            std::fs::remove_file(path).map_err(io)?;
        }
    }
    Ok(Some(old))
}

/// Out of line: at opt-level 3 its uses took copies of the formatting.
#[inline(never)]
fn io(e: std::io::Error) -> Refusal {
    Refusal::Io(e.to_string())
}

fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// The rest of `f`. A plain loop: `read_to_end` on a file handle brings
/// about 1 KB of code the binary otherwise does without.
fn contents(f: &mut File) -> std::io::Result<Vec<u8>> {
    let (mut b, mut n) = (vec![0; 16 << 10], 0);
    loop {
        if n == b.len() {
            b.resize(2 * n, 0);
        }
        match f.read(&mut b[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    b.truncate(n);
    Ok(b)
}

/// A new temporary file, readable by this user only until the old file's
/// permissions are copied onto it.
fn temp(path: &Path) -> std::io::Result<File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)
}

/// Writes `bytes` beside `path` in `tmp`, then renames it over `path`.
fn swap(
    tmp: &Path,
    path: &Path,
    bytes: &[u8],
    open: Option<(Id, File)>,
    expected: Option<Hash>,
) -> Result<(), Refusal> {
    let mut t = temp(tmp).map_err(io)?;
    t.write_all(bytes).map_err(io)?;
    if let Some((_, f)) = &open {
        t.set_permissions(f.metadata().map_err(io)?.permissions())
            .map_err(io)?;
    }
    drop(t);
    recheck(path, open, expected)?;
    std::fs::rename(tmp, path).map_err(io)
}

/// Just before the swap: the path still names the file read, and it still
/// hashes to `expected`, so an editor's save since is not written over. The
/// handle closes here, as Windows will not replace a file held open.
fn recheck(path: &Path, open: Option<(Id, File)>, expected: Option<Hash>) -> Result<(), Refusal> {
    if is_link(path) {
        return Err(Refusal::Symlink);
    }
    let found = match open {
        Some((id, _)) if !same(path, id) => return Err(Refusal::Replaced),
        Some((_, mut f)) => (f.seek(std::io::SeekFrom::Start(0)).ok())
            .and_then(|_| contents(&mut f).ok())
            .map(|b| sha256(&b)),
        None => std::fs::read(path).ok().map(|b| sha256(&b)),
    };
    if found == expected {
        Ok(())
    } else {
        Err(Refusal::Changed { expected, found })
    }
}

#[cfg(unix)]
fn id(f: &File) -> std::io::Result<Id> {
    use std::os::unix::fs::MetadataExt;
    let m = f.metadata()?;
    Ok((m.dev(), m.ino(), m.nlink()))
}

/// Whether `path` itself, not a link on it, is the file `id` names.
#[cfg(unix)]
fn same(path: &Path, id: Id) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path).is_ok_and(|m| (m.dev(), m.ino()) == (id.0, id.1))
}

#[cfg(windows)]
fn id(f: &File) -> std::io::Result<Id> {
    use std::os::windows::io::{AsRawHandle, RawHandle};
    /// BY_HANDLE_FILE_INFORMATION; std has no stable link count on Windows.
    #[repr(C)]
    #[derive(Default)]
    struct Info {
        attributes: u32,
        times: [u32; 6],
        volume: u32,
        size: [u32; 2],
        links: u32,
        index_high: u32,
        index_low: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(file: RawHandle, info: *mut Info) -> i32;
    }
    let mut i = Info::default();
    // SAFETY: the handle is open for the call, and `i` is the structure it fills.
    if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut i) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let index = (u64::from(i.index_high) << 32) | u64::from(i.index_low);
    Ok((i.volume.into(), index, i.links.into()))
}

#[cfg(windows)]
fn same(path: &Path, id: Id) -> bool {
    !is_link(path)
        && File::open(path)
            .and_then(|f| self::id(&f))
            .is_ok_and(|j| (j.0, j.1) == (id.0, id.1))
}

#[cfg(not(any(unix, windows)))]
fn id(_: &File) -> std::io::Result<Id> {
    Ok((0, 0, 1))
}

#[cfg(not(any(unix, windows)))]
fn same(path: &Path, _: Id) -> bool {
    !is_link(path)
}

/// `after` with the hunks `keep` marks `false` put back as `before` had
/// them. Hunks are a line diff's changes grouped as a unified diff groups
/// them with three lines of context: changes at most six unchanged lines
/// apart are one. A line's ending is part of it, and a file with a NUL byte
/// is one hunk. `None` when `keep` has not one entry per hunk.
pub fn merge(before: &str, after: &str, keep: &[bool]) -> Option<String> {
    use crate::text::turn::{Op, line_diff};
    if before == after {
        return keep.is_empty().then(|| after.to_string());
    }
    if before.contains('\0') || after.contains('\0') {
        return match keep {
            [k] => Some(if *k { after } else { before }.to_string()),
            _ => None,
        };
    }
    let a: Vec<&str> = before.split_inclusive('\n').collect();
    let b: Vec<&str> = after.split_inclusive('\n').collect();
    let mut out = String::new();
    // Unchanged lines since the last change; a hunk starts past six.
    let (mut hunks, mut gap) = (0, usize::MAX);
    for op in line_diff(&a, &b) {
        let (line, added) = match op {
            Op::Same(j) => {
                gap = gap.saturating_add(1);
                out.push_str(b[j]);
                continue;
            }
            Op::Del(i) => (a[i], false),
            Op::Add(j) => (b[j], true),
        };
        if gap > 6 {
            hunks += 1;
        }
        gap = 0;
        if *keep.get(hunks - 1)? == added {
            out.push_str(line);
        }
    }
    (hunks == keep.len()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("axio-changes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn leftovers(d: &Path) -> Vec<String> {
        std::fs::read_dir(d)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect()
    }

    /// The shared fixtures in `tests/fixtures/hunks`: the desktop's diff
    /// model runs the same cases.
    #[test]
    fn merge_keeps_chosen_hunks() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hunks");
        let mut cases: Vec<PathBuf> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        cases.sort();
        assert!(cases.len() >= 8, "{} cases", cases.len());
        for case in cases {
            let read = |f: &str| String::from_utf8(std::fs::read(case.join(f)).unwrap()).unwrap();
            let keep: Vec<bool> = read("keep")
                .chars()
                .filter(|c| !c.is_whitespace())
                .map(|c| c == '1')
                .collect();
            assert_eq!(
                merge(&read("before"), &read("after"), &keep).as_deref(),
                Some(read("expected").as_str()),
                "{}",
                case.display()
            );
        }
    }

    #[test]
    fn merge_needs_one_choice_per_hunk() {
        assert_eq!(merge("a\nb\n", "a\nc\n", &[]), None);
        assert_eq!(merge("a\nb\n", "a\nc\n", &[true, false]), None);
        assert_eq!(merge("same\n", "same\n", &[]).as_deref(), Some("same\n"));
    }

    #[cfg(unix)]
    #[test]
    fn replace_is_atomic_and_keeps_mode() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("atomic");
        let f = d.join("a.sh");
        std::fs::write(&f, "new").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o750)).unwrap();
        let old = replace(&f, Some(sha256(b"new")), identity(&f), Some(b"old"), true).unwrap();
        assert_eq!(old, Some(Some(b"new".to_vec())), "what it replaced");
        assert_eq!(std::fs::read(&f).unwrap(), b"old");
        let mode = std::fs::metadata(&f).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o750, "the mode is kept");
        assert!(leftovers(&d).is_empty(), "no temporary file after success");
        // A failure before the rename leaves the file as it was and no
        // temporary file: here the folder refuses the new file.
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o555)).unwrap();
        let failed = replace(&f, Some(sha256(b"old")), identity(&f), Some(b"other"), true);
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(failed, Err(Refusal::Io(_))), "{failed:?}");
        assert_eq!(std::fs::read(&f).unwrap(), b"old");
        assert!(leftovers(&d).is_empty(), "no temporary file after failure");
        std::fs::remove_dir_all(d).unwrap();
    }

    /// The new bytes are never readable by others before the old file's
    /// permissions are copied onto them.
    #[cfg(unix)]
    #[test]
    fn temporary_files_start_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("private-temp");
        let t = d.join(".a.tmp");
        drop(temp(&t).unwrap());
        let mode = std::fs::metadata(&t).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(
            temp(&t).is_err(),
            "never opens a file that is already there"
        );
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Just before the rename, the file read is read again through its
    /// handle: an edit that landed since is not written over.
    #[test]
    fn the_hash_is_checked_again_just_before_the_rename() {
        let d = dir("recheck");
        let f = d.join("a.txt");
        let opened = |f: &Path| {
            let file = File::open(f).unwrap();
            Some((id(&file).unwrap(), file))
        };
        std::fs::write(&f, "one").unwrap();
        let open = opened(&f);
        assert_eq!(recheck(&f, open, Some(sha256(b"one"))), Ok(()));
        // Written in place after the first read.
        let open = opened(&f);
        std::fs::write(&f, "two").unwrap();
        assert_eq!(
            recheck(&f, open, Some(sha256(b"one"))),
            Err(Refusal::Changed {
                expected: Some(sha256(b"one")),
                found: Some(sha256(b"two"))
            })
        );
        // Replaced by a new file, as editors save, even with the same bytes.
        std::fs::write(&f, "one").unwrap();
        let open = opened(&f);
        std::fs::write(d.join("b.txt"), "one").unwrap();
        // Windows may refuse to replace a file this process holds open.
        match std::fs::rename(d.join("b.txt"), &f) {
            Ok(()) => assert_eq!(
                recheck(&f, open, Some(sha256(b"one"))),
                Err(Refusal::Replaced)
            ),
            Err(e) => eprintln!("no rename over an open file here: {e}"),
        }
        // Removed, or appeared where nothing was.
        std::fs::remove_file(&f).unwrap();
        assert!(recheck(&f, None, None).is_ok());
        std::fs::write(&f, "new").unwrap();
        assert!(matches!(
            recheck(&f, None, None),
            Err(Refusal::Changed { .. })
        ));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn replace_reads_a_file_longer_than_one_read() {
        let d = dir("long");
        let f = d.join("a.bin");
        let old: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&f, &old).unwrap();
        let r = replace(&f, Some(sha256(&old)), identity(&f), Some(b"new"), true);
        assert_eq!(r, Ok(Some(Some(old))));
        assert_eq!(std::fs::read(&f).unwrap(), b"new");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn replace_writes_nothing_unless_the_file_holds_what_was_expected() {
        let d = dir("expected");
        let f = d.join("a.txt");
        std::fs::write(&f, "theirs").unwrap();
        let id = identity(&f);
        let r = replace(&f, Some(sha256(b"mine")), id, Some(b"old"), true);
        assert_eq!(
            r,
            Err(Refusal::Changed {
                expected: Some(sha256(b"mine")),
                found: Some(sha256(b"theirs"))
            })
        );
        assert_eq!(std::fs::read(&f).unwrap(), b"theirs");
        // Already what was asked for: nothing to do, and no error.
        assert_eq!(replace(&f, None, None, Some(b"theirs"), true), Ok(None));
        // The same bytes in another file than the record's.
        assert_eq!(
            replace(&f, Some(sha256(b"theirs")), Some((0, 0)), None, true),
            Err(Refusal::Replaced)
        );
        // A check alone writes nothing.
        assert_eq!(
            replace(&f, Some(sha256(b"theirs")), id, None, false),
            Ok(Some(Some(b"theirs".to_vec())))
        );
        assert!(f.exists());
        assert_eq!(
            replace(&f, Some(sha256(b"theirs")), id, None, true),
            Ok(Some(Some(b"theirs".to_vec())))
        );
        assert!(!f.exists(), "None removes it");
        assert!(leftovers(&d).is_empty());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn replace_refuses_symlinks_and_hard_links() {
        let d = dir("links");
        let f = d.join("real.txt");
        std::fs::write(&f, "x").unwrap();
        let hard = d.join("hard.txt");
        std::fs::hard_link(&f, &hard).unwrap();
        assert_eq!(
            replace(&hard, Some(sha256(b"x")), identity(&f), Some(b"y"), true),
            Err(Refusal::HardLinked)
        );
        std::fs::remove_file(&hard).unwrap();
        let link = d.join("link.txt");
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&f, &link);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&f, &link);
        // Windows makes symbolic links only with developer mode or as an
        // administrator.
        if made.is_ok() {
            assert_eq!(
                replace(&link, Some(sha256(b"x")), identity(&f), Some(b"y"), true),
                Err(Refusal::Symlink)
            );
            assert_eq!(
                replace(&link, Some(sha256(b"x")), identity(&f), None, true),
                Err(Refusal::Symlink)
            );
        } else {
            eprintln!("no symbolic link here: {made:?}");
        }
        assert_eq!(std::fs::read(&f).unwrap(), b"x", "the target is untouched");
        assert!(leftovers(&d).is_empty());
        std::fs::remove_dir_all(d).unwrap();
    }

    fn change(at: usize, path: &str, before: Base, after: &[u8]) -> FileChange {
        FileChange {
            n: 0,
            at,
            call: "c".into(),
            path: path.into(),
            before,
            after: Some(sha256(after)),
            file: None,
            remote: false,
            of: None,
        }
    }

    #[test]
    fn session_lines_keep_old_bytes_within_the_bounds() {
        let mut log = Log::default();
        log.prompt(0);
        let small: Arc<[u8]> = Arc::from(&b"old"[..]);
        let big: Arc<[u8]> = vec![b'a'; FILE_BOUND + 1].into();
        let binary: Arc<[u8]> = Arc::from(&b"\xff\xfe"[..]);
        for (path, bytes) in [("/s", &small), ("/b", &big), ("/x", &binary)] {
            log.push(change(
                0,
                path,
                Base::Kept(sha256(bytes), bytes.clone()),
                b"new",
            ));
        }
        let parse = |lines: String| -> Vec<Value> {
            (lines.lines())
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        };
        let lines = parse(log.unsaved(true));
        assert_eq!(lines[0]["before"]["text"], "old");
        assert_eq!(lines[0]["before"]["sha256"].as_str().unwrap().len(), 64);
        assert!(lines[1]["before"]["text"].is_null());
        assert_eq!(lines[1]["before"]["not_kept"], "over 1 MiB");
        assert_eq!(lines[2]["before"]["not_kept"], "not UTF-8");
        assert!(log.unsaved(true).is_empty(), "each line is written once");
        // Past 32 MiB in the session file, only hashes.
        log.kept = SESSION_BOUND - 2;
        log.push(change(
            0,
            "/t",
            Base::Kept(sha256(&small), small.clone()),
            b"new",
        ));
        let lines = parse(log.unsaved(true));
        assert_eq!(
            lines[0]["before"]["not_kept"],
            "over 32 MiB in this session"
        );
        // Read back, a record without its bytes keeps only the hash.
        let mut back = Log::default();
        back.load(&lines[0]);
        assert_eq!(back.changes[0].before, Base::Hashed(sha256(b"old")));
    }

    // The rules below run whole turns: a scripted model makes Write and
    // Edit calls, as the recorded-SSE tests do, and no model is called.

    use crate::agent::Agent;
    use crate::front_end::{Event, FrontEnd, ToolReply};
    use crate::message::{Block, Message};
    use crate::provider::{Model, Reply, Stop, Usage};
    use serde_json::json;

    struct Quiet;
    impl FrontEnd for Quiet {
        fn event(&mut self, _: Event<'_>) {}
    }

    /// An agent in `cwd` whose model makes the calls `script` names for a
    /// prompt's text, one round, then answers.
    fn scripted(
        cwd: &Path,
        script: impl Fn(&str) -> Vec<(&'static str, Value)> + Send + Sync + 'static,
    ) -> Agent {
        let mut a = Agent::new(Model::parse("claude-test"), cwd.to_path_buf(), "sys".into());
        a.set_complete(move |req, _| {
            let last = req.messages.last().unwrap();
            let answered = matches!(last, Message::User { content }
                if content.iter().any(|b| matches!(b, Block::ToolResult { .. })));
            let (content, stop) = if answered {
                (vec![Block::Text { text: "ok".into() }], Stop::EndTurn)
            } else {
                let calls = script(&last.text())
                    .into_iter()
                    .enumerate()
                    .map(|(i, (name, input))| Block::ToolCall {
                        id: format!("call{}", i + 1),
                        name: name.into(),
                        input,
                    })
                    .collect();
                (calls, Stop::ToolUse)
            };
            Ok(Reply {
                content,
                stop,
                usage: Usage::default(),
            })
        });
        a
    }

    fn write(path: &Path, content: &str) -> (&'static str, Value) {
        (
            "Write",
            json!({"file_path": path.display().to_string(), "content": content}),
        )
    }

    fn edit(path: &Path, old: &str, new: &str) -> (&'static str, Value) {
        let p = path.display().to_string();
        (
            "Edit",
            json!({"file_path": p, "old_string": old, "new_string": new}),
        )
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    /// The index of the user message the latest prompt is in.
    fn last_turn(a: &Agent) -> usize {
        a.prompts().last().unwrap().0
    }

    #[test]
    fn each_write_and_edit_records_call_id_and_hashes() {
        let d = dir("records");
        let f = d.join("a.txt");
        std::fs::write(&f, "one\n").unwrap();
        let g = f.clone();
        let mut a = scripted(&d, move |_| {
            vec![
                edit(&g, "one", "two"),
                edit(&g, "two", "three"),
                // Fails: changes nothing, so no record.
                edit(&g, "absent", "x"),
            ]
        });
        a.prompt("go", &mut Quiet).unwrap();
        let log = a.changes.lock().unwrap();
        assert_eq!(log.changes.len(), 2, "{:?}", log.changes);
        let (c1, c2) = (&log.changes[0], &log.changes[1]);
        assert_eq!((c1.call.as_str(), c2.call.as_str()), ("call1", "call2"));
        assert_eq!((c1.at, c2.at), (0, 0));
        assert!(c1.n < c2.n);
        assert_eq!(
            c1.before,
            Base::Kept(sha256(b"one\n"), Arc::from(&b"one\n"[..]))
        );
        assert_eq!(c1.after, Some(sha256(b"two\n")));
        assert_eq!(
            c2.before,
            Base::Hashed(sha256(b"two\n")),
            "only the turn's first touch keeps bytes"
        );
        assert_eq!(c2.after, Some(sha256(&std::fs::read(&f).unwrap())));
        drop(log);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn discard_refuses_a_file_changed_since() {
        let d = dir("changed-since");
        let f = d.join("a.txt");
        std::fs::write(&f, "one\n").unwrap();
        let g = f.clone();
        let mut a = scripted(&d, move |_| vec![edit(&g, "one", "two")]);
        a.prompt("go", &mut Quiet).unwrap();
        std::fs::write(&f, "mine\n").unwrap();
        let at = last_turn(&a);
        let listed = a.turn_changes(at);
        assert_eq!(listed[0].now, Now::Changed);
        let r = a.put_file(at, &f, listed[0].expected, Some(b"one\n"));
        assert_eq!(
            r,
            Err(Refusal::Changed {
                expected: Some(sha256(b"two\n")),
                found: Some(sha256(b"mine\n"))
            })
        );
        assert_eq!(read(&f), "mine\n", "untouched");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn discard_restores_the_dirty_baseline() {
        let d = dir("baseline");
        let f = d.join("a.txt");
        // Text the user had not committed anywhere before the turn.
        let baseline = "first\nuncommitted, no newline at the end";
        std::fs::write(&f, baseline).unwrap();
        let g = f.clone();
        let mut a = scripted(&d, move |_| vec![edit(&g, "first", "rewritten")]);
        a.prompt("go", &mut Quiet).unwrap();
        let at = last_turn(&a);
        let (before, now) = a.turn_file(at, &f).unwrap();
        assert_eq!(before.as_deref(), Some(baseline.as_bytes()));
        assert_eq!(
            now.as_deref(),
            Some(&b"rewritten\nuncommitted, no newline at the end"[..])
        );
        let expected = a.turn_changes(at)[0].expected;
        let put = a.put_file(at, &f, expected, before.as_deref());
        assert_eq!(put, Ok(Some(sha256(baseline.as_bytes()))));
        assert_eq!(read(&f), baseline, "byte for byte");
        assert_eq!(
            a.turn_changes(at)[0].now,
            Now::Same,
            "the write back is the turn's now"
        );
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn discard_of_a_created_file_removes_it() {
        let d = dir("created");
        let f = d.join("new.txt");
        let g = f.clone();
        let mut a = scripted(&d, move |_| vec![write(&g, "fresh\n")]);
        a.prompt("go", &mut Quiet).unwrap();
        let at = last_turn(&a);
        let listed = a.turn_changes(at);
        assert!(listed[0].created && listed[0].restorable);
        assert_eq!(a.put_file(at, &f, listed[0].expected, None), Ok(None));
        assert!(!f.exists());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn discard_of_a_created_file_refuses_once_it_changed() {
        let d = dir("created-changed");
        let f = d.join("new.txt");
        let g = f.clone();
        let mut a = scripted(&d, move |_| vec![write(&g, "fresh\n")]);
        a.prompt("go", &mut Quiet).unwrap();
        std::fs::write(&f, "fresh\nand the user's line\n").unwrap();
        let at = last_turn(&a);
        let expected = a.turn_changes(at)[0].expected;
        assert!(matches!(
            a.put_file(at, &f, expected, None),
            Err(Refusal::Changed { .. })
        ));
        assert_eq!(read(&f), "fresh\nand the user's line\n");
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Only paths the records list can be written: not one no turn
    /// changed, wherever it is, nor one another turn changed.
    #[test]
    fn put_file_refuses_a_path_with_no_record() {
        let (d, out) = (dir("not-in-turn"), dir("not-in-turn-out"));
        let (f, other, outside) = (d.join("a.txt"), d.join("other.txt"), out.join("c.txt"));
        std::fs::write(&f, "one\n").unwrap();
        std::fs::write(&other, "theirs\n").unwrap();
        std::fs::write(&outside, "theirs\n").unwrap();
        let (g, o) = (f.clone(), other.clone());
        let mut a = scripted(&d, move |t| match t {
            t if t.contains("one") => vec![edit(&g, "one", "two")],
            _ => vec![edit(&o, "theirs", "mine")],
        });
        a.prompt("one", &mut Quiet).unwrap();
        let first = last_turn(&a);
        a.prompt("two", &mut Quiet).unwrap();
        for p in [&outside, &d.join("absent.txt")] {
            let r = a.put_file(first, p, Some(sha256(b"theirs\n")), Some(b"x"));
            assert_eq!(r, Err(Refusal::NotInTurn), "{}", p.display());
        }
        let r = a.put_file(first, &other, Some(sha256(b"mine\n")), Some(b"x"));
        assert_eq!(r, Err(Refusal::NotInTurn), "another turn's file");
        assert_eq!(read(&outside), "theirs\n");
        assert!(!d.join("absent.txt").exists());
        assert_eq!(read(&other), "mine\n");
        std::fs::remove_dir_all(d).unwrap();
        std::fs::remove_dir_all(out).unwrap();
    }

    #[test]
    fn discard_twice_is_a_no_op() {
        let d = dir("twice");
        let f = d.join("a.txt");
        std::fs::write(&f, "one\n").unwrap();
        let g = f.clone();
        let mut a = scripted(&d, move |_| vec![edit(&g, "one", "two")]);
        a.prompt("go", &mut Quiet).unwrap();
        let at = last_turn(&a);
        let expected = a.turn_changes(at)[0].expected;
        let first = a.put_file(at, &f, expected, Some(b"one\n"));
        let records = a.changes.lock().unwrap().changes.len();
        let second = a.put_file(at, &f, expected, Some(b"one\n"));
        assert_eq!(first, Ok(Some(sha256(b"one\n"))));
        assert_eq!(second, first);
        assert_eq!(
            a.changes.lock().unwrap().changes.len(),
            records,
            "nothing written, nothing recorded"
        );
        assert_eq!(read(&f), "one\n");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn partial_discard_can_be_retried() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("partial");
        std::fs::create_dir_all(d.join("locked")).unwrap();
        let (f, g) = (d.join("a.txt"), d.join("locked/b.txt"));
        std::fs::write(&f, "a1").unwrap();
        std::fs::write(&g, "b1").unwrap();
        let (f2, g2) = (f.clone(), g.clone());
        let mut a = scripted(&d, move |_| vec![write(&f2, "a2"), write(&g2, "b2")]);
        a.prompt("go", &mut Quiet).unwrap();
        // The new file cannot be made beside b.txt.
        std::fs::set_permissions(d.join("locked"), std::fs::Permissions::from_mode(0o555)).unwrap();
        let err = a.undo(None);
        std::fs::set_permissions(d.join("locked"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let err = err.unwrap_err();
        assert!(err.contains("b.txt") && err.contains("restored 1"), "{err}");
        assert_eq!((read(&f).as_str(), read(&g).as_str()), ("a1", "b2"));
        assert_eq!(
            a.undo(None).unwrap(),
            [(g.clone(), true)],
            "the retry does the rest"
        );
        assert_eq!(read(&g), "b1");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn discard_refuses_a_symlink() {
        let d = dir("symlink");
        let (f, other) = (d.join("a.txt"), d.join("other.txt"));
        std::fs::write(&f, "one\n").unwrap();
        let g = f.clone();
        let mut a = scripted(&d, move |_| vec![edit(&g, "one", "two")]);
        a.prompt("go", &mut Quiet).unwrap();
        // The path now leads elsewhere, to the same bytes.
        std::fs::rename(&f, &other).unwrap();
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&other, &f);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&other, &f);
        if made.is_err() {
            eprintln!("no symbolic link here: {made:?}");
            return std::fs::remove_dir_all(d).unwrap();
        }
        let at = last_turn(&a);
        let listed = a.turn_changes(at);
        assert_eq!(listed[0].now, Now::Symlink);
        assert_eq!(
            a.put_file(at, &f, listed[0].expected, Some(b"one\n")),
            Err(Refusal::Symlink)
        );
        let err = a.undo(None).unwrap_err();
        assert!(
            err.contains("a.txt") && err.contains("symbolic link"),
            "{err}"
        );
        assert_eq!(read(&other), "two\n", "the link's target is untouched");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn discard_refuses_a_hard_linked_file() {
        let d = dir("hardlink");
        let f = d.join("a.txt");
        std::fs::write(&f, "one\n").unwrap();
        let g = f.clone();
        let mut a = scripted(&d, move |_| vec![edit(&g, "one", "two")]);
        a.prompt("go", &mut Quiet).unwrap();
        std::fs::hard_link(&f, d.join("twin.txt")).unwrap();
        let at = last_turn(&a);
        let expected = a.turn_changes(at)[0].expected;
        assert_eq!(
            a.put_file(at, &f, expected, Some(b"one\n")),
            Err(Refusal::HardLinked)
        );
        let err = a.undo(None).unwrap_err();
        assert!(err.contains("a.txt") && err.contains("hard links"), "{err}");
        assert_eq!(read(&d.join("twin.txt")), "two\n");
        std::fs::remove_dir_all(d).unwrap();
    }

    /// The allowed paths are the ones the records list, wherever they are:
    /// a file the agent was allowed to change outside the working folder
    /// can be put back.
    #[test]
    fn undo_of_a_recorded_file_outside_the_working_folder_works() {
        let (d, out) = (dir("roots"), dir("roots-out"));
        let f = out.join("a.txt");
        std::fs::write(&f, "one\n").unwrap();
        let g = f.clone();
        let mut a = scripted(&d, move |_| vec![edit(&g, "one", "two")]);
        a.prompt("go", &mut Quiet).unwrap();
        assert_eq!(read(&f), "two\n");
        assert_eq!(a.undo(None).unwrap(), [(f.clone(), true)]);
        assert_eq!(read(&f), "one\n");
        std::fs::remove_dir_all(d).unwrap();
        std::fs::remove_dir_all(out).unwrap();
    }

    /// A path that was replaced by another file, even one with the same
    /// bytes, is not the file the turn left.
    #[test]
    fn a_recorded_path_whose_identity_changed_is_refused() {
        let d = dir("identity");
        let f = d.join("a.txt");
        std::fs::write(&f, "one\n").unwrap();
        let g = f.clone();
        let mut a = scripted(&d, move |_| vec![edit(&g, "one", "two")]);
        a.prompt("go", &mut Quiet).unwrap();
        std::fs::write(d.join("copy.txt"), "two\n").unwrap();
        std::fs::rename(d.join("copy.txt"), &f).unwrap();
        let at = last_turn(&a);
        let listed = a.turn_changes(at);
        assert_eq!(listed[0].now, Now::Replaced);
        let expected = listed[0].expected;
        assert_eq!(expected, Some(sha256(b"two\n")), "the same bytes");
        assert_eq!(
            a.put_file(at, &f, expected, Some(b"one\n")),
            Err(Refusal::Replaced)
        );
        let err = a.undo(None).unwrap_err();
        assert!(err.contains("a.txt") && err.contains("replaced"), "{err}");
        let err = a.rewind(at, true).unwrap_err();
        assert!(err.contains("a.txt") && err.contains("replaced"), "{err}");
        assert_eq!(read(&f), "two\n");
        std::fs::remove_dir_all(d).unwrap();
    }

    /// The session file keeps only the hash of bytes that are not UTF-8;
    /// the live session still has them.
    #[test]
    fn live_undo_restores_a_binary_file_byte_for_byte() {
        let d = dir("binary");
        let f = d.join("logo.bin");
        let binary = b"\x89PNG\r\n\x1a\n\0\xff\xfe\rlast".to_vec();
        std::fs::write(&f, &binary).unwrap();
        let g = f.clone();
        let mut a = scripted(&d, move |_| vec![write(&g, "text now\n")]);
        a.session = Some(crate::session::Session::create(&d.join("s"), &d).unwrap());
        a.prompt("go", &mut Quiet).unwrap();
        assert_eq!(read(&f), "text now\n");
        let path = a.session.as_ref().unwrap().path.clone();
        assert!(read(&path).contains("\"not_kept\":\"not UTF-8\""));
        assert_eq!(a.undo(None).unwrap(), [(f.clone(), true)]);
        assert_eq!(std::fs::read(&f).unwrap(), binary);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn undo_refuses_a_file_changed_since_and_names_it() {
        let d = dir("undo-stale");
        let (f, g) = (d.join("a.txt"), d.join("b.txt"));
        std::fs::write(&f, "a1\n").unwrap();
        std::fs::write(&g, "b1\n").unwrap();
        let (f2, g2) = (f.clone(), g.clone());
        let mut a = scripted(&d, move |_| {
            vec![edit(&f2, "a1", "a2"), edit(&g2, "b1", "b2")]
        });
        a.prompt("go", &mut Quiet).unwrap();
        std::fs::write(&g, "b2\nthe user's line\n").unwrap();
        let err = a.undo(None).unwrap_err();
        assert!(err.contains("b.txt changed since the turn"), "{err}");
        assert!(
            err.contains("restored 1"),
            "the other file is put back: {err}"
        );
        assert_eq!(read(&f), "a1\n");
        assert_eq!(read(&g), "b2\nthe user's line\n", "never written over");
        // Asked for by name, the refusal names it too.
        let err = a.undo(Some(&g)).unwrap_err();
        assert!(
            err.contains("b.txt changed since the turn; not undone"),
            "{err}"
        );
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn undo_of_one_path_leaves_the_others() {
        let d = dir("undo-one");
        let (f, g) = (d.join("a.txt"), d.join("b.txt"));
        std::fs::write(&f, "a1\n").unwrap();
        let (f2, g2) = (f.clone(), g.clone());
        let mut a = scripted(&d, move |_| {
            vec![edit(&f2, "a1", "a2"), write(&g2, "new\n")]
        });
        a.prompt("go", &mut Quiet).unwrap();
        assert_eq!(a.undo(Some(&g)).unwrap(), [(g.clone(), false)]);
        assert!(!g.exists());
        assert_eq!(read(&f), "a2\n", "not asked for");
        let err = a.undo(Some(&d.join("c.txt"))).unwrap_err();
        assert!(
            err.contains("nothing to undo") && err.contains("c.txt"),
            "{err}"
        );
        assert!(
            a.messages
                .last()
                .unwrap()
                .text()
                .contains("undid the file changes")
        );
        assert_eq!(a.undo(None).unwrap(), [(f.clone(), true)]);
        assert!(a.undo(None).unwrap_err().contains("nothing to undo"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn rewind_refuses_a_file_changed_since_and_changes_nothing() {
        let d = dir("rewind-stale");
        let (f, g) = (d.join("a.txt"), d.join("b.txt"));
        std::fs::write(&f, "a1\n").unwrap();
        std::fs::write(&g, "b1\n").unwrap();
        let (f2, g2) = (f.clone(), g.clone());
        let mut a = scripted(&d, move |t| {
            if t.contains("one") {
                vec![edit(&f2, "a1", "a2")]
            } else {
                vec![edit(&g2, "b1", "b2")]
            }
        });
        a.prompt("one", &mut Quiet).unwrap();
        a.prompt("two", &mut Quiet).unwrap();
        std::fs::write(&g, "b2 and mine\n").unwrap();
        let first = a.prompts()[0].0;
        let err = a.rewind(first, true).unwrap_err();
        assert!(err.contains("b.txt changed since the turn"), "{err}");
        assert_eq!(a.prompts().len(), 2, "the conversation is not cut");
        assert_eq!(read(&f), "a2\n", "no file is put back");
        assert_eq!(read(&g), "b2 and mine\n");
        // Without files it goes through.
        assert!(a.rewind(first, false).is_ok());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn change_lines_replay_on_resume() {
        let d = dir("replay");
        let (f, g, h) = (d.join("a.txt"), d.join("b.txt"), d.join("c.txt"));
        std::fs::write(&g, "b1\n").unwrap();
        let (f2, g2, h2) = (f.clone(), g.clone(), h.clone());
        let mut a = scripted(&d, move |t| match t {
            t if t.contains("one") => vec![write(&f2, "a1\n"), edit(&g2, "b1", "b2")],
            t if t.contains("two") => vec![edit(&f2, "a1", "a2"), edit(&f2, "a2", "a3")],
            t if t.contains("three") => vec![write(&h2, "c\n")],
            t if t.contains("four") => vec![edit(&f2, "a3", "a4")],
            _ => vec![edit(&g2, "b2", "b3")],
        });
        a.session = Some(crate::session::Session::create(&d.join("s"), &d).unwrap());
        a.prompt("one", &mut Quiet).unwrap();
        a.prompt("two", &mut Quiet).unwrap();
        a.prompt("three", &mut Quiet).unwrap();
        // The conversation only: three's record now counts as before it.
        a.rewind(last_turn(&a), false).unwrap();
        a.prompt("four", &mut Quiet).unwrap();
        let at = last_turn(&a);
        let listed = a.turn_changes(at);
        // Three's record was relabelled to the message four now has.
        assert_eq!(listed.len(), 2);
        let four = listed.iter().find(|t| t.path == f).unwrap();
        a.put_file(at, &f, four.expected, Some(b"a3\n")).unwrap();
        a.prompt("five", &mut Quiet).unwrap();
        // Files too: five's record goes.
        a.rewind(last_turn(&a), true).unwrap();
        a.prompt("six", &mut Quiet).unwrap();
        let path = a.session.as_ref().unwrap().path.clone();

        // A session from before change lines loads with no records.
        let old = d.join("old.jsonl");
        let lines: Vec<String> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .filter(|l| !l.contains("\"type\":\"change\""))
            .map(String::from)
            .collect();
        std::fs::write(&old, lines.join("\n") + "\n").unwrap();
        let mut b = Agent::new(Model::parse("claude-test"), d.clone(), String::new());
        b.resume(path.clone()).unwrap();
        assert_eq!(b.messages, a.messages);
        assert_eq!(*b.changes.lock().unwrap(), *a.changes.lock().unwrap());
        assert_eq!(a.changes.lock().unwrap().changes.len(), 8);
        // Resumed, /undo has the latest turn.
        assert_eq!(b.undo(None).unwrap(), [(g.clone(), true)]);
        assert_eq!(read(&g), "b2\n");

        let mut c = Agent::new(Model::parse("claude-test"), d.clone(), String::new());
        c.resume(old).unwrap();
        assert_eq!(c.messages, a.messages);
        assert!(c.changes.lock().unwrap().changes.is_empty());
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Old bytes a session line holds are put back only while they hash to
    /// the line's record, so an edited session file writes nothing.
    #[test]
    fn resume_keeps_only_the_hash_of_old_bytes_changed_in_the_file() {
        let d = dir("tamper");
        let f = d.join("a.txt");
        std::fs::write(&f, "one\n").unwrap();
        let g = f.clone();
        let mut a = scripted(&d, move |_| vec![edit(&g, "one", "two")]);
        a.session = Some(crate::session::Session::create(&d.join("s"), &d).unwrap());
        a.prompt("go", &mut Quiet).unwrap();
        let path = a.session.as_ref().unwrap().path.clone();
        let saved = read(&path);
        let edited = saved.replace(r#""text":"one\n""#, r#""text":"uno\n""#);
        assert_ne!(edited, saved);
        std::fs::write(&path, edited).unwrap();
        let mut b = Agent::new(Model::parse("claude-test"), d.clone(), String::new());
        b.resume(path).unwrap();
        let err = b.undo(None).unwrap_err();
        assert!(err.contains("only its hash was kept"), "{err}");
        assert_eq!(read(&f), "two\n");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn compaction_keeps_only_the_latest_turn_for_undo() {
        let mut log = Log::default();
        log.prompt(0);
        log.push(change(0, "/a", Base::Absent, b"1"));
        log.prompt(4);
        log.push(change(4, "/b", Base::Absent, b"2"));
        log.compact();
        assert_eq!(log.changes.len(), 1);
        assert_eq!(log.latest().len(), 1, "/undo still has the latest turn");
        assert!(
            log.since(0).is_empty(),
            "rewind does not reach before the compaction"
        );
        assert!(log.turn(4).is_empty());
    }

    #[test]
    fn rewind_after_a_hunk_discard_restores_the_original() {
        let d = dir("hunk-rewind");
        let f = d.join("a.txt");
        let original: String = (1..=20).map(|i| format!("line {i}\n")).collect();
        std::fs::write(&f, &original).unwrap();
        let g = f.clone();
        let mut a = scripted(&d, move |_| {
            vec![
                edit(&g, "line 2\n", "LINE 2\n"),
                edit(&g, "line 18\n", "LINE 18\n"),
            ]
        });
        a.prompt("go", &mut Quiet).unwrap();
        let at = last_turn(&a);
        let (before, now) = a.turn_file(at, &f).unwrap();
        let text = |b: Option<Vec<u8>>| String::from_utf8(b.unwrap()).unwrap();
        let merged = merge(&text(before), &text(now), &[true, false]).unwrap();
        let expected = a.turn_changes(at)[0].expected;
        a.put_file(at, &f, expected, Some(merged.as_bytes()))
            .unwrap();
        assert!(read(&f).contains("LINE 2\n") && read(&f).contains("line 18\n"));
        a.rewind(at, true).unwrap();
        assert_eq!(read(&f), original);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn past_the_bound_only_hashes_are_kept() {
        let d = dir("bound");
        let f = d.join("big.txt");
        let big = format!("start\n{}\nend\n", "x".repeat(2 << 20));
        std::fs::write(&f, &big).unwrap();
        let g = f.clone();
        let mut a = scripted(&d, move |_| vec![edit(&g, "start", "begin")]);
        a.session = Some(crate::session::Session::create(&d.join("s"), &d).unwrap());
        a.prompt("go", &mut Quiet).unwrap();
        let path = a.session.as_ref().unwrap().path.clone();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("\"not_kept\":\"over 1 MiB\""));
        assert!(
            saved.len() < 1 << 20,
            "the bytes are not in the session file"
        );
        let at = last_turn(&a);

        let mut b = Agent::new(Model::parse("claude-test"), d.clone(), String::new());
        b.resume(path).unwrap();
        let listed = b.turn_changes(at);
        assert_eq!(listed.len(), 1, "still listed");
        assert!(!listed[0].restorable);
        assert_eq!(b.turn_file(at, &f), Err(Refusal::NotKept));
        let err = b.undo(None).unwrap_err();
        assert!(
            err.contains("big.txt") && err.contains("only its hash was kept"),
            "{err}"
        );

        // The live session still has the bytes.
        assert!(a.turn_changes(at)[0].restorable);
        a.undo(None).unwrap();
        assert_eq!(read(&f), big);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn files_group_by_repo_root() {
        let d = dir("roots-git");
        std::fs::create_dir_all(d.join("main/.git")).unwrap();
        std::fs::create_dir_all(d.join("tree")).unwrap();
        // A linked worktree's .git is a file.
        std::fs::write(d.join("tree/.git"), "gitdir: ../main/.git/worktrees/tree\n").unwrap();
        let (f, g) = (d.join("main/src/a.txt"), d.join("tree/b.txt"));
        let (f2, g2) = (f.clone(), g.clone());
        let mut a = scripted(&d, move |_| vec![write(&f2, "a\n"), write(&g2, "b\n")]);
        a.prompt("go", &mut Quiet).unwrap();
        let listed = a.turn_changes(last_turn(&a));
        let roots: Vec<_> = listed.iter().map(|t| t.root.clone()).collect();
        assert_eq!(roots, [Some(d.join("main")), Some(d.join("tree"))]);
        assert_eq!(listed[0].calls, ["call1"]);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn acp_buffer_writes_are_listed_not_discarded() {
        /// An editor that saves what Write sends to its buffer.
        struct Editor;
        impl FrontEnd for Editor {
            fn event(&mut self, _: Event<'_>) {}
            fn remote_tool(&mut self, name: &str, input: &Value) -> Option<ToolReply> {
                let path = input["file_path"].as_str()?;
                (name == "Write").then(|| {
                    std::fs::write(path, input["content"].as_str().unwrap()).unwrap();
                    (Ok("written".into()), Vec::new())
                })
            }
        }
        let d = dir("remote");
        let f = d.join("a.txt");
        std::fs::write(&f, "one\n").unwrap();
        let g = f.clone();
        let mut a = scripted(&d, move |_| vec![write(&g, "two\n")]);
        a.prompt("go", &mut Editor).unwrap();
        let at = last_turn(&a);
        let listed = a.turn_changes(at);
        assert_eq!(listed.len(), 1);
        assert!(!listed[0].restorable);
        assert_eq!(
            a.put_file(at, &f, listed[0].expected, Some(b"one\n")),
            Err(Refusal::Remote)
        );
        let err = a.undo(None).unwrap_err();
        assert!(err.contains("a.txt") && err.contains("editor"), "{err}");
        assert_eq!(read(&f), "two\n");
        std::fs::remove_dir_all(d).unwrap();
    }
}
