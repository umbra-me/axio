//! The side bar's model, in plain Rust. A [`Catalog`] is the saved sessions
//! grouped into projects by the folder they ran in, newest first; it is
//! built off the UI thread from the folders read so far (a [`Shelf`]). The
//! [`Model`] holds a catalog and what the person did with it: the filter,
//! pinned and closed projects, the cursor. The view draws [`Model::rows`]
//! and sends it the keys.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// The most bytes of a first prompt's first line kept as a thread's title
/// and searched; a row shows less.
pub const TITLE_CAP: usize = 1024;
/// What a thread with no words in its first prompt is called.
pub const UNTITLED: &str = "Untitled session";
/// What the threads that do not say where they ran are filed under.
pub const UNKNOWN_FOLDER: &str = "Unknown folder";

/// A saved session, as the side bar lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Thread {
    pub path: PathBuf,
    /// The folder the session ran in, a rooted path; `None` when the
    /// session does not say so plainly.
    pub cwd: Option<PathBuf>,
    /// The first line of the first prompt, at most [`TITLE_CAP`] bytes.
    pub title: String,
    pub modified: SystemTime,
    /// The title as shown, in lower case, for the filter.
    search: String,
}

impl Thread {
    pub fn new(path: PathBuf, cwd: Option<PathBuf>, title: String, modified: SystemTime) -> Thread {
        let mut title = title;
        if title.len() > TITLE_CAP {
            let mut end = TITLE_CAP;
            while !title.is_char_boundary(end) {
                end -= 1;
            }
            title.truncate(end);
            title.shrink_to_fit();
        }
        let search = if title.is_empty() { UNTITLED } else { &title }.to_lowercase();
        Thread {
            path,
            cwd,
            title,
            modified,
            search,
        }
    }

    /// The title as a row shows it.
    pub fn shown_title(&self) -> &str {
        if self.title.is_empty() {
            UNTITLED
        } else {
            &self.title
        }
    }

    /// Its project's key: where it ran, or the empty path for the unknown.
    fn key(&self) -> &Path {
        self.cwd.as_deref().unwrap_or(Path::new(""))
    }

    fn bytes(&self) -> usize {
        size_of::<Thread>()
            + self.path.capacity()
            + self.cwd.as_ref().map_or(0, |c| c.capacity())
            + self.title.capacity()
            + self.search.capacity()
    }
}

/// The threads that ran in one folder.
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    /// The folder; the empty path for threads that do not say.
    pub key: PathBuf,
    /// The folder's name, as the list shows it.
    pub name: String,
    /// The sessions folders its threads were read from.
    pub folders: Vec<PathBuf>,
    /// Session files in those folders left unread, past the newest page.
    pub older: usize,
    /// Indexes into the catalog's threads, newest first.
    threads: Vec<usize>,
    /// The name and path in lower case, for the filter.
    search: String,
}

impl Project {
    fn new(key: &Path) -> Project {
        let name = match key.file_name() {
            _ if key.as_os_str().is_empty() => UNKNOWN_FOLDER.to_string(),
            Some(name) => name.to_string_lossy().into_owned(),
            None => key.display().to_string(),
        };
        let search = format!("{name}\n{}", key.display()).to_lowercase();
        Project {
            key: key.to_path_buf(),
            name,
            folders: Vec::new(),
            older: 0,
            threads: Vec::new(),
            search,
        }
    }

    pub fn len(&self) -> usize {
        self.threads.len()
    }

    pub fn is_empty(&self) -> bool {
        self.threads.is_empty()
    }

    fn bytes(&self) -> usize {
        size_of::<Project>()
            + self.key.capacity()
            + self.name.capacity()
            + self.search.capacity()
            + self.threads.capacity() * size_of::<usize>()
            + self
                .folders
                .iter()
                .map(|f| size_of::<PathBuf>() + f.capacity())
                .sum::<usize>()
    }
}

/// One sessions folder as read: its newest threads, and how many older
/// session files were left unread.
#[derive(Clone, Debug, PartialEq)]
pub struct Folder {
    pub dir: PathBuf,
    pub threads: Vec<Thread>,
    pub older: usize,
}

/// The sessions as read: threads grouped into projects, both newest first.
#[derive(Debug, Default, PartialEq)]
pub struct Catalog {
    threads: Vec<Thread>,
    projects: Vec<Project>,
}

