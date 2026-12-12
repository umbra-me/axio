use super::buffer::{Buffer, DiskVersion, EditError, Find, ReadOnly, Save};
use super::keymap::{self, Action, Key, Motion, Vim, VimMode};
use super::root::ProjectRoot;
use super::tree::{Change, Flags, Kind, Tree};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "axio-files-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => panic!("{err}"),
            }
        }
    }

    fn root(&self) -> ProjectRoot {
        ProjectRoot::new(&self.0).unwrap()
    }

    fn write(&self, path: &str, text: impl AsRef<[u8]>) {
        fs::write(self.0.join(path), text).unwrap();
    }

    fn open(&self, path: &str, cap: u64, history: usize) -> Buffer {
        Buffer::open(&self.root(), Path::new(path), cap, history).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn flags(path: &Path) -> Flags {
    let name = path.file_name().unwrap().to_string_lossy();
    Flags {
        hidden: name.starts_with('.'),
        ignored: name.ends_with(".bak"),
    }
}

#[test]
fn one_directory_is_loaded_with_a_sorted_cap_and_supplied_flags() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.0.join("Dir")).unwrap();
    fixture.write("Dir/inside", "");
    for name in ["z", "a10.bak", "A2", ".first"] {
        fixture.write(name, "");
    }

    let mut tree = Tree::new(fixture.root(), 4);
    let listing = tree.refresh(Path::new(""), &[], flags).unwrap();
    let paths: Vec<_> = listing
        .entries
        .iter()
        .map(|entry| entry.path.as_path())
        .collect();
    assert_eq!(paths, ["Dir", ".first", "A2", "a10.bak"].map(Path::new));
    assert_eq!(listing.entries[0].kind, Kind::Directory);
    assert!(listing.entries[1].flags.hidden);
    assert!(listing.entries[3].flags.ignored);
    assert!(listing.more);
    assert!(tree.loaded(Path::new("Dir")).is_none());
    assert!(tree.find("inside", 1).is_empty());
    assert_eq!(tree.find("a", 1)[0].path, Path::new("A2"));
    assert_eq!(tree.find("a1b", 2)[0].path, Path::new("a10.bak"));
    assert!(tree.find("a", 0).is_empty());
}

#[test]
fn reveal_and_expansion_follow_reported_renames_and_deletes() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.0.join("z/sub")).unwrap();
    fs::create_dir(fixture.0.join("other")).unwrap();
    fixture.write("z/sub/item", "");

    let mut tree = Tree::new(fixture.root(), 1);
    tree.reveal(Path::new("z/sub/item"), flags).unwrap();
    assert!(tree.is_expanded(Path::new("z")));
    assert!(tree.is_expanded(Path::new("z/sub")));
    let root = tree.loaded(Path::new("")).unwrap();
    assert_eq!(root.entries[0].path, Path::new("z"));
    assert!(root.more);

    fs::rename(fixture.0.join("z"), fixture.0.join("ZZ")).unwrap();
    tree.refresh(
        Path::new(""),
        &[Change::Renamed {
            from: "z".into(),
            to: "ZZ".into(),
        }],
        flags,
    )
    .unwrap();
    assert_eq!(tree.revealed(), Some(Path::new("ZZ/sub/item")));
    assert!(tree.is_expanded(Path::new("ZZ/sub")));
    assert!(!tree.is_expanded(Path::new("z")));
    assert_eq!(tree.find("item", 1)[0].path, Path::new("ZZ/sub/item"));

    fs::remove_dir_all(fixture.0.join("ZZ/sub")).unwrap();
    tree.refresh(Path::new("ZZ"), &[Change::Deleted("ZZ/sub".into())], flags)
        .unwrap();
    assert_eq!(tree.revealed(), Some(Path::new("ZZ")));
    assert!(tree.is_expanded(Path::new("ZZ")));
    assert!(!tree.is_expanded(Path::new("ZZ/sub")));
    assert!(tree.find("item", 1).is_empty());
}

#[test]
fn absolute_and_parent_paths_are_rejected() {
    let fixture = Fixture::new();
    let root = fixture.root();
    assert!(Buffer::open(&root, Path::new("../outside"), 32, 4).is_err());
    assert!(Buffer::open(&root, &fixture.0, 32, 4).is_err());
    assert!(
        Tree::new(root, 1)
            .refresh(Path::new("inside/.."), &[], flags)
            .is_err()
    );
}

