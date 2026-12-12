use super::*;
use std::fs;
use std::sync::Barrier;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let dir = std::env::temp_dir().join(format!(
                "axio-organize-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("{error}"),
            }
        }
    }

    fn path(&self) -> PathBuf {
        self.0.join("organization.json")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn thread(path: &str, activity: u64) -> Thread<'_> {
    Thread {
        path: Path::new(path),
        last_activity: UNIX_EPOCH + Duration::from_secs(activity),
    }
}

fn project<'a>(key: &'a str, threads: &'a [Thread<'a>]) -> Project<'a> {
    Project {
        key: Path::new(key),
        threads,
    }
}

const fn ix(project: usize, thread: usize) -> CatalogIndex {
    CatalogIndex { project, thread }
}

#[test]
fn kept_sessions_outside_the_loaded_page_are_requested_and_reported() {
    let mut store = Store::default();
    let category = store.create_category("Plans", None, 0).unwrap();
    store
        .set_pinned(Path::new("old/pinned.jsonl"), true)
        .unwrap();
    store
        .set_archived(Path::new("old/archive.jsonl"), true)
        .unwrap();
    store
        .categorize(Path::new("old/categorized.jsonl"), Some(category))
        .unwrap();
    store.settle(Path::new("old/settled.jsonl")).unwrap();

    let kept: Vec<_> = store
        .kept_ids()
        .map(|session| session.id.to_str().unwrap())
        .collect();
    assert_eq!(kept, ["archive", "categorized", "pinned"]);

    let partial = [
        thread("other/pinned.jsonl", 1),
        thread("old/archive.jsonl", 0),
    ];
    let view = store.groups(&[project("/one", &partial)], Filter::default(), |_| true);
    assert!(view.pinned.is_empty());
    assert_eq!(
        view.missing
            .iter()
            .map(|session| session.id)
            .collect::<Vec<_>>(),
        [OsStr::new("categorized"), OsStr::new("pinned")]
    );

    let loaded = [partial[0], partial[1], thread("old/pinned.jsonl", 0)];
    let view = store.groups(&[project("/one", &loaded)], Filter::default(), |_| true);
    assert_eq!(view.pinned[0].index, ix(0, 2));
    assert_eq!(view.missing.len(), 1);
    assert_eq!(view.missing[0].id, "categorized");
    assert_eq!(
        view.missing[0].path_hint,
        Path::new("old/categorized.jsonl")
    );
}

#[test]
fn paths_are_hints_for_moves_and_disambiguate_equal_stems() {
    let file = Fixture::new();
    let old = Path::new("old/one.jsonl");
    let first = Path::new("new/one.jsonl");
    let second = Path::new("other/one.jsonl");
    Store::update(&file.path(), |store| store.set_pinned(old, true)).unwrap();
    let one = [thread("new/one.jsonl", 1)];
    Store::update(&file.path(), |store| {
        store.reconcile_paths(&[project("/one", &one)]);
        store.set_archived(second, true)
    })
    .unwrap();
    let (store, _) = Store::load(&file.path()).unwrap();
    let rows = [thread("new/one.jsonl", 1), thread("other/one.jsonl", 2)];
    let view = store.groups(&[project("/one", &rows)], Filter::default(), |_| true);
    assert_eq!(view.pinned[0].index, ix(0, 0));
    assert!(view.missing.is_empty());
    let archived = store.groups(
        &[project("/one", &rows)],
        Filter {
            archive: Archive::Archived,
            ..Filter::default()
        },
        |_| true,
    );
    assert_eq!(archived.projects[0].groups[0].rows[0].index, ix(0, 1));
    assert_eq!(store.kept_ids().next().unwrap().path_hint, first);

    let ambiguous = [thread("moved/one.jsonl", 1), thread("another/one.jsonl", 2)];
    let view = store.groups(&[project("/one", &ambiguous)], Filter::default(), |_| true);
    assert!(view.pinned.is_empty());
    assert_eq!(view.missing.len(), 2);
}

#[test]
fn pruning_after_a_complete_scan_frees_slots_without_touching_live_entries() {
    let mut store = Store::default();
    let id = Path::new("live.jsonl");
    store.set_pinned(id, true).unwrap();
    for n in 1..MAX_ENTRIES {
        store
            .settle(Path::new(&format!("orphan-{n}.jsonl")))
            .unwrap();
    }
    assert_eq!(
        store.settle(Path::new("new.jsonl")),
        Err(ChangeError::TooManyEntries)
    );
    assert_eq!(store.prune(|session| session.id == "live"), MAX_ENTRIES - 1);
    store.settle(Path::new("new.jsonl")).unwrap();
    assert_eq!(store.kept_ids().next().unwrap().path_hint, id);
}

