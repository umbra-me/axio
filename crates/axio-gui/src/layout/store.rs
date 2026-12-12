//! Versioned layout files. A save writes a temporary file in the same
//! directory, flushes it, then renames it over the destination so a reader
//! never sees a half-written layout. Corrupt files move aside and recover
//! to a default window. A newer version stays in place and save refuses it.

use super::{
    Axis, DraftId, Layout, MAX_TABS, Node, Pane, PaneId, Tab, TabBody, TabId, VERSION, Window,
    WindowId, contains_pane, ratio_bp,
};
use crate::thread_id;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

/// A layout file larger than this is kept aside and not parsed.
pub const MAX_LAYOUT_BYTES: u64 = 1024 * 1024;

/// A restored layout with any removed threads and retired file-scoped drafts.
/// A recovery message may be present even when moving the file aside failed.
#[derive(Debug)]
pub struct Loaded {
    pub layout: Layout,
    pub emptied: Vec<String>,
    pub dropped_drafts: Vec<DraftId>,
    pub aside: Option<PathBuf>,
    pub error: Option<String>,
}

impl Loaded {
    fn fresh(error: String) -> Self {
        Self {
            layout: Layout::fresh(),
            emptied: Vec::new(),
            dropped_drafts: Vec::new(),
            aside: None,
            error: Some(error),
        }
    }
}

/// Atomically create a layout or replace a file of the current version.
/// To keep newer layouts intact, this refuses existing files whose version
/// cannot be verified as the current one.
pub fn save(path: &Path, layout: &Layout) -> io::Result<()> {
    let json = to_json(layout);
    if json.len() as u64 > MAX_LAYOUT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "layout is too large",
        ));
    }

    check_destination(path)?;
    let (temporary, mut file) = create_sibling(path, ".tmp")?;
    let written = file
        .write_all(json.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    let replaced = written.and_then(|()| fs::rename(&temporary, path));
    if replaced.is_err() {
        let _ = fs::remove_file(temporary);
    } else {
        sync_parent(path);
    }
    replaced
}

/// Restore a layout and clear references to threads that have disappeared.
/// Corrupt files are moved aside where possible, including oversized files.
/// A newer version returns a fresh layout and is left at its original path.
pub fn load(path: &Path, thread_exists: impl Fn(&str) -> bool) -> io::Result<Loaded> {
    clean_stale_temporaries(path, SystemTime::now());
    let bytes = read_bounded(path)?;
    let restored = from_json_bytes(&bytes);
    let loaded = match restored {
        Ok(mut loaded) => {
            loaded
                .emptied
                .extend(loaded.layout.blank_missing(thread_exists));
            loaded
        }
        Err(RestoreError::NewerVersion) => {
            Loaded::fresh(RestoreError::NewerVersion.message().into())
        }
        Err(RestoreError::Invalid(message)) => match preserve(path) {
            Ok(aside) => {
                let mut loaded = Loaded::fresh(message.into());
                loaded.aside = Some(aside);
                loaded
            }
            Err(error) => Loaded::fresh(format!(
                "{message}; could not move the layout aside: {error}"
            )),
        },
    };
    #[cfg(test)]
    loaded
        .layout
        .check()
        .expect("load returned an invalid layout");
    Ok(loaded)
}

fn read_bounded(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_LAYOUT_BYTES + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn check_destination(path: &Path) -> io::Result<()> {
    let bytes = match read_bounded(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let version = document(&bytes)
        .ok()
        .and_then(|value| value.get("version").and_then(Value::as_u64));
    if version == Some(u64::from(VERSION)) {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "cannot replace a layout with a different or unreadable version",
    ))
}

pub(crate) fn to_json(layout: &Layout) -> String {
    let windows: Vec<_> = layout.windows.iter().map(window_value).collect();
    let value = json!({
        "version": VERSION,
        "focused_window": layout.focused.get(),
        "next_id": layout.next_id,
        "windows": windows,
    });
    format!("{value}\n")
}

pub(crate) fn from_json(text: &str) -> Result<Layout, &'static str> {
    from_json_bytes(text.as_bytes())
        .map(|loaded| {
            #[cfg(test)]
            loaded
                .layout
                .check()
                .expect("JSON restored an invalid layout");
            loaded.layout
        })
        .map_err(RestoreError::message)
}

