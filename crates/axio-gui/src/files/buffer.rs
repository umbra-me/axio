use super::root::{Directory, ProjectRoot, path_changed, relative, same_file};
use std::borrow::Cow;
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata, Permissions};
use std::io::{self, Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Version {
    pub(crate) size: u64,
    pub(crate) modified: SystemTime,
    pub(crate) hash: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiskVersion {
    File(Version),
    TooLarge { size: u64, modified: SystemTime },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Save {
    Saved(Version),
    Conflict {
        expected: Version,
        actual: DiskVersion,
    },
    Deleted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadOnly {
    Binary,
    InvalidUtf8,
    TooLarge,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EditError {
    ReadOnly(ReadOnly),
    Range,
    TooLarge,
    BinaryInput,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Find {
    pub(crate) case_sensitive: bool,
    pub(crate) whole_word: bool,
}

pub(crate) struct Buffer {
    root: ProjectRoot,
    path: PathBuf,
    version: DiskVersion,
    cap: u64,
    text: Result<String, ReadOnly>,
    crlf: bool,
    history_cap: usize,
    undo: VecDeque<Edit>,
    redo: Vec<Edit>,
    typing: bool,
}

impl Buffer {
    pub(crate) fn open(
        root: &ProjectRoot,
        path: &Path,
        cap: u64,
        history_cap: usize,
    ) -> io::Result<Self> {
        let path = relative(path)?;
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let directory = root.directory(parent)?;
        let snapshot = Snapshot::read(&directory, name, cap)?;
        root.check_directory(parent, &directory)?;
        let text = match snapshot.bytes {
            None => Err(ReadOnly::TooLarge),
            Some(bytes) if binary(&bytes) => Err(ReadOnly::Binary),
            Some(bytes) => String::from_utf8(bytes).map_err(|_| ReadOnly::InvalidUtf8),
        };
        let crlf = text.as_ref().is_ok_and(|text| {
            text.find('\n')
                .is_some_and(|newline| text[..newline].ends_with('\r'))
        });
        Ok(Self {
            root: root.clone(),
            path,
            version: snapshot.version,
            cap,
            text,
            crlf,
            history_cap,
            undo: VecDeque::new(),
            redo: Vec::new(),
            typing: false,
        })
    }

    pub(crate) fn text(&self) -> Option<&str> {
        self.text.as_deref().ok()
    }

    pub(crate) fn read_only(&self) -> Option<ReadOnly> {
        self.text.as_ref().err().copied()
    }

    pub(crate) fn version(&self) -> DiskVersion {
        self.version
    }

    pub(crate) fn end_typing(&mut self) {
        self.typing = false;
    }

    /// Positions are Unicode scalar indices. A CRLF pair can only be edited together.
    pub(crate) fn insert(&mut self, at: usize, text: &str) -> Result<(), EditError> {
        self.edit(at..at, text, true)
    }

    pub(crate) fn delete(&mut self, range: Range<usize>) -> Result<(), EditError> {
        self.edit(range, "", true)
    }

    fn edit(&mut self, range: Range<usize>, inserted: &str, typing: bool) -> Result<(), EditError> {
        let text = self.editable()?;
        let start = byte_offset(text, range.start)?;
        let end = byte_offset(text, range.end)?;
        if start > end || splits_crlf(text, start) || splits_crlf(text, end) {
            return Err(EditError::Range);
        }
        let inserted = self.edit_input(inserted)?;
        let size = text.len() - (end - start);
        self.check_size(size.saturating_add(inserted.len()))?;
        self.apply(start..end, inserted.into_owned(), typing)
    }

    pub(crate) fn delete_line(&mut self, at: usize) -> Result<(), EditError> {
        let text = self.editable()?;
        let at = byte_offset(text, at)?;
        let start = text[..at].rfind('\n').map_or(0, |newline| newline + 1);
        let range = match text[at..].find('\n') {
            Some(newline) => start..at + newline + 1,
            None if start == text.len() => start..start,
            None => {
                let start = if start == 0 {
                    0
                } else if text[..start].ends_with("\r\n") {
                    start - 2
                } else {
                    start - 1
                };
                start..text.len()
            }
        };
        self.apply(range, String::new(), false)
    }

    fn editable(&self) -> Result<&str, EditError> {
        self.text
            .as_deref()
            .map_err(|reason| EditError::ReadOnly(*reason))
    }

    fn edit_input<'a>(&self, input: &'a str) -> Result<Cow<'a, str>, EditError> {
        if binary(input.as_bytes()) {
            return Err(EditError::BinaryInput);
        }
        Ok(line_endings(input, self.crlf))
    }

    fn check_size(&self, size: usize) -> Result<(), EditError> {
        if size as u64 > self.cap {
            return Err(EditError::TooLarge);
        }
        Ok(())
    }

    fn apply(
        &mut self,
        range: Range<usize>,
        inserted: String,
        typing: bool,
    ) -> Result<(), EditError> {
        let text = self
            .text
            .as_mut()
            .map_err(|reason| EditError::ReadOnly(*reason))?;
        let removed = &text[range.clone()];
        if removed == inserted {
            return Ok(());
        }
        let edit = Edit {
            at: range.start,
            removed: removed.to_owned(),
            inserted,
        };
        text.replace_range(range, &edit.inserted);
        self.redo.clear();
        if self.history_cap > 0
            && !(self.typing && typing && self.undo.back_mut().is_some_and(|run| run.extend(&edit)))
        {
            if self.undo.len() == self.history_cap {
                self.undo.pop_front();
            }
            self.undo.push_back(edit);
        }
        self.typing = typing;
        Ok(())
    }

    pub(crate) fn undo(&mut self) -> bool {
        self.end_typing();
        let (Ok(text), Some(edit)) = (&mut self.text, self.undo.pop_back()) else {
            return false;
        };
        text.replace_range(edit.at..edit.at + edit.inserted.len(), &edit.removed);
        self.redo.push(edit);
        true
    }

    pub(crate) fn redo(&mut self) -> bool {
        self.end_typing();
        let (Ok(text), Some(edit)) = (&mut self.text, self.redo.pop()) else {
            return false;
        };
        text.replace_range(edit.at..edit.at + edit.removed.len(), &edit.inserted);
        self.undo.push_back(edit);
        true
    }

    pub(crate) fn find(&self, query: &str, options: Find) -> Vec<Range<usize>> {
        let Some(text) = self.text() else {
            return Vec::new();
        };
        let mut previous_end = 0;
        let mut chars = 0;
        match_ranges(text, query, options)
            .into_iter()
            .map(|range| {
                chars += text[previous_end..range.start].chars().count();
                let start = chars;
                chars += text[range.clone()].chars().count();
                previous_end = range.end;
                start..chars
            })
            .collect()
    }

    pub(crate) fn replace_all(
        &mut self,
        query: &str,
        replacement: &str,
        options: Find,
    ) -> Result<usize, EditError> {
        let text = self.editable()?;
        let ranges = match_ranges(text, query, options);
        if ranges.is_empty() {
            return Ok(0);
        }
        let replacement = self.edit_input(replacement)?;
        let start = ranges[0].start;
        let end = ranges.last().unwrap().end;
        let removed: usize = ranges.iter().map(|range| range.len()).sum();
        let size =
            (text.len() - removed).saturating_add(replacement.len().saturating_mul(ranges.len()));
        self.check_size(size)?;

        let mut replaced = String::with_capacity(size - (text.len() - (end - start)));
        let mut cursor = start;
        for range in &ranges {
            replaced.push_str(&text[cursor..range.start]);
            replaced.push_str(&replacement);
            cursor = range.end;
        }
        self.end_typing();
        self.apply(start..end, replaced, false)?;
        Ok(ranges.len())
    }

    pub(crate) fn save(&mut self) -> io::Result<Save> {
        // Two editor buffers in this process must not both pass the version check.
        static SAVE: Mutex<()> = Mutex::new(());
        let _save = SAVE
            .lock()
            .map_err(|_| io::Error::other("editor save lock poisoned"))?;
        let (Ok(text), DiskVersion::File(expected)) = (&self.text, self.version) else {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "buffer is read-only",
            ));
        };

        let parent = self.path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let name = self.path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let directory = match self.root.directory(parent) {
            Ok(directory) => directory,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Save::Deleted),
            Err(err) => return Err(err),
        };
        let snapshot = match Snapshot::read(&directory, name, self.cap) {
            Ok(snapshot) => snapshot,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Save::Deleted),
            Err(err) => return Err(err),
        };
        if snapshot.version != self.version {
            return Ok(Save::Conflict {
                expected,
                actual: snapshot.version,
            });
        }
        if snapshot.bytes.as_deref() == Some(text.as_bytes()) {
            self.root.check_directory(parent, &directory)?;
            self.end_typing();
            return Ok(Save::Saved(expected));
        }

        #[cfg(windows)]
        if snapshot.permissions.readonly() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "file is read-only",
            ));
        }
        let (mut temp, mut file) = TempFile::new(&directory)?;
        file.write_all(text.as_bytes())?;
        file.set_permissions(snapshot.permissions.clone())?;
        file.sync_all()?;
        let staged = file.metadata()?;
        drop(file);
        let staged_closed = directory.file_metadata(temp.name())?;
        if !same_file(&staged, &staged_closed) {
            return Err(path_changed());
        }
        let saved = make_version(text.as_bytes(), staged_closed.modified()?);

        // Preparing and syncing the replacement can take time. Compare again before rename.
        let current = match Snapshot::read(&directory, name, self.cap) {
            Ok(snapshot) => snapshot,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Save::Deleted),
            Err(err) => return Err(err),
        };
        if current.version != self.version {
            return Ok(Save::Conflict {
                expected,
                actual: current.version,
            });
        }
        if snapshot.permissions != current.permissions {
            return Err(path_changed());
        }
        match self.root.check_directory(parent, &directory) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Save::Deleted),
            Err(err) => return Err(err),
        }
        directory.rename(temp.name(), name)?;
        temp.commit();
        self.version = DiskVersion::File(saved);
        self.end_typing();
        Ok(Save::Saved(saved))
    }
}