impl Catalog {
    pub fn build<'a>(folders: impl IntoIterator<Item = &'a Folder>) -> Catalog {
        let folders: Vec<&Folder> = folders.into_iter().collect();
        let mut threads: Vec<Thread> = Vec::new();
        let mut from: Vec<usize> = Vec::new(); // each thread's folder
        for (f, folder) in folders.iter().enumerate() {
            threads.extend(folder.threads.iter().cloned());
            from.resize(threads.len(), f);
        }
        let mut order: Vec<usize> = (0..threads.len()).collect();
        order.sort_by(|&a, &b| {
            let (a, b) = (&threads[a], &threads[b]);
            b.modified
                .cmp(&a.modified)
                .then_with(|| a.path.cmp(&b.path))
        });
        let mut at: HashMap<&Path, usize> = HashMap::new();
        let mut projects: Vec<Project> = Vec::new();
        for ix in order {
            let key = threads[ix].key();
            // Threads come newest first, so projects come in the order of
            // their newest threads.
            let p = *at.entry(key).or_insert_with(|| {
                projects.push(Project::new(key));
                projects.len() - 1
            });
            let project = &mut projects[p];
            project.threads.push(ix);
            let dir = &folders[from[ix]].dir;
            if !project.folders.contains(dir) {
                project.folders.push(dir.clone());
            }
        }
        // A folder's unread files count toward the project of its threads
        // (a folder holds one working directory's sessions).
        for folder in &folders {
            if let Some(first) = folder.threads.first()
                && folder.older > 0
            {
                projects[at[first.key()]].older += folder.older;
            }
        }
        Catalog { threads, projects }
    }

    pub fn projects(&self) -> &[Project] {
        &self.projects
    }

    pub fn thread_count(&self) -> usize {
        self.threads.len()
    }

    /// About what the catalog keeps in memory, in bytes.
    pub fn retained_bytes(&self) -> usize {
        self.threads.iter().map(Thread::bytes).sum::<usize>()
            + self.projects.iter().map(Project::bytes).sum::<usize>()
    }
}

/// The folders read so far, each kept until it is read again, so a failed
/// read leaves the last good one in place.
#[derive(Default)]
pub struct Shelf {
    folders: BTreeMap<PathBuf, Folder>,
}

impl Shelf {
    pub fn put(&mut self, folder: Folder) {
        self.folders.insert(folder.dir.clone(), folder);
    }

    /// Drops the folders that are no longer there.
    pub fn retain(&mut self, dirs: &[PathBuf]) {
        self.folders.retain(|dir, _| dirs.contains(dir));
    }

    pub fn catalog(&self) -> Catalog {
        Catalog::build(self.folders.values())
    }
}

/// The titles over the two groups of projects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heading {
    Pinned,
    Projects,
}

/// One line of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    Heading(Heading),
    /// A project's header: whether its threads show under it, and how many
    /// of them the filter lets through.
    Project {
        project: usize,
        open: bool,
        shown: usize,
    },
    /// The `thread`th of a project's threads, newest first.
    Thread {
        project: usize,
        thread: usize,
    },
    /// "Show older": the project has sessions past the newest page.
    Older {
        project: usize,
    },
}

/// What Enter or a click asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Open(PathBuf),
    /// Read more of the project's sessions folders.
    ShowOlder(Vec<PathBuf>),
}

/// What the cursor is on, kept by identity so it stays put when rows move.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    Project(PathBuf),
    Thread(PathBuf),
    Older(PathBuf),
}

#[derive(Default)]
pub struct Model {
    catalog: Arc<Catalog>,
    /// Pinned projects' keys. Kept in memory until settings can keep them.
    pinned: HashSet<PathBuf>,
    collapsed: HashSet<PathBuf>,
    query: String,
    words: Vec<String>,
    rows: Vec<Row>,
    /// Each row's place among its siblings and their number; none for a
    /// heading or "Show older".
    places: Vec<Option<(usize, usize)>>,
    cursor: Option<Target>,
    selected: Option<usize>,
}