#[test]
fn byte_limit_refuses_the_transaction_and_category_names_count_utf8_bytes() {
    let file = Fixture::new();
    let path = file.path();
    Store::update(&path, |store| {
        store.create_category(&"é".repeat(128), None, 0)
    })
    .unwrap();
    let before = fs::read(&path).unwrap();
    assert!(matches!(
        Store::update(&path, |store| store.create_category(
            &"é".repeat(129),
            None,
            0
        )),
        Err(UpdateError::Change(ChangeError::CategoryNameTooLong))
    ));
    assert!(matches!(
        Store::update(&path, |store| {
            let folder = "x".repeat(200);
            for n in 1..MAX_ENTRIES {
                store.set_archived(Path::new(&format!("{folder}/{folder}-{n}.jsonl")), true)?;
            }
            Ok(())
        }),
        Err(UpdateError::TooLarge)
    ));
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(fs::read_dir(&file.0).unwrap().count(), 2);
}

#[test]
fn concurrent_transactions_keep_both_edits() {
    let file = Fixture::new();
    let path = file.path();
    let ready = Barrier::new(2);
    std::thread::scope(|scope| {
        for id in ["first.jsonl", "second.jsonl"] {
            let path = &path;
            let ready = &ready;
            scope.spawn(move || {
                ready.wait();
                Store::update(path, |store| store.set_pinned(Path::new(id), true)).unwrap();
            });
        }
    });
    let (store, warning) = Store::load(&path).unwrap();
    assert!(warning.is_none());
    assert_eq!(store.kept_ids().count(), 2);
}

#[test]
fn catalog_indexes_preserve_project_order_pins_collapse_and_category_groups() {
    let file = Fixture::new();
    let rows1 = [
        thread("a.jsonl", 1),
        thread("b.jsonl", 2),
        thread("c.jsonl", 3),
    ];
    let rows2 = [
        thread("d.jsonl", 4),
        thread("e.jsonl", 5),
        thread("f.jsonl", 5),
    ];
    let rows3 = [thread("g.jsonl", 0)];
    let projects = [
        project("/one", &rows1),
        project("/two", &rows2),
        project("/three", &rows3),
    ];
    let edit = Store::update(&file.path(), |store| {
        let root = store.create_category("Plans", None, 0)?;
        let child = store.create_category("Next", Some(root), 0)?;
        store.set_project_pinned(Path::new("/two"), true)?;
        store.set_project_collapsed(Path::new("/one"), true)?;
        store.set_pinned(Path::new("a.jsonl"), true)?;
        store.categorize(Path::new("b.jsonl"), Some(child))?;
        store.categorize(Path::new("d.jsonl"), Some(child))?;
        Ok((root, child))
    })
    .unwrap();
    let (root, child) = edit.value;
    let (store, _) = Store::load(&file.path()).unwrap();
    let view = store.groups(&projects, Filter::default(), |_| true);
    assert_eq!(view.pinned[0].index, ix(0, 0));
    assert_eq!(
        view.projects.iter().map(|p| p.index).collect::<Vec<_>>(),
        [1, 0, 2]
    );
    assert!(view.projects[0].pinned);
    assert_eq!(view.projects[0].groups[0].category, Some(root));
    assert_eq!(view.projects[0].groups[1].category, Some(child));
    assert_eq!(view.projects[0].groups[1].rows[0].index, ix(1, 0));
    assert_eq!(
        view.projects[0].groups[2]
            .rows
            .iter()
            .map(|r| r.index)
            .collect::<Vec<_>>(),
        [ix(1, 1), ix(1, 2)]
    );
    assert!(!view.projects[1].open);
    assert!(view.projects[1].groups.is_empty());
    let view = store.groups(
        &projects,
        Filter {
            expand_projects: true,
            ..Filter::default()
        },
        |index| index == ix(0, 1),
    );
    assert!(view.pinned.is_empty());
    assert_eq!(view.projects.len(), 1);
    assert!(view.projects[0].open);
    assert_eq!(view.projects[0].groups[1].rows[0].index, ix(0, 1));
}