struct Edit {
    at: usize,
    removed: String,
    inserted: String,
}

impl Edit {
    fn extend(&mut self, next: &Self) -> bool {
        if self.removed.is_empty()
            && next.removed.is_empty()
            && self.at + self.inserted.len() == next.at
        {
            self.inserted.push_str(&next.inserted);
        } else if self.inserted.is_empty() && next.inserted.is_empty() && next.at == self.at {
            self.removed.push_str(&next.removed);
        } else if self.inserted.is_empty()
            && next.inserted.is_empty()
            && next.at + next.removed.len() == self.at
        {
            self.removed.insert_str(0, &next.removed);
            self.at = next.at;
        } else {
            return false;
        }
        true
    }
}

fn byte_offset(text: &str, at: usize) -> Result<usize, EditError> {
    text.char_indices()
        .map(|(offset, _)| offset)
        .chain(std::iter::once(text.len()))
        .nth(at)
        .ok_or(EditError::Range)
}

fn splits_crlf(text: &str, offset: usize) -> bool {
    offset > 0 && text.as_bytes().get(offset - 1..=offset) == Some(b"\r\n")
}

fn binary(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .any(|&byte| byte.is_ascii_control() && !matches!(byte, b'\t' | b'\n' | b'\r' | 11 | 12))
}

