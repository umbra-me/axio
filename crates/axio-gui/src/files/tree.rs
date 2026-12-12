pub(crate) use super::root::Kind;
use super::root::{ProjectRoot, relative};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Flags {
    pub(crate) hidden: bool,
    pub(crate) ignored: bool,
}

pub(crate) struct Entry {
    pub(crate) path: PathBuf,
    pub(crate) kind: Kind,
    pub(crate) flags: Flags,
}

pub(crate) struct Listing {
    pub(crate) entries: Vec<Entry>,
    pub(crate) more: bool,
}

/// Changes supplied by the caller in filesystem event order.
pub(crate) enum Change {
    Renamed { from: PathBuf, to: PathBuf },
    Deleted(PathBuf),
}

impl Change {
    fn from(&self) -> &Path {
        match self {
            Self::Renamed { from, .. } | Self::Deleted(from) => from,
        }
    }

    fn remap(&self, path: &Path) -> Option<PathBuf> {
        let Ok(suffix) = path.strip_prefix(self.from()) else {
            return Some(path.to_path_buf());
        };
        match self {
            Self::Renamed { to, .. } if suffix.as_os_str().is_empty() => Some(to.clone()),
            Self::Renamed { to, .. } => Some(to.join(suffix)),
            Self::Deleted(_) => None,
        }
    }

    fn normalized(&self) -> io::Result<Self> {
        fn child(path: &Path) -> io::Result<PathBuf> {
            let path = relative(path)?;
            if path.as_os_str().is_empty() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            Ok(path)
        }

        match self {
            Self::Renamed { from, to } => Ok(Self::Renamed {
                from: child(from)?,
                to: child(to)?,
            }),
            Self::Deleted(from) => Ok(Self::Deleted(child(from)?)),
        }
    }
}

pub(crate) struct Tree {
    root: ProjectRoot,
    cap: usize,
    loaded: BTreeMap<PathBuf, Listing>,
    expanded: BTreeSet<PathBuf>,
    revealed: Option<PathBuf>,
}

impl Tree {
    pub(crate) fn new(root: ProjectRoot, cap: usize) -> Self {
        Self {
            root,
            cap,
            loaded: BTreeMap::new(),
            expanded: BTreeSet::new(),
            revealed: None,
        }
    }

    pub(crate) fn loaded(&self, path: &Path) -> Option<&Listing> {
        self.loaded.get(path)
    }

    pub(crate) fn reveal(
        &mut self,
        path: &Path,
        classify: impl Fn(&Path) -> Flags,
    ) -> io::Result<()> {
        let path = relative(path)?;
        let mut listings = Vec::new();
        for ancestor in path.ancestors().skip(1) {
            let listing = self.list(ancestor, Some(&path), &classify)?;
            let child = direct_child(ancestor, &path);
            if !listing
                .entries
                .iter()
                .any(|entry| Some(&entry.path) == child.as_ref())
            {
                return Err(io::ErrorKind::NotFound.into());
            }
            listings.push((ancestor.to_path_buf(), listing));
        }
        for (ancestor, listing) in listings {
            self.expanded.insert(ancestor.clone());
            self.loaded.insert(ancestor, listing);
        }
        self.revealed = Some(path);
        Ok(())
    }

    pub(crate) fn set_expanded(&mut self, path: &Path, expanded: bool) -> io::Result<()> {
        let path = relative(path)?;
        if expanded {
            self.root.directory(&path)?;
            self.expanded.insert(path);
        } else {
            self.expanded.remove(&path);
        }
        Ok(())
    }

    pub(crate) fn is_expanded(&self, path: &Path) -> bool {
        self.expanded.contains(path)
    }

    pub(crate) fn revealed(&self) -> Option<&Path> {
        self.revealed.as_deref()
    }

    pub(crate) fn refresh(
        &mut self,
        dir: &Path,
        changes: &[Change],
        classify: impl Fn(&Path) -> Flags,
    ) -> io::Result<&Listing> {
        let dir = relative(dir)?;
        let changes = changes
            .iter()
            .map(Change::normalized)
            .collect::<io::Result<Vec<_>>>()?;
        let mut reveal = self.revealed.clone();
        for change in &changes {
            if let Some(path) = reveal {
                reveal = change
                    .remap(&path)
                    .or_else(|| change.from().parent().map(Path::to_path_buf));
            }
        }

        let listing = self.list(&dir, reveal.as_deref(), &classify)?;
        for change in &changes {
            self.apply(change, &classify);
        }
        if reveal != self.revealed
            && let Some(path) = &reveal
        {
            self.expanded
                .extend(path.ancestors().skip(1).map(Path::to_path_buf));
        }
        self.revealed = reveal;
        Ok(self.loaded.entry(dir).insert_entry(listing).into_mut())
    }