enum RestoreError {
    NewerVersion,
    Invalid(&'static str),
}

impl RestoreError {
    fn message(self) -> &'static str {
        match self {
            Self::NewerVersion => "This layout was saved by a newer version.",
            Self::Invalid(message) => message,
        }
    }
}

fn document(bytes: &[u8]) -> Result<Value, &'static str> {
    if bytes.len() as u64 > MAX_LAYOUT_BYTES {
        return Err("This layout file is too large.");
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "not utf-8")?;
    serde_json::from_str(text).map_err(|_| "not json")
}

fn from_json_bytes(bytes: &[u8]) -> Result<Loaded, RestoreError> {
    let value = document(bytes).map_err(RestoreError::Invalid)?;
    let root = object(&value).map_err(RestoreError::Invalid)?;
    let version = required_u64(root, "version").map_err(RestoreError::Invalid)?;
    match version.cmp(&u64::from(VERSION)) {
        std::cmp::Ordering::Greater => Err(RestoreError::NewerVersion),
        std::cmp::Ordering::Less => Err(RestoreError::Invalid("unsupported version")),
        std::cmp::Ordering::Equal => restore(root).map_err(RestoreError::Invalid),
    }
}

fn restore(root: &Map<String, Value>) -> Result<Loaded, &'static str> {
    let focused = WindowId::new(nonzero(required_u64(root, "focused_window")?)?);
    let next_id = required_u64(root, "next_id")?;
    let windows_value = root
        .get("windows")
        .and_then(Value::as_array)
        .ok_or("windows")?;
    if windows_value.is_empty() {
        return Err("windows");
    }
    let mut seen = BTreeSet::new();
    let mut windows = Vec::with_capacity(windows_value.len());
    for value in windows_value {
        windows.push(parse_window(value, &mut seen)?);
    }
    let mut layout = Layout {
        windows,
        focused,
        next_id,
    };
    if !layout.windows.iter().any(|window| window.id == focused) {
        return Err("focused window");
    }
    for window in &layout.windows {
        if !contains_pane(&window.root, window.focused_pane) {
            return Err("focused pane");
        }
    }
    let mut emptied = Vec::new();
    let dropped_drafts = layout.enforce_bounds(&mut emptied);
    layout.repair_next_id(&seen);
    Ok(Loaded {
        layout,
        emptied,
        dropped_drafts,
        aside: None,
        error: None,
    })
}

fn parse_window(value: &Value, seen: &mut BTreeSet<u64>) -> Result<Window, &'static str> {
    let obj = object(value)?;
    let id = WindowId::new(fresh_id(required_u64(obj, "id")?, seen)?);
    let focused_pane = PaneId::new(nonzero(required_u64(obj, "focused_pane")?)?);
    let draft_id = DraftId::new(fresh_id(required_u64(obj, "draft_id")?, seen)?);
    let root = parse_node(obj.get("root").ok_or("root")?, seen, 0)?;
    Ok(Window {
        id,
        root,
        focused_pane,
        draft_id,
    })
}

fn parse_node(value: &Value, seen: &mut BTreeSet<u64>, depth: usize) -> Result<Node, &'static str> {
    if depth > 128 {
        return Err("too deep");
    }
    let obj = object(value)?;
    match obj.get("type").and_then(Value::as_str).ok_or("type")? {
        "pane" => {
            let id = PaneId::new(fresh_id(required_u64(obj, "id")?, seen)?);
            let tabs_value = obj.get("tabs").and_then(Value::as_array).ok_or("tabs")?;
            if tabs_value.is_empty() || tabs_value.len() > MAX_TABS {
                return Err("tabs");
            }
            let mut tabs = Vec::with_capacity(tabs_value.len());
            for tab in tabs_value {
                tabs.push(parse_tab(tab, seen)?);
            }
            let active = required_u64(obj, "active")?;
            let active = usize::try_from(active).map_err(|_| "active")?;
            if active >= tabs.len() {
                return Err("active");
            }
            Ok(Node::Pane(Pane { id, tabs, active }))
        }
        "split" => {
            let axis = match obj.get("axis").and_then(Value::as_str).ok_or("axis")? {
                "horizontal" => Axis::Horizontal,
                "vertical" => Axis::Vertical,
                _ => return Err("axis"),
            };
            let ratio = obj.get("ratio").ok_or("ratio")?;
            let ratio_bp = ratio_bp(ratio.as_f64().ok_or("ratio")?);
            let first = parse_node(obj.get("first").ok_or("first")?, seen, depth + 1)?;
            let second = parse_node(obj.get("second").ok_or("second")?, seen, depth + 1)?;
            Ok(Node::Split {
                axis,
                ratio_bp,
                first: Box::new(first),
                second: Box::new(second),
            })
        }
        _ => Err("type"),
    }
}