fn line_endings(text: &str, crlf: bool) -> Cow<'_, str> {
    if crlf
        && text.bytes().enumerate().any(|(index, byte)| {
            byte == b'\n' && (index == 0 || text.as_bytes()[index - 1] != b'\r')
        })
    {
        return Cow::Owned(text.replace("\r\n", "\n").replace('\n', "\r\n"));
    }
    if !crlf && text.contains("\r\n") {
        return Cow::Owned(text.replace("\r\n", "\n"));
    }
    Cow::Borrowed(text)
}

fn word(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn match_ranges(text: &str, query: &str, options: Find) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    let query = line_endings(query, false);
    let mut offsets = Vec::new();
    let (haystack, needle) = if options.case_sensitive && !text.contains("\r\n") {
        (Cow::Borrowed(text), query)
    } else {
        let mut folded = String::with_capacity(text.len());
        let mut chars = text.char_indices().peekable();
        while let Some((offset, mut ch)) = chars.next() {
            offsets.push((folded.len(), offset));
            if ch == '\r' && chars.peek().is_some_and(|&(_, ch)| ch == '\n') {
                chars.next();
                ch = '\n';
            }
            if options.case_sensitive {
                folded.push(ch);
            } else {
                folded.extend(ch.to_lowercase());
            }
        }
        offsets.push((folded.len(), text.len()));
        let needle = if options.case_sensitive {
            query
        } else {
            Cow::Owned(query.chars().flat_map(char::to_lowercase).collect())
        };
        (Cow::Owned(folded), needle)
    };
    let original_offset = |offset| {
        if offsets.is_empty() {
            Some(offset)
        } else {
            let index = offsets
                .binary_search_by_key(&offset, |(folded, _)| *folded)
                .ok()?;
            Some(offsets[index].1)
        }
    };

    let mut ranges = Vec::new();
    let mut cursor = 0;
    while let Some(relative) = haystack[cursor..].find(needle.as_ref()) {
        let start = cursor + relative;
        let end = start + needle.len();
        if let (Some(from), Some(to)) = (original_offset(start), original_offset(end))
            && (!options.whole_word
                || (!text[..from].chars().next_back().is_some_and(word)
                    && !text[to..].chars().next().is_some_and(word)))
        {
            ranges.push(from..to);
            cursor = end;
        } else {
            cursor = start + haystack[start..].chars().next().unwrap().len_utf8();
        }
    }
    ranges
}

