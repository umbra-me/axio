//! Local sidebar metadata. The catalog supplies the loaded sessions and
//! project order. The caller advances the clock and provides its search
//! predicate.

mod disk;

use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BTreeMap, btree_map::Entry};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const MAX_ENTRIES: usize = 10_000;
const MAX_CATEGORY_NAME_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidFile {
    Malformed,
    UnsupportedVersion(u64),
    TooLarge,
    TooManyEntries,
}

#[derive(Debug)]
pub enum LoadWarning {
    Recovered(Recovery),
    ReadOnly(InvalidFile),
}

#[derive(Debug)]
pub struct Recovery {
    pub reason: InvalidFile,
    pub preserved_at: PathBuf,
    pub durability: Durability,
}

#[derive(Debug)]
pub enum Durability {
    Confirmed,
    /// The replacement is visible, but syncing its directory failed.
    Unconfirmed(io::Error),
}

#[derive(Debug)]
pub enum UpdateError {
    Load(io::Error),
    ReadOnly(InvalidFile),
    Change(ChangeError),
    TooLarge,
    Save(io::Error),
}

pub struct Update<T> {
    pub store: Store,
    pub value: T,
    pub warning: Option<LoadWarning>,
    pub durability: Durability,
}

pub type CategoryId = u64;
/// Milliseconds since the Unix epoch.
pub type UnixMillis = u64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attention {
    #[default]
    Quiet,
    UnreadResult,
    NeedsYou,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ThreadState {
    pinned: bool,
    archived: bool,
    category: Option<CategoryId>,
    order: Option<u32>,
    attention: Attention,
    settled: bool,
    snoozed_until: Option<UnixMillis>,
}

impl ThreadState {
    fn kept(self) -> bool {
        self.pinned || self.archived || self.category.is_some()
    }

    fn visible_attention(self) -> Attention {
        if self.snoozed_until.is_some() {
            Attention::Quiet
        } else {
            self.attention
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StoredThread {
    path_hint: PathBuf,
    state: ThreadState,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ProjectState {
    pinned: bool,
    collapsed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Category {
    pub id: CategoryId,
    pub name: String,
    pub parent: Option<CategoryId>,
    pub order: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeError {
    InvalidSessionPath,
    UnknownCategory,
    CategoryDepth,
    TooManyEntries,
    CategoryIdsExhausted,
    CategoryNameTooLong,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Store {
    next_category_id: CategoryId,
    categories: BTreeMap<CategoryId, Category>,
    threads: BTreeMap<OsString, Vec<StoredThread>>,
    thread_count: usize,
    projects: BTreeMap<PathBuf, ProjectState>,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            next_category_id: 1,
            categories: BTreeMap::new(),
            threads: BTreeMap::new(),
            thread_count: 0,
            projects: BTreeMap::new(),
        }
    }
}

impl Store {
    pub fn set_pinned(&mut self, path: &Path, pinned: bool) -> Result<(), ChangeError> {
        self.change_thread(path, |state| state.pinned = pinned)
    }

    pub fn set_archived(&mut self, path: &Path, archived: bool) -> Result<(), ChangeError> {
        self.change_thread(path, |state| state.archived = archived)
    }

    /// Explicit positions sort before threads ordered by activity.
    pub fn set_order(&mut self, path: &Path, order: Option<u32>) -> Result<(), ChangeError> {
        self.change_thread(path, |state| state.order = order)
    }

    /// Keeps the highest pending severity until settled. Permissions and
    /// turn state are owned by the caller.
    pub fn set_attention(&mut self, path: &Path, attention: Attention) -> Result<(), ChangeError> {
        self.change_thread(path, |state| {
            state.attention = state.attention.max(attention);
            if attention != Attention::Quiet {
                state.settled = false;
            }
        })
    }

    pub fn attention(&self, path: &Path) -> Attention {
        self.thread_state(path).visible_attention()
    }

    pub fn settle(&mut self, path: &Path) -> Result<(), ChangeError> {
        self.change_thread(path, |state| {
            state.attention = Attention::Quiet;
            state.snoozed_until = None;
            state.settled = true;
        })
    }

    pub fn snooze_until(
        &mut self,
        path: &Path,
        until: UnixMillis,
        now: UnixMillis,
    ) -> Result<(), ChangeError> {
        if until <= now {
            return Ok(());
        }
        self.change_thread(path, |state| state.snoozed_until = Some(until))
    }

    pub fn wake(&mut self, path: &Path) -> Result<(), ChangeError> {
        self.change_thread(path, |state| state.snoozed_until = None)
    }

    /// Advances snoozes irreversibly. Persist a changed tick through
    /// `update` so a restart also remembers that the deadline passed.
    pub fn tick(&mut self, now: UnixMillis) -> bool {
        let mut changed = false;
        for entry in self.threads.values_mut().flatten() {
            if entry.state.snoozed_until.is_some_and(|until| now >= until) {
                entry.state.snoozed_until = None;
                changed = true;
            }
        }
        if changed {
            self.remove_empty_threads();
        }
        changed
    }

    pub fn create_category(
        &mut self,
        name: &str,
        parent: Option<CategoryId>,
        order: u32,
    ) -> Result<CategoryId, ChangeError> {
        if name.len() > MAX_CATEGORY_NAME_BYTES {
            return Err(ChangeError::CategoryNameTooLong);
        }
        self.check_parent(parent)?;
        self.check_room()?;
        let id = self.next_category_id;
        self.next_category_id = id.checked_add(1).ok_or(ChangeError::CategoryIdsExhausted)?;
        self.categories.insert(
            id,
            Category {
                id,
                name: name.to_owned(),
                parent,
                order,
            },
        );
        Ok(id)
    }

    pub fn category(&self, id: CategoryId) -> Option<&Category> {
        self.categories.get(&id)
    }

    pub fn move_category(
        &mut self,
        id: CategoryId,
        parent: Option<CategoryId>,
        order: u32,
    ) -> Result<(), ChangeError> {
        self.check_parent(parent)?;
        if parent.is_some()
            && (parent == Some(id)
                || self
                    .categories
                    .values()
                    .any(|child| child.parent == Some(id)))
        {
            return Err(ChangeError::CategoryDepth);
        }
        let category = self
            .categories
            .get_mut(&id)
            .ok_or(ChangeError::UnknownCategory)?;
        category.parent = parent;
        category.order = order;
        Ok(())
    }

    pub fn categorize(
        &mut self,
        path: &Path,
        category: Option<CategoryId>,
    ) -> Result<(), ChangeError> {
        if category.is_some_and(|id| !self.categories.contains_key(&id)) {
            return Err(ChangeError::UnknownCategory);
        }
        self.change_thread(path, |state| {
            if state.category != category {
                state.category = category;
                state.order = None;
            }
        })
    }

    pub fn delete_category(&mut self, id: CategoryId) -> Result<(), ChangeError> {
        self.categories
            .remove(&id)
            .ok_or(ChangeError::UnknownCategory)?;
        for child in self
            .categories
            .values_mut()
            .filter(|category| category.parent == Some(id))
        {
            child.parent = None;
        }
        for entry in self.threads.values_mut().flatten() {
            if entry.state.category == Some(id) {
                entry.state.category = None;
                entry.state.order = None;
            }
        }
        self.remove_empty_threads();
        Ok(())
    }

    pub fn set_project_pinned(&mut self, key: &Path, pinned: bool) -> Result<(), ChangeError> {
        self.change_project(key, |state| state.pinned = pinned)
    }

    pub fn set_project_collapsed(
        &mut self,
        key: &Path,
        collapsed: bool,
    ) -> Result<(), ChangeError> {
        self.change_project(key, |state| state.collapsed = collapsed)
    }

    fn change_project(
        &mut self,
        key: &Path,
        change: impl FnOnce(&mut ProjectState),
    ) -> Result<(), ChangeError> {
        let mut state = self.projects.get(key).copied().unwrap_or_default();
        change(&mut state);
        if state == ProjectState::default() {
            self.projects.remove(key);
        } else {
            if !self.projects.contains_key(key) {
                self.check_room()?;
            }
            self.projects.insert(key.to_path_buf(), state);
        }
        Ok(())
    }

    /// Scanner inputs that must be found even outside the ordinary page.
    pub fn kept_ids(&self) -> impl Iterator<Item = SessionRef<'_>> {
        self.threads.iter().flat_map(|(id, entries)| {
            entries
                .iter()
                .filter(|entry| entry.state.kept())
                .map(|entry| SessionRef {
                    id,
                    path_hint: &entry.path_hint,
                })
        })
    }

    /// Call with a complete scan before editing relocated sessions. Exact
    /// hints win. A stem resolves a move only when one stored entry and
    /// one catalog path remain unmatched for that stem.
    pub fn reconcile_paths(&mut self, catalog: &[Project<'_>]) {
        let moves: Vec<_> = self
            .bindings(catalog, true)
            .rows
            .into_values()
            .filter(|(entry, path)| entry.path_hint != *path)
            .map(|(entry, path)| {
                (
                    path.file_stem().expect("catalog stem").to_os_string(),
                    entry.path_hint.clone(),
                    path.to_path_buf(),
                )
            })
            .collect();
        for (id, from, to) in moves {
            let entries = self.threads.get_mut(&id).expect("stored thread");
            if let Ok(at) = entries.binary_search_by(|entry| entry.path_hint.as_path().cmp(&from)) {
                entries[at].path_hint = to;
                entries.sort_unstable_by(|a, b| a.path_hint.cmp(&b.path_hint));
            }
        }
    }

    /// Call only after a complete scan and reconciliation. A paginated
    /// catalog cannot establish that a session no longer exists.
    pub fn prune(&mut self, mut exists: impl FnMut(SessionRef<'_>) -> bool) -> usize {
        let before = self.thread_count;
        self.retain_threads(|id, entry| {
            exists(SessionRef {
                id,
                path_hint: &entry.path_hint,
            })
        });
        before - self.thread_count
    }

    fn remove_empty_threads(&mut self) {
        self.retain_threads(|_, entry| entry.state != ThreadState::default());
    }

    fn retain_threads(&mut self, mut keep: impl FnMut(&OsStr, &StoredThread) -> bool) {
        self.threads.retain(|id, entries| {
            let before = entries.len();
            entries.retain(|entry| keep(id, entry));
            self.thread_count -= before - entries.len();
            !entries.is_empty()
        });
    }

    fn check_parent(&self, parent: Option<CategoryId>) -> Result<(), ChangeError> {
        if let Some(id) = parent {
            let parent = self
                .categories
                .get(&id)
                .ok_or(ChangeError::UnknownCategory)?;
            if parent.parent.is_some() {
                return Err(ChangeError::CategoryDepth);
            }
        }
        Ok(())
    }

    fn check_room(&self) -> Result<(), ChangeError> {
        if self.categories.len() + self.thread_count + self.projects.len() >= MAX_ENTRIES {
            Err(ChangeError::TooManyEntries)
        } else {
            Ok(())
        }
    }

    fn thread_state(&self, path: &Path) -> ThreadState {
        path.file_stem()
            .and_then(|id| self.threads.get(id))
            .and_then(|entries| {
                entries
                    .binary_search_by(|entry| entry.path_hint.as_path().cmp(path))
                    .ok()
                    .map(|at| entries[at].state)
            })
            .unwrap_or_default()
    }

    fn change_thread(
        &mut self,
        path: &Path,
        change: impl FnOnce(&mut ThreadState),
    ) -> Result<(), ChangeError> {
        let id = path.file_stem().ok_or(ChangeError::InvalidSessionPath)?;
        let previous = self.thread_state(path);
        let mut state = previous;
        change(&mut state);
        if state != ThreadState::default() && previous == ThreadState::default() {
            self.check_room()?;
        }
        match self.threads.entry(id.to_os_string()) {
            Entry::Occupied(mut slot) => {
                let entries = slot.get_mut();
                match entries.binary_search_by(|entry| entry.path_hint.as_path().cmp(path)) {
                    Ok(at) if state == ThreadState::default() => {
                        entries.remove(at);
                        self.thread_count -= 1;
                        if entries.is_empty() {
                            slot.remove();
                        }
                    }
                    Ok(at) => entries[at].state = state,
                    Err(at) if state != ThreadState::default() => {
                        entries.insert(
                            at,
                            StoredThread {
                                path_hint: path.to_path_buf(),
                                state,
                            },
                        );
                        self.thread_count += 1;
                    }
                    Err(_) => {}
                }
            }
            Entry::Vacant(slot) if state != ThreadState::default() => {
                slot.insert(vec![StoredThread {
                    path_hint: path.to_path_buf(),
                    state,
                }]);
                self.thread_count += 1;
            }
            Entry::Vacant(_) => {}
        }
        Ok(())
    }

    fn bindings<'s, 'c>(
        &'s self,
        catalog: &[Project<'c>],
        resolve_moves: bool,
    ) -> Bindings<'s, 'c> {
        let mut available = BTreeMap::<&OsStr, BTreeMap<&Path, CatalogIndex>>::new();
        for (project, group) in catalog.iter().enumerate() {
            for (thread, row) in group.threads.iter().enumerate() {
                if let Some(id) = row
                    .path
                    .file_stem()
                    .filter(|id| self.threads.contains_key(*id))
                {
                    available
                        .entry(id)
                        .or_default()
                        .entry(row.path)
                        .or_insert(CatalogIndex { project, thread });
                }
            }
        }
        let mut bindings = Bindings::default();
        for (id, entries) in &self.threads {
            let mut candidates = available.remove(id.as_os_str()).unwrap_or_default();
            let mut unmatched = Vec::new();
            for entry in entries {
                if let Some((path, index)) = candidates.remove_entry(entry.path_hint.as_path()) {
                    bindings.rows.insert(index, (entry, path));
                } else {
                    unmatched.push(entry);
                }
            }
            if resolve_moves && let ([entry], 1) = (unmatched.as_slice(), candidates.len()) {
                let (path, index) = candidates.pop_first().expect("one candidate");
                bindings.rows.insert(index, (*entry, path));
            } else {
                bindings.missing.extend(
                    unmatched
                        .into_iter()
                        .filter(|entry| entry.state.kept())
                        .map(|entry| SessionRef {
                            id,
                            path_hint: &entry.path_hint,
                        }),
                );
            }
        }
        bindings
    }

    /// Returns indices in the caller's catalog. Missing kept IDs are
    /// resolved against the whole loaded catalog before filtering. A
    /// page alone cannot resolve moved hints when stems can collide.
    pub fn groups<'s>(
        &'s self,
        catalog: &[Project<'_>],
        filter: Filter,
        mut matches: impl FnMut(CatalogIndex) -> bool,
    ) -> View<'s> {
        let bindings = self.bindings(catalog, false);
        let mut view = View {
            missing: bindings.missing,
            ..View::default()
        };
        for (project, entry) in catalog.iter().enumerate() {
            let state = self.projects.get(entry.key).copied().unwrap_or_default();
            let mut by_category = BTreeMap::<Option<CategoryId>, Vec<Row>>::new();
            let mut shown = 0;
            for thread in 0..entry.threads.len() {
                let index = CatalogIndex { project, thread };
                let state = bindings
                    .rows
                    .get(&index)
                    .map_or_else(ThreadState::default, |(entry, _)| entry.state);
                if !filter.archive.includes(state.archived) || !matches(index) {
                    continue;
                }
                let row = Row {
                    index,
                    category: state.category,
                    archived: state.archived,
                    attention: state.visible_attention(),
                    settled: state.settled,
                    snoozed_until: state.snoozed_until,
                    order: state.order,
                };
                if state.pinned {
                    view.pinned.push(row);
                } else {
                    shown += 1;
                    by_category.entry(state.category).or_default().push(row);
                }
            }
            if shown == 0 {
                continue;
            }
            let open = filter.expand_projects || !state.collapsed;
            let mut groups = Vec::new();
            if open {
                let parents: Vec<_> = by_category
                    .keys()
                    .flatten()
                    .filter_map(|id| self.categories[id].parent)
                    .collect();
                for parent in parents {
                    by_category.entry(Some(parent)).or_default();
                }
                groups.extend(by_category.into_iter().map(|(category, mut rows)| {
                    sort_rows(&mut rows, catalog);
                    CategoryGroup { category, rows }
                }));
                groups.sort_unstable_by_key(|group| {
                    group.category.map_or((true, 0, 0, None), |id| {
                        let category = &self.categories[&id];
                        let (root, child) = category.parent.map_or((category, None), |parent| {
                            (
                                &self.categories[&parent],
                                Some((category.order, category.id)),
                            )
                        });
                        (false, root.order, root.id, child)
                    })
                });
            }
            view.projects.push(ProjectGroup {
                index: project,
                pinned: state.pinned,
                open,
                shown,
                groups,
            });
        }
        sort_rows(&mut view.pinned, catalog);
        view.projects.sort_by_key(|project| !project.pinned);
        view
    }
}

fn sort_rows(rows: &mut [Row], catalog: &[Project<'_>]) {
    rows.sort_unstable_by_key(|row| {
        let thread = &catalog[row.index.project].threads[row.index.thread];
        (
            row.order.is_none(),
            row.order,
            Reverse(thread.last_activity),
            thread.path,
            row.index,
        )
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionRef<'a> {
    pub id: &'a OsStr,
    pub path_hint: &'a Path,
}

#[derive(Default)]
struct Bindings<'s, 'c> {
    rows: BTreeMap<CatalogIndex, (&'s StoredThread, &'c Path)>,
    missing: Vec<SessionRef<'s>>,
}

#[derive(Clone, Copy)]
pub struct Thread<'a> {
    pub path: &'a Path,
    pub last_activity: SystemTime,
}

#[derive(Clone, Copy)]
pub struct Project<'a> {
    pub key: &'a Path,
    pub threads: &'a [Thread<'a>],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CatalogIndex {
    pub project: usize,
    pub thread: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Archive {
    #[default]
    Active,
    Archived,
    All,
}

impl Archive {
    fn includes(self, archived: bool) -> bool {
        match self {
            Self::Active => !archived,
            Self::Archived => archived,
            Self::All => true,
        }
    }
}

#[derive(Default)]
pub struct Filter {
    pub archive: Archive,
    pub expand_projects: bool,
}

#[derive(Default)]
pub struct View<'a> {
    pub pinned: Vec<Row>,
    pub projects: Vec<ProjectGroup>,
    pub missing: Vec<SessionRef<'a>>,
}

pub struct ProjectGroup {
    pub index: usize,
    pub pinned: bool,
    pub open: bool,
    pub shown: usize,
    pub groups: Vec<CategoryGroup>,
}

pub struct CategoryGroup {
    pub category: Option<CategoryId>,
    pub rows: Vec<Row>,
}

#[derive(Clone, Copy)]
pub struct Row {
    pub index: CatalogIndex,
    pub category: Option<CategoryId>,
    pub archived: bool,
    pub attention: Attention,
    pub settled: bool,
    pub snoozed_until: Option<UnixMillis>,
    order: Option<u32>,
}

#[cfg(test)]
mod tests;