#[cfg(any(unix, windows))]
#[test]
fn symlinks_are_shown_but_cannot_escape_in_any_component() {
    let fixture = Fixture::new();
    let outside = Fixture::new();
    outside.write("text", "outside");
    fixture.write("regular", "inside");
    let mut buffer = fixture.open("regular", 32, 4);
    buffer.insert(0, "new").unwrap();
    fs::remove_file(fixture.0.join("regular")).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(&outside.0, fixture.0.join("escape")).unwrap();
        symlink(outside.0.join("text"), fixture.0.join("regular")).unwrap();
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{symlink_dir, symlink_file};
        if let Err(err) = symlink_dir(&outside.0, fixture.0.join("escape")) {
            assert_eq!(err.raw_os_error(), Some(1314), "{err}");
            eprintln!("Windows runner lacks permission to create symlinks");
            return;
        }
        symlink_file(outside.0.join("text"), fixture.0.join("regular")).unwrap();
    }

    let root = fixture.root();
    let mut tree = Tree::new(fixture.root(), 8);
    let listing = tree.refresh(Path::new(""), &[], flags).unwrap();
    assert_eq!(listing.entries.len(), 2);
    assert!(listing.entries.iter().all(|entry| entry.kind == Kind::Link));
    tree.reveal(Path::new("escape"), flags).unwrap();
    assert!(tree.refresh(Path::new("escape"), &[], flags).is_err());
    assert!(Buffer::open(&root, Path::new("escape/text"), 32, 4).is_err());
    assert!(Buffer::open(&root, Path::new("regular"), 32, 4).is_err());
    assert!(buffer.save().is_err());
    assert_eq!(fs::read(outside.0.join("text")).unwrap(), b"outside");

    fs::create_dir(fixture.0.join("nested")).unwrap();
    fixture.write("nested/text", "inside");
    let mut nested = fixture.open("nested/text", 32, 4);
    nested.insert(0, "new").unwrap();
    fs::rename(fixture.0.join("nested"), fixture.0.join("moved")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside.0, fixture.0.join("nested")).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&outside.0, fixture.0.join("nested")).unwrap();
    assert!(nested.save().is_err());
    assert_eq!(fs::read(outside.0.join("text")).unwrap(), b"outside");
}

#[test]
fn rename_and_delete_return_deleted_without_recreating_paths() {
    let fixture = Fixture::new();
    fixture.write("before", "rename");
    fixture.write("delete", "delete");
    let mut renamed = fixture.open("before", 32, 4);
    let mut deleted = fixture.open("delete", 32, 4);
    renamed.insert(0, "new").unwrap();
    deleted.insert(0, "new").unwrap();
    fs::rename(fixture.0.join("before"), fixture.0.join("after")).unwrap();
    fs::remove_file(fixture.0.join("delete")).unwrap();
    assert_eq!(renamed.save().unwrap(), Save::Deleted);
    assert_eq!(deleted.save().unwrap(), Save::Deleted);
    assert!(!fixture.0.join("before").exists());
    assert!(!fixture.0.join("delete").exists());
    assert_eq!(fs::read(fixture.0.join("after")).unwrap(), b"rename");
}

#[test]
fn conflict_detects_content_changes_even_with_the_same_size_and_timestamp() {
    let fixture = Fixture::new();
    fixture.write("edit", "one");
    let mut buffer = fixture.open("edit", 32, 4);
    let DiskVersion::File(expected) = buffer.version() else {
        panic!("missing version")
    };
    buffer.insert(0, "new ").unwrap();

    fixture.write("edit", "two");
    fs::File::options()
        .write(true)
        .open(fixture.0.join("edit"))
        .unwrap()
        .set_modified(expected.modified)
        .unwrap();
    let DiskVersion::File(actual) = fixture.open("edit", 32, 4).version() else {
        panic!("missing version")
    };
    assert_eq!(expected.modified, actual.modified);
    assert_eq!(expected.size, actual.size);
    assert_ne!(expected.hash, actual.hash);
    assert_eq!(
        buffer.save().unwrap(),
        Save::Conflict {
            expected,
            actual: DiskVersion::File(actual)
        }
    );
    assert_eq!(fs::read(fixture.0.join("edit")).unwrap(), b"two");
    assert_eq!(buffer.text(), Some("new one"));
}

#[test]
fn mtime_change_alone_and_oversize_disk_versions_conflict() {
    let fixture = Fixture::new();
    fixture.write("edit", "one");
    let mut buffer = fixture.open("edit", 4, 4);
    let DiskVersion::File(expected) = buffer.version() else {
        panic!("missing version")
    };
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    fs::File::options()
        .write(true)
        .open(fixture.0.join("edit"))
        .unwrap()
        .set_modified(time)
        .unwrap();
    assert_eq!(
        buffer.save().unwrap(),
        Save::Conflict {
            expected,
            actual: DiskVersion::File(super::buffer::Version {
                modified: time,
                ..expected
            }),
        }
    );

    fixture.write("edit", "too big");
    let actual = fixture.open("edit", 4, 4).version();
    assert!(matches!(actual, DiskVersion::TooLarge { size: 7, .. }));
    assert_eq!(buffer.save().unwrap(), Save::Conflict { expected, actual });
    assert_eq!(fs::read(fixture.0.join("edit")).unwrap(), b"too big");
}