    fn apply(&mut self, change: &Change, classify: &impl Fn(&Path) -> Flags) {
        let renamed_to = match change {
            Change::Renamed { from, to } if from == to => return,
            Change::Renamed { to, .. } => Some(to.as_path()),
            Change::Deleted(_) => None,
        };
        self.expanded = std::mem::take(&mut self.expanded)
            .into_iter()
            .filter(|path| !renamed_to.is_some_and(|to| path.starts_with(to)))
            .filter_map(|path| change.remap(&path))
            .collect();

        self.loaded = std::mem::take(&mut self.loaded)
            .into_iter()
            .filter_map(|(dir, mut listing)| {
                // A capped parent may have a different visible page after membership changes.
                if Some(dir.as_path()) == change.from().parent()
                    || renamed_to
                        .is_some_and(|to| Some(dir.as_path()) == to.parent() || dir.starts_with(to))
                {
                    return None;
                }
                let new_dir = change.remap(&dir)?;
                if new_dir != dir {
                    for entry in &mut listing.entries {
                        entry.path = change.remap(&entry.path)?;
                        entry.flags = classify(&entry.path);
                    }
                }
                Some((new_dir, listing))
            })
            .collect();
    }

    fn list(
        &self,
        dir: &Path,
        reveal: Option<&Path>,
        classify: &impl Fn(&Path) -> Flags,
    ) -> io::Result<Listing> {
        let directory = self.root.directory(dir)?;
        let pinned = reveal.and_then(|path| direct_child(dir, path));
        let mut entries = BinaryHeap::new();
        let mut more = false;
        directory.visit(|name, kind| {
            let path = dir.join(name);
            let ranked = Ranked {
                folded: name.to_string_lossy().to_lowercase(),
                pinned: Some(&path) == pinned.as_ref(),
                entry: Entry {
                    path,
                    kind,
                    flags: Flags::default(),
                },
            };
            entries.push(ranked);
            if entries.len() > self.cap {
                entries.pop();
                more = true;
            }
        })?;
        self.root.check_directory(dir, &directory)?;
        let mut entries = entries.into_vec();
        entries.sort_unstable_by(Ranked::listing_order);
        let entries = entries
            .into_iter()
            .map(|mut ranked| {
                ranked.entry.flags = classify(&ranked.entry.path);
                ranked.entry
            })
            .collect();
        Ok(Listing { entries, more })
    }

    pub(crate) fn find(&self, query: &str, cap: usize) -> Vec<&Entry> {
        let query = query.trim().to_lowercase();
        if query.is_empty() || cap == 0 {
            return Vec::new();
        }
        let mut matches = BTreeMap::new();
        for listing in self.loaded.values() {
            for entry in listing
                .entries
                .iter()
                .filter(|entry| entry.kind == Kind::File)
            {
                let name = entry
                    .path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .to_lowercase();
                if let Some(score) = fuzzy(&name, &query) {
                    matches.insert((score, &entry.path), entry);
                    if matches.len() > cap {
                        matches.pop_last();
                    }
                }
            }
        }
        matches.into_values().collect()
    }
}

fn direct_child(dir: &Path, path: &Path) -> Option<PathBuf> {
    let part = path.strip_prefix(dir).ok()?.components().next()?;
    Some(dir.join(part))
}

struct Ranked {
    folded: String,
    pinned: bool,
    entry: Entry,
}

impl Ranked {
    fn listing_order(&self, other: &Self) -> Ordering {
        (other.entry.kind == Kind::Directory)
            .cmp(&(self.entry.kind == Kind::Directory))
            .then_with(|| natural_cmp(&self.folded, &other.folded))
            .then_with(|| self.entry.path.cmp(&other.entry.path))
    }
}

impl Ord for Ranked {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .pinned
            .cmp(&self.pinned)
            .then_with(|| self.listing_order(other))
    }
}

impl PartialOrd for Ranked {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Ranked {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Ranked {}

fn natural_cmp(mut a: &str, mut b: &str) -> Ordering {
    let mut width = Ordering::Equal;
    while let (Some(left), Some(right)) = (a.chars().next(), b.chars().next()) {
        let order = if left.is_ascii_digit() && right.is_ascii_digit() {
            let (digits_a, rest_a) = a.split_at(a.bytes().take_while(u8::is_ascii_digit).count());
            let (digits_b, rest_b) = b.split_at(b.bytes().take_while(u8::is_ascii_digit).count());
            a = rest_a;
            b = rest_b;
            width = width.then(digits_a.len().cmp(&digits_b.len()));
            let digits_a = digits_a.trim_start_matches('0');
            let digits_b = digits_b.trim_start_matches('0');
            digits_a
                .len()
                .cmp(&digits_b.len())
                .then_with(|| digits_a.cmp(digits_b))
        } else {
            a = &a[left.len_utf8()..];
            b = &b[right.len_utf8()..];
            left.cmp(&right)
        };
        if !order.is_eq() {
            return order;
        }
    }
    a.is_empty().cmp(&b.is_empty()).reverse().then(width)
}

fn fuzzy(name: &str, query: &str) -> Option<(usize, usize, usize)> {
    if name == query {
        return Some((0, 0, 0));
    }
    if name.starts_with(query) {
        return Some((1, 0, name.len()));
    }
    let mut remaining = name.chars().enumerate();
    let mut first = None;
    let mut last = 0;
    for wanted in query.chars() {
        let (offset, _) = remaining.find(|&(_, ch)| ch == wanted)?;
        first.get_or_insert(offset);
        last = offset;
    }
    let first = first?;
    Some((2, last - first, first))
}