#[test]
fn attention_keeps_the_most_severe_event_until_settled() {
    let id = Path::new("review.jsonl");
    let mut store = Store::default();
    store.set_attention(id, Attention::NeedsYou).unwrap();
    store.set_attention(id, Attention::UnreadResult).unwrap();
    assert_eq!(store.attention(id), Attention::NeedsYou);
    store.set_attention(id, Attention::Failed).unwrap();
    store.set_attention(id, Attention::UnreadResult).unwrap();
    assert_eq!(store.attention(id), Attention::Failed);
    store.settle(id).unwrap();
    assert_eq!(store.attention(id), Attention::Quiet);
}

#[test]
fn snooze_preserves_settled_and_past_deadlines_are_noops() {
    let id = Path::new("review.jsonl");
    let rows = [thread("review.jsonl", 0)];
    let catalog = [project("/one", &rows)];
    let mut store = Store::default();
    store.settle(id).unwrap();
    store.snooze_until(id, 20, 10).unwrap();
    store.snooze_until(id, 10, 10).unwrap();
    store.snooze_until(id, 5, 10).unwrap();
    let view = store.groups(&catalog, Filter::default(), |_| true);
    let row = view.projects[0].groups[0].rows[0];
    assert!(row.settled);
    assert_eq!(row.snoozed_until, Some(20));
}

#[test]
fn ticking_wakes_once_even_when_the_clock_goes_backwards() {
    let file = Fixture::new();
    let path = file.path();
    let id = Path::new("review.jsonl");
    Store::update(&path, |store| {
        store.snooze_until(id, 20, 10)?;
        store.set_attention(id, Attention::NeedsYou)?;
        store.set_attention(id, Attention::Quiet)
    })
    .unwrap();
    let (mut store, _) = Store::load(&path).unwrap();
    assert!(!store.tick(19));
    assert_eq!(store.attention(id), Attention::Quiet);
    let wake = Store::update(&path, |store| Ok(store.tick(20))).unwrap();
    assert!(wake.value);
    let (mut store, _) = Store::load(&path).unwrap();
    assert_eq!(store.attention(id), Attention::NeedsYou);
    assert!(!store.tick(18));
    assert_eq!(store.attention(id), Attention::NeedsYou);
    store.settle(id).unwrap();
    assert_eq!(store.attention(id), Attention::Quiet);
}

#[test]
fn deleting_a_root_promotes_children_and_only_unassigns_its_direct_threads() {
    let root_thread = Path::new("root.jsonl");
    let child_thread = Path::new("child.jsonl");
    let rows = [thread("root.jsonl", 1), thread("child.jsonl", 0)];
    let catalog = [project("/one", &rows)];
    let mut store = Store::default();
    let root = store.create_category("Root", None, 1).unwrap();
    let child = store.create_category("Child", Some(root), 0).unwrap();
    assert_eq!(
        store.create_category("Too deep", Some(child), 0),
        Err(ChangeError::CategoryDepth)
    );
    assert_eq!(
        store.move_category(root, Some(root), 0),
        Err(ChangeError::CategoryDepth)
    );
    store.categorize(root_thread, Some(root)).unwrap();
    store.categorize(child_thread, Some(child)).unwrap();
    store.delete_category(root).unwrap();
    assert_eq!(store.category(child).unwrap().parent, None);
    let view = store.groups(&catalog, Filter::default(), |_| true);
    assert_eq!(view.projects[0].groups[0].rows[0].index, ix(0, 1));
    assert_eq!(view.projects[0].groups[1].rows[0].index, ix(0, 0));
}

#[test]
fn recategorizing_clears_the_old_manual_order() {
    let a = Path::new("a.jsonl");
    let b = Path::new("b.jsonl");
    let rows = [thread("a.jsonl", 1), thread("b.jsonl", 2)];
    let catalog = [project("/one", &rows)];
    let mut store = Store::default();
    let old = store.create_category("Old", None, 0).unwrap();
    let new = store.create_category("New", None, 1).unwrap();
    store.categorize(a, Some(old)).unwrap();
    store.set_order(a, Some(0)).unwrap();
    store.categorize(b, Some(new)).unwrap();
    store.categorize(a, Some(new)).unwrap();
    let view = store.groups(&catalog, Filter::default(), |_| true);
    assert_eq!(view.projects[0].groups[0].rows[0].index, ix(0, 1));
}

#[test]
fn archived_pin_survives_reopen_and_returns_with_the_same_session_id() {
    let file = Fixture::new();
    let path = file.path();
    let id = Path::new("one.jsonl");
    Store::update(&path, |store| {
        store.set_pinned(id, true)?;
        store.set_archived(id, true)
    })
    .unwrap();
    let rows = [thread("one.jsonl", 1)];
    let catalog = [project("/one", &rows)];
    let (store, _) = Store::load(&path).unwrap();
    assert!(
        store
            .groups(&catalog, Filter::default(), |_| true)
            .pinned
            .is_empty()
    );
    let edit = Store::update(&path, |store| store.set_archived(id, false)).unwrap();
    assert_eq!(
        edit.store
            .groups(&catalog, Filter::default(), |_| true)
            .pinned[0]
            .index,
        ix(0, 0)
    );
}