#[test]
fn saves_preserve_crlf_and_both_trailing_newline_states() {
    let fixture = Fixture::new();
    for (name, original, expected) in [
        ("with-end", "one\r\ntwo\r\n", "one\r\nnew\r\ntwo\r\n"),
        ("no-end", "one\r\ntwo", "one\r\nnew\r\ntwo"),
        ("mixed", "one\r\ntwo\n", "one\r\nnew\r\ntwo\n"),
        ("lf", "one\ntwo", "one\nnew\ntwo"),
    ] {
        fixture.write(name, original);
        let mut buffer = fixture.open(name, 32, 4);
        let offset = original.find('t').unwrap();
        buffer.insert(offset, "new\n").unwrap();
        let Save::Saved(version) = buffer.save().unwrap() else {
            panic!("save failed")
        };
        assert_eq!(fs::read(fixture.0.join(name)).unwrap(), expected.as_bytes());
        assert_eq!(
            fixture.open(name, 32, 4).version(),
            DiskVersion::File(version)
        );
        assert_eq!(buffer.save().unwrap(), Save::Saved(version));
    }
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 4);
}

#[cfg(unix)]
#[test]
fn save_keeps_mode_bits() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    fixture.write("mode", "old");
    let path = fixture.0.join("mode");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o751)).unwrap();
    let mut buffer = fixture.open("mode", 32, 4);
    buffer.insert(0, "new ").unwrap();
    assert!(matches!(buffer.save().unwrap(), Save::Saved(_)));
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o751
    );
}

#[test]
fn oversized_utf8_invalid_utf8_and_binary_are_distinct_read_only_states() {
    let fixture = Fixture::new();
    fixture.write("size", "aé");
    fixture.write("invalid", [0xc3, b'x']);
    fixture.write("binary", b"x\0y");
    for (name, cap, reason) in [
        ("size", 2, ReadOnly::TooLarge),
        ("invalid", 8, ReadOnly::InvalidUtf8),
        ("binary", 8, ReadOnly::Binary),
    ] {
        let mut buffer = fixture.open(name, cap, 4);
        assert_eq!(buffer.read_only(), Some(reason));
        assert_eq!(buffer.text(), None);
        assert_eq!(buffer.insert(0, "new"), Err(EditError::ReadOnly(reason)));
        assert!(buffer.save().is_err());
    }
    assert_eq!(fixture.open("size", 3, 4).text(), Some("aé"));
}

#[test]
fn character_edits_batch_typing_and_bound_history() {
    let fixture = Fixture::new();
    fixture.write("edit", "é");
    let mut buffer = fixture.open("edit", 12, 2);
    buffer.insert(1, "日").unwrap();
    buffer.insert(2, "x").unwrap();
    assert_eq!(buffer.text(), Some("é日x"));
    assert!(buffer.undo());
    assert_eq!(buffer.text(), Some("é"));
    assert!(buffer.redo());
    buffer.delete(2..3).unwrap();
    buffer.delete(1..2).unwrap();
    assert!(buffer.undo());
    assert_eq!(buffer.text(), Some("é日x"));
    buffer.end_typing();
    buffer.insert(0, "_").unwrap();
    assert!(!buffer.redo());
    buffer.end_typing();
    buffer.insert(0, "_").unwrap();
    assert!(buffer.undo());
    assert!(buffer.undo());
    assert!(!buffer.undo());
    assert_eq!(buffer.insert(30, "x"), Err(EditError::Range));
    assert_eq!(buffer.insert(0, "too much text"), Err(EditError::TooLarge));
}

#[test]
fn find_and_replace_select_case_and_word_boundaries() {
    let fixture = Fixture::new();
    fixture.write("edit", "É é écho _é É!");
    let mut buffer = fixture.open("edit", 64, 4);
    let whole = Find {
        whole_word: true,
        ..Find::default()
    };
    assert_eq!(buffer.find("é", whole), vec![0..1, 2..3, 12..13]);
    assert_eq!(
        buffer.find(
            "é",
            Find {
                case_sensitive: true,
                ..whole
            }
        ),
        vec![2..3]
    );
    assert_eq!(buffer.find("é", Find::default()).len(), 5);
    assert!(buffer.find("", whole).is_empty());
    assert_eq!(buffer.replace_all("é", "ø", whole).unwrap(), 3);
    assert_eq!(buffer.text(), Some("ø ø écho _é ø!"));
    assert!(buffer.undo());
    assert_eq!(buffer.text(), Some("É é écho _é É!"));
    assert!(buffer.redo());
    assert_eq!(buffer.text(), Some("ø ø écho _é ø!"));
}