fn parse_tab(value: &Value, seen: &mut BTreeSet<u64>) -> Result<Tab, &'static str> {
    let obj = object(value)?;
    let id = TabId::new(fresh_id(required_u64(obj, "id")?, seen)?);
    let thread = obj.get("thread").ok_or("thread")?;
    let body = match thread {
        Value::Null => TabBody::Empty,
        Value::String(text) if thread_id::is_valid(text) => TabBody::Thread(text.clone()),
        _ => return Err("thread"),
    };
    Ok(Tab { id, body })
}

fn window_value(window: &Window) -> Value {
    json!({
        "id": window.id.get(),
        "focused_pane": window.focused_pane.get(),
        "draft_id": window.draft_id.get(),
        "root": node_value(&window.root),
    })
}

fn node_value(node: &Node) -> Value {
    match node {
        Node::Pane(pane) => {
            let tabs: Vec<_> = pane
                .tabs
                .iter()
                .map(|tab| {
                    let thread = match &tab.body {
                        TabBody::Empty => None,
                        TabBody::Thread(id) => Some(id.as_str()),
                    };
                    json!({ "id": tab.id.get(), "thread": thread })
                })
                .collect();
            json!({
                "type": "pane",
                "id": pane.id.get(),
                "active": pane.active,
                "tabs": tabs,
            })
        }
        Node::Split {
            axis,
            ratio_bp,
            first,
            second,
        } => json!({
            "type": "split",
            "axis": match axis {
                Axis::Horizontal => "horizontal",
                Axis::Vertical => "vertical",
            },
            "ratio": f64::from(*ratio_bp) / 10_000.0,
            "first": node_value(first),
            "second": node_value(second),
        }),
    }
}

fn object(value: &Value) -> Result<&Map<String, Value>, &'static str> {
    value.as_object().ok_or("not an object")
}

fn required_u64(obj: &Map<String, Value>, key: &str) -> Result<u64, &'static str> {
    obj.get(key).and_then(Value::as_u64).ok_or("field")
}

fn nonzero(id: u64) -> Result<u64, &'static str> {
    if id == 0 { Err("id") } else { Ok(id) }
}

fn fresh_id(id: u64, seen: &mut BTreeSet<u64>) -> Result<u64, &'static str> {
    let id = nonzero(id)?;
    if seen.insert(id) {
        Ok(id)
    } else {
        Err("duplicate id")
    }
}

fn preserve(path: &Path) -> io::Result<PathBuf> {
    let (aside, reserved) = create_sibling(path, ".aside")?;
    drop(reserved);
    if let Err(error) = fs::rename(path, &aside) {
        let _ = fs::remove_file(&aside);
        return Err(error);
    }
    sync_parent(path);
    Ok(aside)
}

fn create_sibling(path: &Path, suffix: &str) -> io::Result<(PathBuf, File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let mut candidate = if suffix == ".aside" {
        sibling(path, suffix)
    } else {
        sibling(
            path,
            &format!("{suffix}.{pid}.{}", NEXT.fetch_add(1, Ordering::Relaxed)),
        )
    };
    loop {
        match File::create_new(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
                candidate = sibling(path, &format!("{suffix}.{pid}.{sequence}"));
            }
            Err(error) => return Err(error),
        }
    }
}