#[test]
fn a_newer_version_stays_in_place_and_never_runs_an_update() {
    let file = Fixture::new();
    let path = file.path();
    let payload = br#"{"future":"fields","version":99}"#;
    fs::write(&path, payload).unwrap();
    let (empty, warning) = Store::load(&path).unwrap();
    assert_eq!(empty, Store::default());
    assert!(matches!(
        warning,
        Some(LoadWarning::ReadOnly(InvalidFile::UnsupportedVersion(99)))
    ));
    assert!(matches!(
        Store::update(&path, |_| -> Result<(), ChangeError> {
            panic!("read-only")
        }),
        Err(UpdateError::ReadOnly(InvalidFile::UnsupportedVersion(99)))
    ));
    assert_eq!(fs::read(&path).unwrap(), payload);
}

#[test]
fn malformed_typed_fixtures_are_preserved_byte_for_byte() {
    use serde_json::{Value, json};
    let file = Fixture::new();
    let path = file.path();
    Store::update(&path, |store| {
        let category = store.create_category("Good", None, 0)?;
        store.categorize(Path::new("one.jsonl"), Some(category))
    })
    .unwrap();
    let snapshot: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut missing_parent = snapshot.clone();
    missing_parent["categories"][0]["parent"] = json!(999);
    let mut missing_category = snapshot.clone();
    missing_category["threads"][0]["state"]["category"] = json!(999);
    let mut duplicate = snapshot.clone();
    duplicate["threads"]
        .as_array_mut()
        .unwrap()
        .push(snapshot["threads"][0].clone());
    for bytes in [
        b"{bad".to_vec(),
        serde_json::to_vec(&missing_parent).unwrap(),
        serde_json::to_vec(&missing_category).unwrap(),
        serde_json::to_vec(&duplicate).unwrap(),
    ] {
        fs::write(&path, &bytes).unwrap();
        let (empty, warning) = Store::load(&path).unwrap();
        assert_eq!(empty, Store::default());
        let Some(LoadWarning::Recovered(recovery)) = warning else {
            panic!("{warning:?}")
        };
        assert_eq!(recovery.reason, InvalidFile::Malformed);
        assert_eq!(fs::read(recovery.preserved_at).unwrap(), bytes);
        assert!(!path.exists());
    }
}

#[test]
fn load_cleans_only_this_stores_stale_temps() {
    let file = Fixture::new();
    let stale = file.0.join("organization.json.tmp.12.34");
    let current_format = file.0.join("organization.json.tmp");
    let other = file.0.join("other.json.tmp.12.34");
    let preserved = file.0.join("organization.json.invalid.12.34");
    for path in [&stale, &current_format, &other, &preserved] {
        fs::write(path, b"fixture").unwrap();
    }
    Store::load(&file.path()).unwrap();
    assert!(!stale.exists());
    assert!(!current_format.exists());
    assert!(other.exists());
    assert!(preserved.exists());
}

#[test]
fn oversized_input_stays_intact_and_entry_overflow_is_recovered() {
    let file = Fixture::new();
    let path = file.path();
    fs::File::create(&path)
        .unwrap()
        .set_len(disk::MAX_BYTES as u64 + 1)
        .unwrap();
    let (_, warning) = Store::load(&path).unwrap();
    assert!(matches!(
        warning,
        Some(LoadWarning::ReadOnly(InvalidFile::TooLarge))
    ));
    assert_eq!(
        fs::metadata(&path).unwrap().len(),
        disk::MAX_BYTES as u64 + 1
    );

    fs::remove_file(&path).unwrap();
    Store::update(&path, |store| {
        store.set_pinned(Path::new("one.jsonl"), true)
    })
    .unwrap();
    let mut payload: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let entry = payload["threads"][0].clone();
    payload["threads"] = serde_json::Value::Array(vec![entry; MAX_ENTRIES + 1]);
    fs::write(&path, serde_json::to_vec(&payload).unwrap()).unwrap();
    let (empty, warning) = Store::load(&path).unwrap();
    assert_eq!(empty, Store::default());
    assert!(matches!(
        warning,
        Some(LoadWarning::Recovered(Recovery {
            reason: InvalidFile::TooManyEntries,
            ..
        }))
    ));
}