impl Model {
    /// Shows a newer catalog, keeping the filter, pins, closed projects and
    /// the cursor. With a filter and no cursor yet, the first match takes it.
    pub fn set_catalog(&mut self, catalog: Arc<Catalog>) {
        self.catalog = catalog;
        self.rebuild();
        if self.filtering() && self.selected.is_none() {
            self.select_first_thread();
        }
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub fn projects(&self) -> &[Project] {
        &self.catalog.projects
    }

    /// A project's `ix`th thread, newest first.
    pub fn thread(&self, project: usize, ix: usize) -> &Thread {
        &self.catalog.threads[self.catalog.projects[project].threads[ix]]
    }

    pub fn thread_count(&self) -> usize {
        self.catalog.threads.len()
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// Row `ix`'s place among its siblings, counting from 1, and how many
    /// siblings there are.
    pub fn place(&self, ix: usize) -> Option<(usize, usize)> {
        self.places.get(ix).copied().flatten()
    }

    /// The row the cursor is on.
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn filtering(&self) -> bool {
        !self.words.is_empty()
    }

    /// Shows only threads with every word of `query` in their title or in
    /// their project's name or path, case aside, under open projects. The
    /// cursor goes to the first.
    pub fn set_query(&mut self, query: &str) {
        self.query = query.to_string();
        self.words = query.split_whitespace().map(str::to_lowercase).collect();
        if self.filtering() {
            self.cursor = None;
            self.rebuild();
            self.select_first_thread();
        } else {
            self.rebuild();
        }
    }

    pub fn is_pinned(&self, key: &Path) -> bool {
        self.pinned.contains(key)
    }

    pub fn toggle_pin(&mut self, key: &Path) {
        if !self.pinned.remove(key) {
            self.pinned.insert(key.to_path_buf());
        }
        self.rebuild();
    }

    /// Opens or closes a project, unless the filter holds every project open.
    pub fn toggle_open(&mut self, key: &Path) {
        if self.filtering() {
            return;
        }
        if !self.collapsed.remove(key) {
            self.collapsed.insert(key.to_path_buf());
        }
        self.rebuild();
    }

    /// Puts the cursor on row `ix`, unless it is a heading.
    pub fn select(&mut self, ix: usize) {
        if self.target(ix).is_some() {
            self.set_cursor(Some(ix));
        }
    }

    pub fn next(&mut self) {
        let from = self.selected.map_or(0, |ix| ix + 1);
        let next = self.selectable(from..self.rows.len()).next();
        self.set_cursor(next);
    }

    pub fn prev(&mut self) {
        let to = self.selected.unwrap_or(self.rows.len());
        let prev = self.selectable(0..to).next_back();
        self.set_cursor(prev);
    }

    /// Closes the project under the cursor, or goes up from a row in a
    /// project to the project.
    pub fn left(&mut self) {
        match self.selected.map(|ix| self.rows[ix]) {
            Some(Row::Project {
                project,
                open: true,
                ..
            }) => {
                let key = self.catalog.projects[project].key.clone();
                self.toggle_open(&key);
            }
            Some(Row::Thread { project, .. } | Row::Older { project }) => {
                let key = self.catalog.projects[project].key.clone();
                let up = self.find(&Target::Project(key));
                self.set_cursor(up);
            }
            _ => {}
        }
    }

    /// Opens the project under the cursor, or goes down into an open one.
    pub fn right(&mut self) {
        let Some(ix) = self.selected else { return };
        match self.rows[ix] {
            Row::Project {
                project,
                open: false,
                ..
            } => {
                let key = self.catalog.projects[project].key.clone();
                self.toggle_open(&key);
            }
            Row::Project { open: true, .. } => {
                if let Some(Row::Thread { .. } | Row::Older { .. }) = self.rows.get(ix + 1) {
                    self.set_cursor(Some(ix + 1));
                }
            }
            _ => {}
        }
    }

    /// Enter: a thread opens; "Show older" asks for more; a project opens or
    /// closes.
    pub fn activate(&mut self) -> Option<Action> {
        self.activate_row(self.selected?)
    }

    /// What pressing row `ix` does; the cursor goes there.
    pub fn activate_row(&mut self, ix: usize) -> Option<Action> {
        self.select(ix);
        match *self.rows.get(ix)? {
            Row::Thread { project, thread } => {
                Some(Action::Open(self.thread(project, thread).path.clone()))
            }
            Row::Older { project } => Some(Action::ShowOlder(
                self.catalog.projects[project].folders.clone(),
            )),
            Row::Project { project, .. } => {
                let key = self.catalog.projects[project].key.clone();
                self.toggle_open(&key);
                None
            }
            Row::Heading(_) => None,
        }
    }

    /// The time until the age of a thread in `rows`, as its row says it,
    /// changes.
    pub fn next_age_change(&self, rows: Range<usize>, now: SystemTime) -> Option<Duration> {
        let rows = rows.start.min(self.rows.len())..rows.end.min(self.rows.len());
        self.rows[rows]
            .iter()
            .filter_map(|row| match *row {
                Row::Thread { project, thread } => {
                    Some(next_change(self.thread(project, thread).modified, now))
                }
                _ => None,
            })
            .min()
    }

    /// Lays out the rows again and finds the cursor in them.
    fn rebuild(&mut self) {
        self.rows.clear();
        self.places.clear();
        let catalog = Arc::clone(&self.catalog);
        let (pinned, rest): (Vec<usize>, Vec<usize>) = (0..catalog.projects.len())
            .partition(|&p| self.pinned.contains(&catalog.projects[p].key));
        for (heading, group) in [(Heading::Pinned, pinned), (Heading::Projects, rest)] {
            let mut first = true;
            for p in group {
                let project = &catalog.projects[p];
                let shown: Vec<usize> = (0..project.threads.len())
                    .filter(|&t| self.matches(project, &catalog.threads[project.threads[t]]))
                    .collect();
                if shown.is_empty() {
                    continue;
                }
                if first {
                    self.rows.push(Row::Heading(heading));
                    self.places.push(None);
                    first = false;
                }
                let open = self.filtering() || !self.collapsed.contains(&project.key);
                let of = shown.len();
                self.rows.push(Row::Project {
                    project: p,
                    open,
                    shown: of,
                });
                self.places.push(None); // counted below, once the group is known
                if open {
                    for (at, thread) in shown.into_iter().enumerate() {
                        self.rows.push(Row::Thread { project: p, thread });
                        self.places.push(Some((at + 1, of)));
                    }
                    if project.older > 0 {
                        self.rows.push(Row::Older { project: p });
                        self.places.push(None);
                    }
                }
            }
        }
        // A project's place is among the projects under the same heading.
        let mut group = Vec::new();
        for ix in 0..=self.rows.len() {
            match self.rows.get(ix) {
                Some(Row::Project { .. }) => group.push(ix),
                Some(Row::Thread { .. } | Row::Older { .. }) => {}
                Some(Row::Heading(_)) | None => {
                    let of = group.len();
                    for (at, &row) in group.iter().enumerate() {
                        self.places[row] = Some((at + 1, of));
                    }
                    group.clear();
                }
            }
        }
        self.locate();
    }

    fn matches(&self, project: &Project, thread: &Thread) -> bool {
        self.words
            .iter()
            .all(|w| thread.search.contains(w.as_str()) || project.search.contains(w.as_str()))
    }

    fn select_first_thread(&mut self) {
        let first = (0..self.rows.len()).find(|&ix| matches!(self.rows[ix], Row::Thread { .. }));
        self.set_cursor(first);
    }

    /// The row the cursor's target is on now: its row, else its project's
    /// when it is out of sight in a closed project, else the first row that
    /// can be chosen.
    fn locate(&mut self) {
        let Some(target) = self.cursor.clone() else {
            self.selected = None;
            return;
        };
        let found = self.find(&target).or_else(|| {
            let key = match &target {
                Target::Thread(path) => self
                    .catalog
                    .threads
                    .iter()
                    .find(|t| &t.path == path)?
                    .key()
                    .to_path_buf(),
                Target::Older(key) => key.clone(),
                Target::Project(_) => return None,
            };
            self.find(&Target::Project(key))
        });
        let found = found.or_else(|| self.selectable(0..self.rows.len()).next());
        self.selected = found;
        self.cursor = found.and_then(|ix| self.target(ix));
    }

    fn find(&self, target: &Target) -> Option<usize> {
        (0..self.rows.len()).find(|&ix| self.target(ix).as_ref() == Some(target))
    }

    /// What row `ix` stands for, if it can hold the cursor.
    fn target(&self, ix: usize) -> Option<Target> {
        let key = |project: usize| self.catalog.projects[project].key.clone();
        match *self.rows.get(ix)? {
            Row::Heading(_) => None,
            Row::Project { project, .. } => Some(Target::Project(key(project))),
            Row::Older { project } => Some(Target::Older(key(project))),
            Row::Thread { project, thread } => {
                Some(Target::Thread(self.thread(project, thread).path.clone()))
            }
        }
    }

    fn selectable(
        &self,
        range: impl DoubleEndedIterator<Item = usize>,
    ) -> impl DoubleEndedIterator<Item = usize> {
        range.filter(|&ix| !matches!(self.rows[ix], Row::Heading(_)))
    }

    fn set_cursor(&mut self, ix: Option<usize>) {
        if let Some(ix) = ix {
            self.selected = Some(ix);
            self.cursor = self.target(ix);
        }
    }
}

/// How long ago, as a row shows it: `now`, `5m`, `3h`, `2d`, `4w`.
pub fn ago(then: SystemTime, now: SystemTime) -> String {
    let (n, unit) = elapsed(then, now);
    match unit {
        Unit::Now => "now".to_string(),
        Unit::Minute => format!("{n}m"),
        Unit::Hour => format!("{n}h"),
        Unit::Day => format!("{n}d"),
        Unit::Week => format!("{n}w"),
    }
}

/// How long ago in words, for screen readers.
pub fn ago_words(then: SystemTime, now: SystemTime) -> String {
    let (n, unit) = elapsed(then, now);
    let unit = match unit {
        Unit::Now => return "just now".to_string(),
        Unit::Minute => "minute",
        Unit::Hour => "hour",
        Unit::Day => "day",
        Unit::Week => "week",
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// The time until [`ago`] says something else for `then`.
pub fn next_change(then: SystemTime, now: SystemTime) -> Duration {
    let secs = match now.duration_since(then) {
        Ok(d) => d.as_secs(),
        // Ahead of the clock it is "now" until a minute after it.
        Err(e) => return e.duration() + Duration::from_secs(60),
    };
    let unit = match secs {
        0..3_600 => 60,
        3_600..86_400 => 3_600,
        86_400..WEEK => 86_400,
        _ => WEEK,
    };
    Duration::from_secs(unit - secs % unit)
}

const WEEK: u64 = 7 * 86_400;

enum Unit {
    Now,
    Minute,
    Hour,
    Day,
    Week,
}

/// Whole units since `then`; a time ahead of the clock counts as now.
fn elapsed(then: SystemTime, now: SystemTime) -> (u64, Unit) {
    let secs = now.duration_since(then).map_or(0, |d| d.as_secs());
    match secs {
        0..60 => (0, Unit::Now),
        60..3_600 => (secs / 60, Unit::Minute),
        3_600..86_400 => (secs / 3_600, Unit::Hour),
        86_400..WEEK => (secs / 86_400, Unit::Day),
        _ => (secs / WEEK, Unit::Week),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000 + secs)
    }

    fn thread(cwd: &str, name: &str, title: &str, secs: u64) -> Thread {
        let folder = format!("/fixture/.axio/sessions/{}", cwd.replace('/', "-"));
        Thread::new(
            PathBuf::from(format!("{folder}/{name}.jsonl")),
            Some(PathBuf::from(cwd)),
            title.into(),
            at(secs),
        )
    }

    /// Each group as one folder, named for its first thread's.
    fn folders(groups: Vec<Vec<Thread>>) -> Vec<Folder> {
        groups
            .into_iter()
            .map(|threads| Folder {
                dir: threads[0].path.parent().unwrap().to_path_buf(),
                threads,
                older: 0,
            })
            .collect()
    }

    fn model_of(folders: &[Folder]) -> Model {
        let mut m = Model::default();
        m.set_catalog(Arc::new(Catalog::build(folders)));
        m
    }

    /// A model of three projects: app (newest), lib, and old.
    fn model() -> Model {
        model_of(&folders(vec![
            vec![
                thread("/w/app", "a1", "Fix the parser", 100),
                thread("/w/app", "a2", "Add a test for the lexer", 500),
            ],
            vec![thread("/w/lib", "l1", "Speed up the parser", 300)],
            vec![thread("/w/old", "o1", "Rename things", 10)],
        ]))
    }

    /// The rows as text, for comparing whole lists.
    fn lines(m: &Model) -> Vec<String> {
        m.rows()
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                let mark = if m.selected() == Some(ix) { ">" } else { " " };
                let text = match *row {
                    Row::Heading(Heading::Pinned) => "# Pinned".to_string(),
                    Row::Heading(Heading::Projects) => "# Projects".to_string(),
                    Row::Project {
                        project,
                        open,
                        shown,
                    } => format!(
                        "{} {} ({shown})",
                        if open { "v" } else { ">" },
                        m.projects()[project].name
                    ),
                    Row::Thread { project, thread } => {
                        format!("  {}", m.thread(project, thread).shown_title())
                    }
                    Row::Older { project } => {
                        format!("  Show older ({})", m.projects()[project].older)
                    }
                };
                format!("{mark}{text}")
            })
            .collect()
    }

    #[test]
    fn projects_and_their_threads_go_newest_first() {
        let m = model();
        assert_eq!(
            lines(&m),
            [
                " # Projects",
                " v app (2)",
                "   Add a test for the lexer",
                "   Fix the parser",
                " v lib (1)",
                "   Speed up the parser",
                " v old (1)",
                "   Rename things",
            ]
        );
        assert_eq!(m.thread_count(), 4);
        // Each row's place among its siblings, for screen readers.
        let places: Vec<_> = (0..m.rows().len()).map(|ix| m.place(ix)).collect();
        assert_eq!(
            places,
            [
                None,
                Some((1, 3)),
                Some((1, 2)),
                Some((2, 2)),
                Some((2, 3)),
                Some((1, 1)),
                Some((3, 3)),
                Some((1, 1))
            ]
        );
        assert_eq!(m.projects()[0].key, PathBuf::from("/w/app"));
        assert_eq!(m.projects()[0].len(), 2);
        assert_eq!(m.selected(), None);
    }

    #[test]
    fn sessions_from_two_folders_of_one_project_are_one_project() {
        // Two paths that make the same folder name (`/w/a-b` and `/w/a/b`)
        // stay apart, and a project is whatever its sessions say they ran in.
        let t = |path: &str, cwd: &str, title: &str, secs| {
            Thread::new(path.into(), Some(cwd.into()), title.into(), at(secs))
        };
        let m = model_of(&folders(vec![
            vec![
                t("/s/-w-a-b-/1.jsonl", "/w/a-b", "one", 1),
                t("/s/-w-a-b-/2.jsonl", "/w/a/b", "two", 2),
            ],
            vec![t("/s/elsewhere/3.jsonl", "/w/a/b", "three", 3)],
        ]));
        assert_eq!(
            lines(&m),
            [
                " # Projects",
                " v b (2)",
                "   three",
                "   two",
                " v a-b (1)",
                "   one"
            ]
        );
        assert_eq!(
            m.projects()[0].folders,
            [PathBuf::from("/s/elsewhere"), PathBuf::from("/s/-w-a-b-")]
        );
    }

    #[test]
    fn sessions_that_do_not_say_where_they_ran_go_under_unknown_folder() {
        let t = |path: &str, title: &str| Thread::new(path.into(), None, title.into(), at(1));
        let m = model_of(&folders(vec![
            vec![t("/s/-w-x-/1.jsonl", "old one")],
            vec![t("/s/-w-y-/2.jsonl", "")],
        ]));
        assert_eq!(
            lines(&m),
            [
                " # Projects",
                " v Unknown folder (2)",
                "   old one",
                "   Untitled session"
            ]
        );
        assert_eq!(m.projects()[0].key, PathBuf::new());
        let mut m = m;
        m.set_query("untitled");
        assert_eq!(lines(&m).len(), 3, "the shown title is searched");
        m.set_query("unknown");
        assert_eq!(lines(&m).len(), 4);
    }

    #[test]
    fn a_title_is_kept_to_its_cap() {
        let long = format!("{}\u{e9}tail", "a".repeat(TITLE_CAP - 1));
        let t = Thread::new("/s/1.jsonl".into(), None, long, at(0));
        assert_eq!(t.title, "a".repeat(TITLE_CAP - 1));
        assert!(t.bytes() < 3 * TITLE_CAP);
    }

    #[test]
    fn a_shelf_keeps_each_folder_until_it_is_read_again_or_gone() {
        let mut shelf = Shelf::default();
        let mut read = folders(vec![
            vec![thread("/w/app", "a1", "Fix the parser", 100)],
            vec![thread("/w/lib", "l1", "Speed up the parser", 300)],
        ]);
        for f in read.clone() {
            shelf.put(f);
        }
        assert_eq!(shelf.catalog().thread_count(), 2);
        read[0].threads = vec![thread("/w/app", "a3", "Only this now", 50)];
        shelf.put(read[0].clone());
        let catalog = shelf.catalog();
        assert_eq!(catalog.thread_count(), 2);
        assert_eq!(catalog.projects()[1].name, "app");
        shelf.retain(&[read[1].dir.clone()]);
        assert_eq!(shelf.catalog().projects()[0].name, "lib");
        assert_eq!(shelf.catalog().thread_count(), 1);
    }

    #[test]
    fn a_project_with_older_sessions_ends_in_show_older() {
        let mut read = folders(vec![
            vec![thread("/w/app", "a1", "Fix the parser", 100)],
            vec![thread("/w/lib", "l1", "Speed up the parser", 300)],
        ]);
        read[0].older = 40;
        let mut m = model_of(&read);
        assert_eq!(
            lines(&m),
            [
                " # Projects",
                " v lib (1)",
                "   Speed up the parser",
                " v app (1)",
                "   Fix the parser",
                "   Show older (40)",
            ]
        );
        assert_eq!(m.place(5), None);
        m.select(5);
        assert_eq!(
            m.activate(),
            Some(Action::ShowOlder(vec![read[0].dir.clone()]))
        );
        m.left();
        assert_eq!(m.selected(), Some(3), "up from Show older to its project");
        m.right();
        m.right();
        m.next();
        assert_eq!(m.selected(), Some(5));
    }

    #[test]
    fn a_newer_catalog_keeps_the_cursor_on_its_thread() {
        let mut m = model();
        m.select(7); // "Rename things", in old
        let newer = folders(vec![
            vec![thread("/w/new", "n1", "Brand new", 900)],
            vec![
                thread("/w/app", "a1", "Fix the parser", 100),
                thread("/w/app", "a2", "Add a test for the lexer", 500),
            ],
            vec![thread("/w/old", "o1", "Rename things", 10)],
        ]);
        m.set_catalog(Arc::new(Catalog::build(&newer)));
        assert_eq!(lines(&m)[m.selected().unwrap()], ">  Rename things");
    }

    #[test]
    fn a_query_with_no_match_yet_selects_the_first_that_arrives() {
        let mut m = Model::default();
        m.set_query("parser");
        assert_eq!(m.selected(), None);
        m.set_catalog(Arc::new(Catalog::build(&folders(vec![vec![thread(
            "/w/lib",
            "l1",
            "Speed up the parser",
            300,
        )]]))));
        assert_eq!(lines(&m)[m.selected().unwrap()], ">  Speed up the parser");
    }

    #[test]
    fn the_filter_keeps_threads_with_every_word_in_title_or_project() {
        let mut m = model();
        m.set_query("PARSER");
        assert_eq!(
            lines(&m),
            [
                " # Projects",
                " v app (1)",
                ">  Fix the parser",
                " v lib (1)",
                "   Speed up the parser",
            ]
        );
        // A project's name counts as words of each of its threads.
        m.set_query("lib parser");
        assert_eq!(
            lines(&m),
            [" # Projects", " v lib (1)", ">  Speed up the parser"]
        );
        m.set_query("app");
        assert_eq!(lines(&m).len(), 4);
        m.set_query("nothing like this");
        assert!(lines(&m).is_empty());
        assert_eq!(m.selected(), None);
        m.set_query("  ");
        assert!(!m.filtering());
        assert_eq!(lines(&m).len(), 8);
    }

    #[test]
    fn the_filter_shows_matches_in_closed_projects_and_keeps_them_closed_after() {
        let mut m = model();
        m.toggle_open(Path::new("/w/lib"));
        assert!(lines(&m).contains(&" > lib (1)".to_string()));
        m.set_query("speed");
        assert_eq!(
            lines(&m),
            [" # Projects", " v lib (1)", ">  Speed up the parser"]
        );
        // Closing does nothing while filtering: every match stays in sight.
        m.toggle_open(Path::new("/w/lib"));
        assert_eq!(lines(&m).len(), 3);
        // The cursor's thread is out of sight again, so it goes up to lib.
        m.set_query("");
        assert_eq!(lines(&m)[4], ">> lib (1)");
    }

    #[test]
    fn pinned_projects_come_first_under_their_own_heading() {
        let mut m = model();
        m.toggle_pin(Path::new("/w/old"));
        assert!(m.is_pinned(Path::new("/w/old")));
        assert_eq!(
            lines(&m),
            [
                " # Pinned",
                " v old (1)",
                "   Rename things",
                " # Projects",
                " v app (2)",
                "   Add a test for the lexer",
                "   Fix the parser",
                " v lib (1)",
                "   Speed up the parser",
            ]
        );
        assert_eq!(m.place(1), Some((1, 1)));
        assert_eq!(m.place(4), Some((1, 2)));
        // A filter that leaves no pinned thread leaves no Pinned heading.
        m.set_query("parser");
        assert_eq!(lines(&m)[0], " # Projects");
        m.set_query("");
        m.toggle_pin(Path::new("/w/old"));
        assert_eq!(lines(&m)[0], " # Projects");
        assert_eq!(lines(&m).len(), 8);
    }

    #[test]
    fn up_and_down_move_over_projects_and_threads_but_not_headings() {
        let mut m = model();
        m.next();
        assert_eq!(m.selected(), Some(1));
        m.prev();
        assert_eq!(m.selected(), Some(1), "the top stays the top");
        for _ in 0..20 {
            m.next();
        }
        assert_eq!(m.selected(), Some(7), "the bottom stays the bottom");
        let mut fresh = model();
        fresh.prev();
        assert_eq!(fresh.selected(), Some(7), "up from nothing is the last");
        m.toggle_pin(Path::new("/w/lib"));
        // The cursor stays on its thread wherever the thread went.
        assert_eq!(lines(&m)[m.selected().unwrap()], ">  Rename things");
        m.select(2);
        assert_eq!(m.selected(), Some(2));
        m.next();
        assert_eq!(m.selected(), Some(4), "the heading between is skipped");
        m.select(3);
        assert_eq!(m.selected(), Some(4), "a heading cannot be selected");
    }

    #[test]
    fn left_and_right_close_open_and_move_between_a_project_and_its_threads() {
        let mut m = model();
        m.select(3); // "Fix the parser", in app
        m.left();
        assert_eq!(m.selected(), Some(1), "from a thread up to its project");
        m.left();
        assert_eq!(lines(&m)[..3], [" # Projects", ">> app (2)", " v lib (1)"]);
        m.left();
        assert_eq!(lines(&m)[1], ">> app (2)", "closed stays closed");
        m.right();
        assert_eq!(lines(&m)[1], ">v app (2)");
        m.right();
        assert_eq!(
            m.selected(),
            Some(2),
            "into the open project's first thread"
        );
        m.right();
        assert_eq!(m.selected(), Some(2), "a thread has nothing to its right");
        // Closing a project from outside takes the cursor up to it.
        m.toggle_open(Path::new("/w/app"));
        assert_eq!(m.selected(), Some(1));
    }

    #[test]
    fn enter_opens_a_thread_and_opens_or_closes_a_project() {
        let mut m = model();
        assert_eq!(m.activate(), None, "nothing selected, nothing happens");
        m.select(2);
        assert_eq!(
            m.activate(),
            Some(Action::Open(PathBuf::from(
                "/fixture/.axio/sessions/-w-app/a2.jsonl"
            )))
        );
        m.select(1);
        assert_eq!(m.activate(), None);
        assert_eq!(lines(&m)[1], ">> app (2)");
        assert_eq!(m.activate(), None);
        assert_eq!(lines(&m)[1], ">v app (2)");
        assert_eq!(m.activate_row(0), None, "a heading does nothing");
        assert_eq!(m.selected(), Some(1));
    }

    #[test]
    fn times_read_as_the_desktop_app_wrote_them() {
        let now = at(10 * 7 * 86_400);
        let ago_secs = |secs: u64| ago(now - Duration::from_secs(secs), now);
        assert_eq!(ago_secs(0), "now");
        assert_eq!(ago_secs(59), "now");
        assert_eq!(ago_secs(60), "1m");
        assert_eq!(ago_secs(3_599), "59m");
        assert_eq!(ago_secs(3_600), "1h");
        assert_eq!(ago_secs(86_399), "23h");
        assert_eq!(ago_secs(86_400), "1d");
        assert_eq!(ago_secs(6 * 86_400), "6d");
        assert_eq!(ago_secs(7 * 86_400), "1w");
        assert_eq!(ago_secs(30 * 86_400), "4w");
        // A clock set back shows a session from the future as new.
        assert_eq!(ago(now + Duration::from_secs(90), now), "now");
        let words = |secs: u64| ago_words(now - Duration::from_secs(secs), now);
        assert_eq!(words(5), "just now");
        assert_eq!(words(60), "1 minute ago");
        assert_eq!(words(2 * 3_600), "2 hours ago");
        assert_eq!(words(86_400), "1 day ago");
        assert_eq!(words(21 * 86_400), "3 weeks ago");
    }

    #[test]
    fn an_age_changes_at_its_next_unit_boundary() {
        let now = at(10 * 7 * 86_400);
        let next = |secs: u64| next_change(now - Duration::from_secs(secs), now).as_secs();
        assert_eq!(next(0), 60);
        assert_eq!(next(59), 1);
        assert_eq!(next(61), 59);
        assert_eq!(next(3_600 + 10), 3_590);
        assert_eq!(next(86_400 + 5), 86_395);
        assert_eq!(next(8 * 86_400), 6 * 86_400);
        assert_eq!(
            next_change(now + Duration::from_secs(30), now).as_secs(),
            90
        );
        // Each answer is exactly when the shown age moves on.
        for secs in [0, 59, 61, 3_599, 3_600, 86_399, 604_799, 700_000] {
            let then = now - Duration::from_secs(secs);
            let step = next_change(then, now);
            let before = now + step - Duration::from_secs(1);
            assert_eq!(ago(then, before), ago(then, now), "{secs}");
            assert_ne!(ago(then, now + step), ago(then, now), "{secs}");
        }
        // Of the rows drawn, whichever changes first: in the model, the
        // thread made 10 s after the epoch above is 10 s from a new week.
        let m = model();
        assert_eq!(m.next_age_change(0..99, now), Some(Duration::from_secs(10)));
        assert_eq!(m.next_age_change(2..3, now), Some(Duration::from_secs(500)));
        assert_eq!(m.next_age_change(0..2, now), None, "no thread in a heading");
        assert_eq!(Model::default().next_age_change(0..9, now), None);
    }

    #[test]
    fn five_thousand_threads_filter_quickly() {
        let mut read = Vec::new();
        for p in 0..50 {
            let cwd = format!("/w/project-{p}");
            read.push(
                (0..100)
                    .map(|t| {
                        thread(
                            &cwd,
                            &format!("t{t}"),
                            &format!("Task {t} in project {p}: parse the input"),
                            (p * 100 + t) as u64,
                        )
                    })
                    .collect(),
            );
        }
        let mut m = model_of(&folders(read));
        assert_eq!(m.thread_count(), 5_000);
        let start = std::time::Instant::now();
        for query in ["p", "pa", "par", "pars", "parse", "parse 7", "parse 77", ""] {
            m.set_query(query);
        }
        // Eight keystrokes over 5,000 threads; a debug build on a slow
        // runner is far inside this.
        let took = start.elapsed();
        assert!(took < Duration::from_millis(500), "{took:?}");
        assert_eq!(m.rows().len(), 1 + 50 + 5_000);
    }
}