fn clean_stale_temporaries(path: &Path, now: SystemTime) {
    // A reader may run alongside a writer. Only remove abandoned files
    // old enough that they could not belong to a normal save in progress.
    const STALE_AGE: Duration = Duration::from_secs(24 * 60 * 60);
    let prefix = sibling(path, ".tmp.");
    let Some(prefix) = prefix.file_name() else {
        return;
    };
    let parent = parent_directory(path);
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name
            .as_encoded_bytes()
            .starts_with(prefix.as_encoded_bytes())
        {
            continue;
        }
        if let Ok(meta) = entry.metadata()
            && meta.is_file()
            && !meta.file_type().is_symlink()
            && meta
                .modified()
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age >= STALE_AGE)
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn parent_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn sync_parent(_path: &Path) {
    #[cfg(unix)]
    if let Ok(file) = File::open(parent_directory(_path)) {
        let _ = file.sync_all();
    }
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path
        .file_name()
        .unwrap_or_else(|| std::ffi::OsStr::new("layout"))
        .to_os_string();
    name.push(suffix);
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(name),
        _ => PathBuf::from(name),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::layout::{Axis, Layout, TabBody};
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(in crate::layout) struct Tmp(PathBuf);

    impl Tmp {
        pub(in crate::layout) fn new() -> Tmp {
            static N: AtomicU64 = AtomicU64::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("axio-layout-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Tmp(path)
        }

        pub(in crate::layout) fn file(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_missing_thread_becomes_an_empty_pane() {
        let tmp = Tmp::new();
        let path = tmp.file("layout.json");
        let mut layout = Layout::fresh();
        let window = layout.focused_window();
        let kept = layout.focused_pane(window).unwrap();
        layout.open_thread(window, kept, "kept").unwrap();
        let gone = layout.split(window, kept, Axis::Horizontal, 0.5).unwrap();
        layout.open_thread(window, gone, "gone").unwrap();
        save(&path, &layout).unwrap();

        let loaded = load(&path, |id| id == "kept").unwrap();
        assert!(loaded.error.is_none());
        assert!(loaded.aside.is_none());
        assert_eq!(loaded.emptied, vec!["gone".to_string()]);
        assert_eq!(loaded.layout.thread_ids(), vec!["kept".to_string()]);
        let tabs = loaded.layout.tabs(window, gone).unwrap();
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].body, TabBody::Empty);
        assert!(loaded.layout.pane_order(window).unwrap().contains(&gone));
    }

    #[test]
    fn a_corrupt_file_is_kept_aside_and_the_layout_is_fresh() {
        let tmp = Tmp::new();
        let path = tmp.file("layout.json");
        let bytes = b"{not json";
        fs::write(&path, bytes).unwrap();
        #[cfg(unix)]
        let original = fs::metadata(&path).unwrap();
        let loaded = load(&path, |_| true).unwrap();
        assert_eq!(loaded.layout, Layout::fresh());
        assert_eq!(loaded.error.as_deref(), Some("not json"));
        let aside = loaded.aside.expect("aside path");
        assert_eq!(fs::read(&aside).unwrap(), bytes);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(fs::metadata(&aside).unwrap().ino(), original.ino());
        }
        assert!(!path.exists());
        assert!(!path.with_extension("tmp").exists());
        assert!(!sibling(&path, ".tmp").exists());
    }

    #[test]
    fn an_older_unsupported_version_is_moved_aside() {
        let tmp = Tmp::new();
        let path = tmp.file("layout.json");
        fs::write(&path, b"{\"version\":0}\n").unwrap();
        let loaded = load(&path, |_| true).unwrap();
        assert_eq!(loaded.layout, Layout::fresh());
        assert_eq!(
            fs::read(sibling(&path, ".aside")).unwrap(),
            b"{\"version\":0}\n"
        );
    }

    #[test]
    fn save_replaces_a_file_and_leaves_no_temporary() {
        let tmp = Tmp::new();
        let path = tmp.file("layout.json");
        let first = Layout::fresh();
        save(&path, &first).unwrap();
        let mut second = Layout::fresh();
        second.new_window().unwrap();
        save(&path, &second).unwrap();
        assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 1);
        let loaded = load(&path, |_| true).unwrap();
        assert_eq!(loaded.layout, second);
        assert!(loaded.error.is_none());
    }

    #[test]
    fn restore_drops_windows_and_panes_past_the_bounds() {
        let mut windows = Vec::new();
        for id in 1..=17 {
            windows.push(serde_json::json!({
                "id": id,
                "focused_pane": 100 + id,
                "draft_id": 200 + id,
                "root": {
                    "type": "pane",
                    "id": 100 + id,
                    "active": 0,
                    "tabs": [{"id": 300 + id, "thread": null}]
                }
            }));
        }
        let value = serde_json::json!({
            "version": 1,
            "focused_window": 17,
            "next_id": 1000,
            "windows": windows,
        });
        let tmp = Tmp::new();
        let path = tmp.file("bounded.json");
        fs::write(&path, value.to_string()).unwrap();
        let loaded = load(&path, |_| true).unwrap();
        assert_eq!(loaded.dropped_drafts, [DraftId::new(217)]);
        let layout = loaded.layout;
        layout.check().unwrap();
        assert_eq!(layout.window_count(), 16);
        assert_eq!(layout.focused_window().get(), 1);
        assert!(!layout.windows().iter().any(|id| id.get() == 17));

        let mut node = pane_json(1);
        node["tabs"][0]["thread"] = json!("first-lost");
        for id in 2..=65 {
            node = serde_json::json!({
                "type": "split",
                "axis": "horizontal",
                "ratio": 0.5,
                "first": node,
                "second": {
                    "type": "pane",
                    "id": id,
                    "active": 0,
                    "tabs": [{"id": 1_000 + id, "thread": format!("lost-{id}")}],
                },
            });
        }
        let wide = serde_json::json!({
            "version": 1,
            "focused_window": 2_000,
            "next_id": 5_000,
            "windows": [{
                "id": 2_000,
                "focused_pane": 1,
                "draft_id": 2_001,
                "root": node,
            }],
        });
        fs::write(&path, wide.to_string()).unwrap();
        let loaded = load(&path, |_| true).unwrap();
        assert_eq!(loaded.emptied.len(), 65);
        assert_eq!(loaded.emptied.first().unwrap(), "first-lost");
        assert_eq!(loaded.emptied.last().unwrap(), "lost-65");
        assert!(loaded.dropped_drafts.is_empty());
        let layout = loaded.layout;
        layout.check().unwrap();
        assert_eq!(layout.window_count(), 1);
        assert_eq!(layout.pane_count(layout.focused_window()).unwrap(), 1);
        assert_eq!(
            layout.draft_id(layout.focused_window()).unwrap().get(),
            2_001
        );
        assert!(layout.thread_ids().is_empty());
    }

    #[test]
    fn renumbered_drafts_do_not_reuse_retired_ids() {
        let mut value: Value = serde_json::from_str(&Layout::fresh().to_json()).unwrap();
        value["next_id"] = u64::MAX.into();
        value["focused_window"] = 100.into();
        value["windows"] = Value::Array(
            (0..=16)
                .map(|i| {
                    json!({
                        "id": 100 + i,
                        "focused_pane": 200 + i,
                        "draft_id": if i == 16 { 2 } else { 300 + i },
                        "root": pane_json(200 + i),
                    })
                })
                .collect(),
        );

        let loaded = from_json_bytes(value.to_string().as_bytes()).ok().unwrap();
        assert_eq!(loaded.dropped_drafts, [DraftId::new(2)]);
        let focus = loaded.layout.focused_window();
        assert_eq!(loaded.layout.windows()[0], focus);
        for window in loaded.layout.windows() {
            assert!(
                !loaded
                    .dropped_drafts
                    .contains(&loaded.layout.draft_id(window).unwrap())
            );
        }
        loaded.layout.check().unwrap();
    }

    #[test]
    fn a_ratio_outside_the_clamp_is_brought_inside() {
        let value = serde_json::json!({
            "version": 1,
            "focused_window": 1,
            "next_id": 10,
            "windows": [{
                "id": 1,
                "focused_pane": 2,
                "draft_id": 4,
                "root": {
                    "type": "split",
                    "axis": "horizontal",
                    "ratio": 2,
                    "first": {
                        "type": "pane",
                        "id": 2,
                        "active": 0,
                        "tabs": [{"id": 3, "thread": "kept"}]
                    },
                    "second": {
                        "type": "pane",
                        "id": 5,
                        "active": 0,
                        "tabs": [{"id": 6, "thread": null}]
                    }
                }
            }]
        });
        let layout = Layout::from_json(&value.to_string()).unwrap();
        assert_eq!(
            layout.splits(layout.focused_window()).unwrap()[0].ratio_bp,
            8_500
        );
    }

    #[test]
    fn save_leaves_an_existing_sibling_untouched() {
        let tmp = Tmp::new();
        let path = tmp.file("layout.json");
        let occupied = tmp.file("layout.json.tmp");
        fs::write(&occupied, b"another writer").unwrap();

        save(&path, &Layout::fresh()).unwrap();

        assert_eq!(fs::read(&occupied).unwrap(), b"another writer");
        assert_eq!(load(&path, |_| true).unwrap().layout, Layout::fresh());
    }

    #[test]
    fn recovery_preserves_older_backups() {
        let tmp = Tmp::new();
        let path = tmp.file("layout.json");
        fs::write(&path, b"first corrupt file").unwrap();
        let first = load(&path, |_| true).unwrap().aside.unwrap();
        fs::write(&path, b"second corrupt file").unwrap();
        let second = load(&path, |_| true).unwrap().aside.unwrap();

        assert_ne!(first, second);
        assert_eq!(fs::read(first).unwrap(), b"first corrupt file");
        assert_eq!(fs::read(second).unwrap(), b"second corrupt file");
    }

    #[test]
    fn large_numeric_ratios_still_clamp() {
        let mut layout = Layout::fresh();
        let window = layout.focused_window();
        let pane = layout.focused_pane(window).unwrap();
        layout.split(window, pane, Axis::Horizontal, 0.5).unwrap();
        let json = layout.to_json().replace("0.5", "1000000000000");
        let layout = Layout::from_json(&json).unwrap();
        assert_eq!(layout.splits(window).unwrap()[0].ratio_bp, 8_500);
    }

    #[test]
    fn duplicate_ids_are_corrupt() {
        let layout = Layout::fresh();
        let mut value: Value = serde_json::from_str(&layout.to_json()).unwrap();
        let windows = value.get_mut("windows").unwrap().as_array_mut().unwrap();
        windows.push(windows[0].clone());
        let err = Layout::from_json(&value.to_string()).unwrap_err();
        assert_eq!(err, "duplicate id");
    }

    #[test]
    fn file_size_boundary_and_invalid_bytes() {
        let tmp = Tmp::new();
        let path = tmp.file("layout.json");
        let mut bytes = Layout::fresh().to_json().into_bytes();
        bytes.resize(MAX_LAYOUT_BYTES as usize, b' ');
        fs::write(&path, &bytes).unwrap();
        let loaded = load(&path, |_| true).unwrap();
        assert!(loaded.error.is_none());
        loaded.layout.check().unwrap();

        bytes.push(b' ');
        fs::write(&path, &bytes).unwrap();
        let loaded = load(&path, |_| true).unwrap();
        assert_eq!(
            loaded.error.as_deref(),
            Some("This layout file is too large.")
        );
        assert_eq!(fs::read(loaded.aside.unwrap()).unwrap(), bytes);
        assert!(!path.exists());
        loaded.layout.check().unwrap();

        fs::write(&path, [0xff, 0x00]).unwrap();
        let loaded = load(&path, |_| true).unwrap();
        assert_eq!(loaded.error.as_deref(), Some("not utf-8"));
        assert_eq!(fs::read(loaded.aside.unwrap()).unwrap(), [0xff, 0x00]);
        loaded.layout.check().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn read_only_directory_still_returns_a_fresh_layout() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = Tmp::new();
        let path = tmp.file("layout.json");
        fs::write(&path, b"{broken").unwrap();
        let orig = fs::metadata(&tmp.0).unwrap().permissions();
        fs::set_permissions(&tmp.0, fs::Permissions::from_mode(0o500)).unwrap();
        let loaded = load(&path, |_| true);
        fs::set_permissions(&tmp.0, orig).unwrap();
        let loaded = loaded.unwrap();
        assert_eq!(loaded.layout, Layout::fresh());
        assert!(loaded.aside.is_none());
        assert!(loaded.error.unwrap().contains("could not move"));
        assert_eq!(fs::read(&path).unwrap(), b"{broken");
        loaded.layout.check().unwrap();
    }

    #[test]
    fn newer_file_stays_in_place_and_cannot_be_saved_over() {
        let tmp = Tmp::new();
        let path = tmp.file("layout.json");
        let bytes = br#"{"version":99,"new_field":true}"#;
        fs::write(&path, bytes).unwrap();
        let loaded = load(&path, |_| true).unwrap();
        assert_eq!(loaded.layout, Layout::fresh());
        assert!(loaded.aside.is_none());
        assert!(save(&path, &loaded.layout).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        loaded.layout.check().unwrap();
    }

    #[test]
    fn stale_temporary_files_are_scoped_to_the_layout() {
        use std::time::SystemTime;

        let tmp = Tmp::new();
        let path = tmp.file("layout.json");
        let stale = tmp.file("layout.json.tmp.123.1");
        let fresh = tmp.file("layout.json.tmp.123.2");
        let unrelated = tmp.file("other.json.tmp.123.1");
        for file in [&stale, &unrelated] {
            File::create(file)
                .unwrap()
                .set_modified(SystemTime::UNIX_EPOCH)
                .unwrap();
        }
        File::create(&fresh).unwrap();
        save(&path, &Layout::fresh()).unwrap();
        load(&path, |_| true).unwrap().layout.check().unwrap();
        assert!(!stale.exists());
        assert!(fresh.exists());
        assert!(unrelated.exists());
    }

    #[test]
    fn invalid_thread_references_are_corrupt() {
        for thread in [
            json!(""),
            json!(17),
            json!("bad.id"),
            json!("a".repeat(129)),
        ] {
            let mut value: Value = serde_json::from_str(&Layout::fresh().to_json()).unwrap();
            value["windows"][0]["root"]["tabs"][0]["thread"] = thread;
            assert_eq!(Layout::from_json(&value.to_string()).unwrap_err(), "thread");
        }
    }

    #[test]
    fn rejects_excessive_depth_and_cross_window_focus() {
        let deep = format!(
            r#"{{"version":1,"focused_window":1,"next_id":10,"windows":[{{"id":1,"draft_id":4,"focused_pane":2,"root":{}null{}}}]}}"#,
            r#"{"type":"split","first":"#.repeat(129),
            r#","axis":"horizontal","ratio":0.5,"second":null}"#.repeat(129),
        );
        assert_eq!(Layout::from_json(&deep).unwrap_err(), "not json");

        let mut layout = Layout::fresh();
        let other = layout.new_window().unwrap();
        let mut value: Value = serde_json::from_str(&layout.to_json()).unwrap();
        value["windows"][0]["focused_pane"] = json!(layout.focused_pane(other).unwrap().get());
        assert_eq!(
            Layout::from_json(&value.to_string()).unwrap_err(),
            "focused pane"
        );
    }

    #[test]
    fn mutations_of_saved_json_restore_a_valid_layout() {
        let tmp = Tmp::new();
        let mut layout = Layout::fresh();
        let window = layout.focused_window();
        let pane = layout.focused_pane(window).unwrap();
        layout
            .open_thread(window, pane, "1733970000123-42")
            .unwrap();
        layout.split(window, pane, Axis::Horizontal, 0.15).unwrap();
        layout.new_window().unwrap();
        let saved = layout.to_json().into_bytes();
        for (case, index) in (0..saved.len()).step_by(4).enumerate() {
            let path = tmp.file(&format!("mutation-{case}.json"));
            let mut mutated = saved.clone();
            if case % 3 == 0 {
                mutated.truncate(index);
            } else {
                mutated[index] = [b'0', b'"', b'}', 0xff][case % 4];
            }
            fs::write(&path, mutated).unwrap();
            let loaded = load(&path, |id| id == "1733970000123-42").unwrap();
            loaded.layout.check().unwrap();
        }
    }

    fn pane_json(id: u64) -> Value {
        serde_json::json!({
            "type": "pane",
            "id": id,
            "active": 0,
            "tabs": [{"id": 1_000 + id, "thread": null}]
        })
    }

    #[test]
    fn a_missing_file_is_an_io_error() {
        let tmp = Tmp::new();
        let err = load(&tmp.file("missing.json"), |_| true).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(!sibling(&tmp.file("missing.json"), ".aside").exists());
    }
}