#[cfg(unix)]
#[test]
fn symlinks_are_refused_and_native_unix_paths_round_trip_with_private_mode() {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{PermissionsExt, symlink};
    let file = Fixture::new();
    let target = file.0.join("target.json");
    let id = Path::new(OsStr::from_bytes(b"odd-\xff.jsonl"));
    Store::update(&target, |store| store.set_pinned(id, true)).unwrap();
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let (store, _) = Store::load(&target).unwrap();
    assert_eq!(store.kept_ids().next().unwrap().path_hint, id);
    symlink(&target, file.path()).unwrap();
    assert!(Store::load(&file.path()).is_err());
    assert!(matches!(
        Store::update(&file.path(), |_| Ok(())),
        Err(UpdateError::Load(_))
    ));
    assert!(file.path().is_symlink());
}

#[cfg(windows)]
#[test]
fn windows_unpaired_surrogates_round_trip_without_colliding() {
    use std::os::windows::ffi::OsStringExt;
    let file = Fixture::new();
    let mut paths = Vec::new();
    for surrogate in [0xd800, 0xd801] {
        let units = [vec![65, surrogate], ".jsonl".encode_utf16().collect()].concat();
        paths.push(PathBuf::from(OsString::from_wide(&units)));
    }
    Store::update(&file.path(), |store| {
        for path in &paths {
            store.set_pinned(path, true)?;
        }
        Ok(())
    })
    .unwrap();
    let (store, _) = Store::load(&file.path()).unwrap();
    assert_eq!(
        store
            .kept_ids()
            .map(|session| session.path_hint)
            .collect::<Vec<_>>(),
        paths.iter().map(PathBuf::as_path).collect::<Vec<_>>()
    );
}

#[test]
fn rename_retries_only_permission_denied_three_times() {
    use std::io;
    let mut calls = 0;
    let mut delays = Vec::new();
    disk::retry_rename(
        true,
        || {
            calls += 1;
            if calls == 4 {
                Ok(())
            } else {
                Err(io::ErrorKind::PermissionDenied.into())
            }
        },
        |delay| delays.push(delay),
    )
    .unwrap();
    assert_eq!(calls, 4);
    let mut sharing_calls = 0;
    disk::retry_rename(
        true,
        || {
            sharing_calls += 1;
            if sharing_calls == 1 {
                Err(io::Error::from_raw_os_error(32))
            } else {
                Ok(())
            }
        },
        |_| {},
    )
    .unwrap();
    assert_eq!(sharing_calls, 2);

    assert_eq!(delays, [5, 10, 20].map(Duration::from_millis));
    assert_eq!(
        disk::retry_rename(
            true,
            || Err(io::ErrorKind::NotFound.into()),
            |_| panic!("no retry")
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::NotFound,
    );
}

#[test]
fn a_directory_sync_failure_reports_a_committed_snapshot() {
    let file = Fixture::new();
    let path = file.path();
    let staged = file.0.join("staged");
    fs::write(&staged, b"published").unwrap();
    let status = disk::publish(&staged, &path, |_| {
        Err(std::io::Error::other("test sync failure"))
    })
    .unwrap();
    assert!(matches!(status, Durability::Unconfirmed(_)));
    assert_eq!(fs::read(&path).unwrap(), b"published");
    assert!(!staged.exists());
}

#[test]
fn category_moves_preserve_ids_and_validate_the_whole_subtree_depth() {
    let file = Fixture::new();
    let changes = Store::update(&file.path(), |store| {
        let first = store.create_category("First", None, 0)?;
        let second = store.create_category("Second", None, 1)?;
        let child = store.create_category("Child", Some(first), 5)?;
        assert_eq!(
            store.move_category(first, Some(second), 0),
            Err(ChangeError::CategoryDepth)
        );
        store.move_category(child, Some(second), 1)?;
        Ok((child, second))
    })
    .unwrap();
    let (child, second) = changes.value;
    let (store, _) = Store::load(&file.path()).unwrap();
    let category = store.category(child).unwrap();
    assert_eq!(category.parent, Some(second));
    assert_eq!(category.order, 1);
}

#[test]
fn settling_while_snoozed_clears_the_deadline_and_pending_attention() {
    let id = Path::new("thread.jsonl");
    let mut store = Store::default();
    store.snooze_until(id, 20, 0).unwrap();
    store.set_attention(id, Attention::Failed).unwrap();
    store.settle(id).unwrap();
    assert!(!store.tick(20));
    assert_eq!(store.attention(id), Attention::Quiet);
}