struct Snapshot {
    permissions: Permissions,
    version: DiskVersion,
    bytes: Option<Vec<u8>>,
}

impl Snapshot {
    fn read(directory: &Directory, name: &OsStr, cap: u64) -> io::Result<Self> {
        let mut file = directory.open_file(name)?;
        let meta = file.metadata()?;
        let size = meta.len();
        let modified = meta.modified()?;
        let (version, bytes) = if size > cap {
            (DiskVersion::TooLarge { size, modified }, None)
        } else {
            let mut bytes = Vec::new();
            (&mut file).take(cap).read_to_end(&mut bytes)?;
            if bytes.len() as u64 != size {
                return Err(path_changed());
            }
            (
                DiskVersion::File(make_version(&bytes, modified)),
                Some(bytes),
            )
        };

        let after = file.metadata()?;
        let current = directory.file_metadata(name)?;
        if !unchanged(&meta, &after)?
            || !same_file(&after, &current)
            || !unchanged(&after, &current)?
        {
            return Err(path_changed());
        }
        Ok(Self {
            permissions: after.permissions(),
            version,
            bytes,
        })
    }
}

fn unchanged(before: &Metadata, after: &Metadata) -> io::Result<bool> {
    Ok(before.len() == after.len() && before.modified()? == after.modified()?)
}

fn make_version(bytes: &[u8], modified: SystemTime) -> Version {
    // FNV-1a detects same-size edits even when filesystem timestamps have coarse resolution.
    let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    Version {
        size: bytes.len() as u64,
        modified,
        hash,
    }
}

struct TempFile<'a> {
    directory: &'a Directory,
    name: Option<OsString>,
}

impl<'a> TempFile<'a> {
    fn new(directory: &'a Directory) -> io::Result<(Self, File)> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let name: OsString = format!(
                ".axio-editor-{}-{}.tmp",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            )
            .into();
            match directory.create_file(&name) {
                Ok(file) => {
                    return Ok((
                        Self {
                            directory,
                            name: Some(name),
                        },
                        file,
                    ));
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            }
        }
    }

    fn name(&self) -> &OsStr {
        self.name.as_deref().unwrap()
    }

    fn commit(&mut self) {
        self.name = None;
    }
}

impl Drop for TempFile<'_> {
    fn drop(&mut self) {
        if let Some(name) = &self.name {
            let _ = self.directory.remove_file(name);
        }
    }
}