#[test]
fn line_deletion_handles_crlf_and_unterminated_last_line() {
    let fixture = Fixture::new();
    fixture.write("edit", "first\r\nsecond\r\nlast");
    let mut buffer = fixture.open("edit", 64, 4);
    assert_eq!(buffer.delete(6..7), Err(EditError::Range));
    buffer.delete_line(8).unwrap();
    assert_eq!(buffer.text(), Some("first\r\nlast"));
    buffer.delete_line(11).unwrap();
    assert_eq!(buffer.text(), Some("first"));
    assert!(buffer.undo());
    assert_eq!(buffer.text(), Some("first\r\nlast"));
}

#[test]
fn vim_and_emacs_map_only_supported_editor_actions() {
    let normal = Vim::default();
    assert_eq!(
        normal.key(Key::Text('h')).1,
        Some(Action::Move(Motion::Left))
    );
    let (pending, action) = normal.key(Key::Text('d'));
    assert_eq!(action, None);
    assert_eq!(
        pending.key(Key::Text('d')),
        (normal, Some(Action::DeleteLine))
    );
    assert_eq!(pending.key(Key::Escape), (normal, None));
    assert_eq!(normal.key(Key::Text('u')).1, Some(Action::Undo));
    assert_eq!(normal.key(Key::Ctrl('r')).1, Some(Action::Redo));
    let (insert, _) = normal.key(Key::Text('i'));
    assert_eq!(insert.mode, VimMode::Insert);
    assert_eq!(insert.key(Key::Text('é')).1, Some(Action::Insert('é')));
    assert_eq!(insert.key(Key::Escape), (normal, None));
    let (visual, _) = normal.key(Key::Text('v'));
    assert_eq!(visual.mode, VimMode::Visual);
    assert_eq!(
        visual.key(Key::Text('l')).1,
        Some(Action::Extend(Motion::Right))
    );
    assert_eq!(
        keymap::emacs(Key::Ctrl('f')),
        Some(Action::Move(Motion::Right))
    );
    assert_eq!(
        keymap::emacs(Key::CtrlShiftBackspace),
        Some(Action::DeleteLine)
    );
    assert_eq!(keymap::emacs(Key::Ctrl('/')), Some(Action::Undo));
    assert_eq!(keymap::emacs(Key::Ctrl('?')), Some(Action::Redo));
    assert_eq!(keymap::emacs(Key::Ctrl('x')), None);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn opened_directory_operations_stay_anchored_after_path_replacement() {
    use std::ffi::OsStr;
    use std::io::{Read, Write};

    let fixture = Fixture::new();
    let outside = Fixture::new();
    fs::create_dir(fixture.0.join("folder")).unwrap();
    fixture.write("folder/inside", "inside");
    outside.write("outside", "outside");

    let root = fixture.root();
    let directory = root.directory(Path::new("folder")).unwrap();
    fs::rename(fixture.0.join("folder"), fixture.0.join("moved")).unwrap();
    std::os::unix::fs::symlink(&outside.0, fixture.0.join("folder")).unwrap();

    let mut entries = Vec::new();
    directory
        .visit(|name, _| entries.push(name.to_owned()))
        .unwrap();
    assert_eq!(entries, ["inside"]);
    let mut contents = String::new();
    directory
        .open_file(OsStr::new("inside"))
        .unwrap()
        .read_to_string(&mut contents)
        .unwrap();
    assert_eq!(contents, "inside");
    let temp = OsStr::new("temp");
    directory
        .create_file(temp)
        .unwrap()
        .write_all(b"new")
        .unwrap();
    directory.rename(temp, OsStr::new("inside")).unwrap();
    assert_eq!(fs::read(fixture.0.join("moved/inside")).unwrap(), b"new");
    assert!(!outside.0.join("temp").exists());
    assert!(!outside.0.join("inside").exists());
    assert!(root.directory(Path::new("folder")).is_err());
}

#[test]
fn finds_line_breaks_in_both_styles_without_rewriting_mixed_endings() {
    let fixture = Fixture::new();
    fixture.write("mixed", "a\r\nb\nc");
    let mut buffer = fixture.open("mixed", 32, 4);
    assert_eq!(buffer.find("\n", Find::default()), vec![1..3, 4..5]);
    assert_eq!(
        buffer.replace_all("b\nc", "B\nC", Find::default()).unwrap(),
        1
    );
    assert_eq!(buffer.text(), Some("a\r\nB\r\nC"));
}
