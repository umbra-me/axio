//! The side bar: the saved sessions under the axio home as projects, each
//! the folder its sessions ran in, with their threads under them, newest
//! first. A search field narrows it, projects open, close and pin, and the
//! keyboard does all of it. Choosing a thread emits [`OpenSession`]; the
//! side bar opens nothing itself.
//!
//! Sessions are read on the background executor, four sessions folders at
//! a time and at most a page of each, and the catalog is built there too;
//! the list takes a new one at most every [`PUBLISH_EVERY`]. Pins last as
//! long as the window: keeping them comes with the settings the app shares
//! with the terminal.

#[cfg(test)]
mod fixtures;
mod model;
mod scan;

pub use model::{
    Action, Catalog, Folder, Heading, Model, Project, Row, Shelf, Thread, ago, ago_words,
    next_change,
};

use crate::components::{self, Tone};
use crate::text_field::{TextField, TextFieldEvent, placeholder_color};
use crate::theme::Theme;
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    Hsla, KeyBinding, ListAlignment, ListOffset, ListState, Pixels, Role, SharedString,
    Subscription, Task, Window, actions, div, list, prelude::*, px, relative,
};
use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

// Sizes the theme does not have yet (the design note's list width, row
// height, gap between rows, nesting indent and focus ring).
const WIDTH: Pixels = px(264.);
const ROW: Pixels = px(30.);
const GAP: Pixels = px(1.);
const INDENT: Pixels = px(18.);
const RING: Pixels = px(2.);

/// Sessions folders read at once.
const READERS: usize = 4;
/// The least time between two catalogs shown while reading.
pub const PUBLISH_EVERY: Duration = Duration::from_millis(50);

actions!(
    sidebar,
    [
        /// The next row; from the search field, into the list.
        SelectNext,
        SelectPrev,
        /// Close the project, or go up from a thread to its project.
        Collapse,
        /// Open the project, or go down into its threads.
        Expand,
        /// Open the thread, show older sessions, or open or close the
        /// project.
        Confirm,
        /// Pin the project under the cursor, or unpin it.
        TogglePin,
        FocusSearch,
        /// Clear the search; when it is clear, back to the list.
        ClearSearch,
    ]
);

const SEARCH_KEY: &str = if cfg!(target_os = "macos") {
    "cmd-shift-k"
} else {
    "ctrl-shift-k"
};

/// The side bar's keys. Up, Down and Enter work from the search field too;
/// Down takes the cursor into the list. ⌘⇧K (Ctrl-Shift-K) reaches the field
/// from inside the side bar; the window routes it from elsewhere. Tab moves
/// between the field and the list, one stop each.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("down", SelectNext, Some("Sidebar")),
        KeyBinding::new("up", SelectPrev, Some("Sidebar")),
        KeyBinding::new("enter", Confirm, Some("Sidebar")),
        KeyBinding::new(SEARCH_KEY, FocusSearch, Some("Sidebar")),
        KeyBinding::new("left", Collapse, Some("List")),
        KeyBinding::new("right", Expand, Some("List")),
        KeyBinding::new("p", TogglePin, Some("List")),
        KeyBinding::new("/", FocusSearch, Some("List")),
        KeyBinding::new("escape", ClearSearch, Some("SidebarSearch")),
    ]);
}

/// The person chose a thread: the session file to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenSession {
    pub path: PathBuf,
}

/// Where reading the sessions stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Reading,
    Ready,
    /// The last read failed; the list shows what was read before it.
    Failed(String),
}

pub struct Sidebar {
    home: PathBuf,
    model: Model,
    status: Status,
    /// The folders read so far, shared with the reader.
    shelf: Arc<Mutex<Shelf>>,
    /// Sessions to read per folder, past the first page once "Show older"
    /// was chosen.
    limits: HashMap<PathBuf, usize>,
    list: ListState,
    /// The rows of each list item: a heading, or a project and its threads.
    items: Vec<Range<usize>>,
    list_focus: FocusHandle,
    search: Entity<TextField>,
    search_focus: FocusHandle,
    _search_events: Subscription,
    /// When the next age changes on screen, and the wait for it.
    tick: Option<(Instant, Task<()>)>,
    _reading: Option<Task<()>>,
    _activation: Subscription,
}

impl EventEmitter<OpenSession> for Sidebar {}

impl Focusable for Sidebar {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.list_focus.clone()
    }
}

impl Sidebar {
    /// The side bar over the sessions under `home`, which it starts reading.
    pub fn new(home: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Sidebar {
        // Ages wait while the window is in the background, and catch up as
        // it comes forward.
        let activation = cx.observe_window_activation(window, |_, _, cx| cx.notify());
        let search = cx.new(|cx| {
            TextField::new("Search threads", "Search threads", cx).with_search_shortcut(
                if cfg!(target_os = "macos") {
                    "Command+Shift+K"
                } else {
                    "Control+Shift+K"
                },
            )
        });
        let search_focus = search.read(cx).focus_handle(cx);
        let search_events = cx.subscribe(&search, |view, field, event, cx| match event {
            TextFieldEvent::Changed => {
                view.model.set_query(field.read(cx).text());
                view.items = items(view.model.rows());
                view.list.reset(view.items.len());
                view.list.scroll_to(ListOffset::default());
                cx.notify();
            }
        });
        let mut sidebar = Sidebar {
            home,
            model: Model::default(),
            status: Status::Reading,
            shelf: Arc::default(),
            limits: HashMap::new(),
            list: ListState::new(0, ListAlignment::Top, px(300.)),
            items: Vec::new(),
            list_focus: cx.focus_handle().tab_stop(true),
            search,
            search_focus,
            _search_events: search_events,
            tick: None,
            _reading: None,
            _activation: activation,
        };
        sidebar.reload(cx);
        sidebar
    }

    pub fn model(&self) -> &Model {
        &self.model
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    /// Reads the sessions again, keeping the search, pins, closed projects
    /// and the cursor, and what was read before until each folder is read.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.status = Status::Reading;
        cx.notify();
        let home = self.home.clone();
        let shelf = self.shelf.clone();
        let limits = Arc::new(self.limits.clone());
        let background = cx.background_executor().clone();
        self._reading = Some(cx.spawn(async move |view, cx| {
            let listed = background.spawn(async move { scan::folders(&home) }).await;
            let dirs = match listed {
                Ok(dirs) => dirs,
                Err(e) => {
                    view.update(cx, |view, cx| view.publish(None, Status::Failed(e), cx))
                        .ok();
                    return;
                }
            };
            let queue = Arc::new(Mutex::new(VecDeque::from(dirs.clone())));
            let read: Arc<Mutex<Vec<Result<Folder, String>>>> = Arc::default();
            let left = Arc::new(AtomicUsize::new(dirs.len()));
            let _readers: Vec<Task<()>> = (0..READERS.min(dirs.len()))
                .map(|_| {
                    let (queue, read, left, limits) =
                        (queue.clone(), read.clone(), left.clone(), limits.clone());
                    background.spawn(async move {
                        loop {
                            let next = queue.lock().unwrap().pop_front();
                            let Some(dir) = next else { break };
                            let limit = limits.get(&dir).copied().unwrap_or(scan::PAGE);
                            let folder = scan::folder(&dir, limit);
                            read.lock().unwrap().push(folder);
                            left.fetch_sub(1, Ordering::SeqCst);
                        }
                    })
                })
                .collect();
            let mut listed = Some(dirs);
            let mut error = None;
            loop {
                let finished = left.load(Ordering::SeqCst) == 0;
                let batch = std::mem::take(&mut *read.lock().unwrap());
                if !batch.is_empty() || listed.is_some() || finished {
                    let shelf = shelf.clone();
                    let gone = listed.take();
                    let (catalog, failed) = background
                        .spawn(async move {
                            let mut shelf = shelf.lock().unwrap();
                            if let Some(dirs) = gone {
                                shelf.retain(&dirs);
                            }
                            let mut failed = None;
                            for folder in batch {
                                match folder {
                                    Ok(folder) => shelf.put(folder),
                                    Err(e) => failed = Some(e),
                                }
                            }
                            (Arc::new(shelf.catalog()), failed)
                        })
                        .await;
                    error = failed.or(error);
                    let status = match (&error, finished) {
                        (_, false) => Status::Reading,
                        (Some(e), true) => Status::Failed(e.clone()),
                        (None, true) => Status::Ready,
                    };
                    let shown = view.update(cx, |view, cx| view.publish(Some(catalog), status, cx));
                    if shown.is_err() {
                        return;
                    }
                }
                if finished {
                    return;
                }
                background.timer(PUBLISH_EVERY).await;
            }
        }));
    }

    /// Shows what the reader has, if anything new, and where it stands.
    fn publish(&mut self, catalog: Option<Arc<Catalog>>, status: Status, cx: &mut Context<Self>) {
        if let Some(catalog) = catalog {
            let top = self.top();
            self.model.set_catalog(catalog);
            self.layout(top);
        }
        self.status = status;
        cx.notify();
    }

    /// Groups the rows into list items again, keeping the scroll where it
    /// was (`top`, in pixels) and the cursor in sight.
    fn layout(&mut self, top: Pixels) {
        self.items = items(self.model.rows());
        self.list.reset(self.items.len());
        self.list.scroll_to(self.offset_at(top));
        self.reveal();
    }

    fn height(rows: &Range<usize>) -> Pixels {
        (ROW + GAP) * rows.len() as f32
    }

    /// The scroll position, in pixels from the top.
    fn top(&self) -> Pixels {
        let at = self.list.logical_scroll_top();
        let above: Pixels = self.items.iter().take(at.item_ix).map(Self::height).sum();
        above + at.offset_in_item
    }

    fn offset_at(&self, mut y: Pixels) -> ListOffset {
        for (ix, rows) in self.items.iter().enumerate() {
            let h = Self::height(rows);
            if y < h {
                return ListOffset {
                    item_ix: ix,
                    offset_in_item: y,
                };
            }
            y -= h;
        }
        ListOffset {
            item_ix: self.items.len(),
            offset_in_item: px(0.),
        }
    }

    /// Scrolls just enough to show the cursor's row.
    fn reveal(&mut self) {
        let Some(row) = self.model.selected() else {
            return;
        };
        let Some(item) = self.items.iter().position(|r| r.contains(&row)) else {
            return;
        };
        let above: Pixels = self.items[..item].iter().map(Self::height).sum();
        let at = above + (ROW + GAP) * (row - self.items[item].start) as f32;
        let view = self.list.viewport_bounds().size.height;
        if let Some(top) = scroll_for(at, ROW + GAP, self.top(), view) {
            self.list.scroll_to(self.offset_at(top));
        }
    }

    fn moved(&mut self, cx: &mut Context<Self>) {
        let top = self.top();
        self.layout(top);
        cx.notify();
    }

    fn select_next(&mut self, _: &SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_focus.is_focused(window) {
            window.focus(&self.list_focus, cx);
            if self.model.selected().is_some() {
                return self.moved(cx);
            }
        }
        self.model.next();
        self.moved(cx);
    }

    fn select_prev(&mut self, _: &SelectPrev, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_focus.is_focused(window) {
            self.model.prev();
            self.moved(cx);
        }
    }

    fn collapse(&mut self, _: &Collapse, _: &mut Window, cx: &mut Context<Self>) {
        self.model.left();
        self.moved(cx);
    }

    fn expand(&mut self, _: &Expand, _: &mut Window, cx: &mut Context<Self>) {
        self.model.right();
        self.moved(cx);
    }

    fn confirm(&mut self, _: &Confirm, _: &mut Window, cx: &mut Context<Self>) {
        let action = self.model.activate();
        self.act(action, cx);
    }

    fn act(&mut self, action: Option<Action>, cx: &mut Context<Self>) {
        match action {
            Some(Action::Open(path)) => cx.emit(OpenSession { path }),
            Some(Action::ShowOlder(folders)) => {
                for dir in folders {
                    *self.limits.entry(dir).or_insert(scan::PAGE) += scan::PAGE;
                }
                self.reload(cx);
            }
            None => {}
        }
        self.moved(cx);
    }

    fn toggle_pin(&mut self, _: &TogglePin, _: &mut Window, cx: &mut Context<Self>) {
        let project = match self.model.selected().map(|ix| self.model.rows()[ix]) {
            Some(
                Row::Project { project, .. } | Row::Thread { project, .. } | Row::Older { project },
            ) => project,
            _ => return,
        };
        let key = self.model.projects()[project].key.clone();
        self.model.toggle_pin(&key);
        self.moved(cx);
    }

    fn focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.search_focus, cx);
        cx.notify();
    }

    fn clear_search(&mut self, _: &ClearSearch, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.query().is_empty() {
            window.focus(&self.list_focus, cx);
        } else {
            self.search
                .update(cx, |field, cx| field.set_text("", window, cx));
        }
        self.moved(cx);
    }

    fn click(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.list_focus, cx);
        let action = self.model.activate_row(ix);
        self.act(action, cx);
    }

    fn click_pin(&mut self, key: &Path, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.model.toggle_pin(key);
        self.moved(cx);
    }

    /// Asks to draw again when the next age on screen changes, unless an
    /// earlier wait is set or the window is in the background.
    fn tick_in(&mut self, wait: Duration, window: &Window, cx: &mut Context<Self>) {
        if !window.is_window_active() {
            return;
        }
        let at = Instant::now() + wait;
        if self.tick.as_ref().is_some_and(|(set, _)| *set <= at) {
            return;
        }
        let task = cx.spawn(async move |view, cx| {
            cx.background_executor().timer(wait).await;
            view.update(cx, |view, cx| {
                view.tick = None;
                cx.notify();
            })
            .ok();
        });
        self.tick = Some((at, task));
    }

    fn search_field(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx);
        let accent = theme.colors.accent;
        let focused = self.search_focus.is_focused(window);
        div()
            .id("sidebar-search")
            .key_context("SidebarSearch")
            .font_family(theme.font.sans.clone())
            .text_size(theme.font.body)
            .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                window.focus(&view.search_focus, cx);
                cx.notify();
            }))
            .mx(theme.space.sm)
            .mb(theme.space.sm)
            .h(ROW)
            .px(theme.space.sm)
            .flex()
            .flex_row()
            .items_center()
            .rounded(theme.space.radius)
            .border_1()
            .border_color(theme.colors.border)
            .when(focused, |el| el.bg(theme.colors.hover))
            .when(focused && window.last_input_was_keyboard(), |s| {
                s.border(RING).border_color(accent)
            })
            .cursor_text()
            .child(self.search.clone())
            .into_any_element()
    }

    /// List item `ix`: a heading, or a project with its threads in a group
    /// under it, so screen readers hear the same tree the eye sees.
    fn item(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(rows) = self.items.get(ix).cloned() else {
            return div().into_any_element();
        };
        let now = SystemTime::now();
        if let Some(wait) = self.model.next_age_change(rows.clone(), now) {
            self.tick_in(wait, window, cx);
        }
        // The ring shows for the keyboard only, as `focus_visible` does.
        let ring = self.list_focus.is_focused(window) && window.last_input_was_keyboard();
        let theme = Theme::get(cx);
        let row_at = |row: usize| self.model.rows()[row];
        match row_at(rows.start) {
            Row::Heading(heading) => {
                let name = match heading {
                    Heading::Pinned => "Pinned",
                    Heading::Projects => "Projects",
                };
                div()
                    .id(SharedString::from(format!("heading:{name}")))
                    .role(Role::Heading)
                    .aria_level(2)
                    .aria_label(name)
                    .h(ROW + GAP)
                    .px(theme.space.sm)
                    .pb(theme.space.xs)
                    .flex()
                    .items_end()
                    .font_family(theme.font.sans.clone())
                    .text_size(theme.font.small)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.colors.muted)
                    .child(name)
                    .into_any_element()
            }
            Row::Project {
                project,
                open,
                shown,
            } => {
                let p = &self.model.projects()[project];
                let selected = self.model.selected() == Some(rows.start);
                let (at, of) = self.model.place(rows.start).unwrap_or((1, 1));
                let header = self.project_row(rows.start, project, open, shown, ring, cx);
                let mut group = Vec::new();
                for row in rows.start + 1..rows.end {
                    group.push(match row_at(row) {
                        Row::Thread { project, thread } => {
                            self.thread_row(row, project, thread, ring, now, cx)
                        }
                        Row::Older { project } => self.older_row(row, project, ring, cx),
                        _ => continue,
                    });
                }
                div()
                    .id(SharedString::from(format!("project:{}", p.key.display())))
                    .role(Role::TreeItem)
                    .aria_label(project_label(&p.name, shown, self.model.filtering()))
                    .aria_level(1)
                    .aria_position_in_set(at)
                    .aria_size_of_set(of)
                    .aria_expanded(open)
                    .aria_selected(selected)
                    .when(selected, |el| el.aria_active_descendant())
                    .flex()
                    .flex_col()
                    .child(header)
                    .when(open, |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!("threads:{}", p.key.display())))
                                .role(Role::Group)
                                .aria_label(SharedString::from(format!("Threads in {}", p.name)))
                                .flex()
                                .flex_col()
                                .children(group),
                        )
                    })
                    .into_any_element()
            }
            _ => div().into_any_element(),
        }
    }

    /// The look every row shares, and its click.
    fn row_base(
        &self,
        id: SharedString,
        row: usize,
        ring: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = Theme::get(cx);
        let selected = self.model.selected() == Some(row);
        let (raised, hover, accent) =
            (theme.colors.raised, theme.colors.hover, theme.colors.accent);
        div()
            .id(id)
            .debug_selector(|| format!("sidebar-row-{row}"))
            .h(ROW)
            .mb(GAP)
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(theme.space.xs)
            .px(theme.space.sm)
            .rounded(theme.space.radius)
            .font_family(theme.font.sans.clone())
            .line_height(relative(theme.font.line))
            .cursor_pointer()
            .when(selected, |el| el.bg(hover))
            .when(selected && ring, |el| el.border(RING).border_color(accent))
            .when(!selected, |el| el.hover(move |s| s.bg(raised)))
            .on_click(
                cx.listener(move |view, _: &ClickEvent, window, cx| view.click(row, window, cx)),
            )
    }

    fn project_row(
        &self,
        row: usize,
        project: usize,
        open: bool,
        shown: usize,
        ring: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = self.model.projects()[project].key.display();
        let base = self.row_base(format!("row:project:{key}").into(), row, ring, cx);
        let theme = Theme::get(cx);
        let selected = self.model.selected() == Some(row);
        let quiet = quiet_color(theme, selected);
        let raised = theme.colors.raised;
        let p = &self.model.projects()[project];
        let pinned = self.model.is_pinned(&p.key);
        let key = p.key.clone();
        let pin = div()
            .id(SharedString::from(format!("pin:{}", p.key.display())))
            .role(Role::Button)
            .aria_label(SharedString::from(format!(
                "{} {}",
                if pinned { "Unpin" } else { "Pin" },
                p.name
            )))
            .aria_keyshortcuts("P")
            .flex_shrink_0()
            .px(theme.space.xs)
            .rounded(theme.space.radius)
            .text_size(theme.font.small)
            .text_color(quiet)
            .hover(move |s| s.bg(raised))
            .when(!selected, |el| {
                el.opacity(0.)
                    .group_hover("sidebar-project", |s| s.opacity(1.))
            })
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.click_pin(&key, cx)))
            .child(if pinned { "Unpin" } else { "Pin" });
        base.group("sidebar-project")
            .child(
                div()
                    .w(px(12.))
                    .flex_shrink_0()
                    .text_size(theme.font.small)
                    .text_color(quiet)
                    .child(if open { "▾" } else { "▸" }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(theme.font.body)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.colors.text)
                    .child(p.name.clone()),
            )
            .when(!open || self.model.filtering(), |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .text_size(theme.font.small)
                        .text_color(quiet)
                        .child(shown.to_string()),
                )
            })
            .child(pin)
            .into_any_element()
    }

    fn thread_row(
        &self,
        row: usize,
        project: usize,
        thread: usize,
        ring: bool,
        now: SystemTime,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.model.thread(project, thread);
        let base = self.row_base(
            format!("row:thread:{}", t.path.display()).into(),
            row,
            ring,
            cx,
        );
        let theme = Theme::get(cx);
        let selected = self.model.selected() == Some(row);
        let quiet = quiet_color(theme, selected);
        let (at, of) = self.model.place(row).unwrap_or((1, 1));
        let label = format!("{}, {}", t.shown_title(), ago_words(t.modified, now));
        // The row's own role and name sit on a wrapper, so the row's id is
        // the session's path and the look stays shared.
        div()
            .id(SharedString::from(format!("thread:{}", t.path.display())))
            .role(Role::TreeItem)
            .aria_label(label)
            .aria_level(2)
            .aria_position_in_set(at)
            .aria_size_of_set(of)
            .aria_selected(selected)
            .when(selected, |el| el.aria_active_descendant())
            .child(
                base.pl(INDENT + theme.space.sm)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(theme.font.body)
                            .text_color(if t.title.is_empty() {
                                quiet
                            } else {
                                theme.colors.text
                            })
                            .child(t.shown_title().to_string()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(theme.font.small)
                            .text_color(quiet)
                            .child(ago(t.modified, now)),
                    ),
            )
            .into_any_element()
    }

    fn older_row(
        &self,
        row: usize,
        project: usize,
        ring: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = &self.model.projects()[project];
        let base = self.row_base(
            format!("row:older:{}", p.key.display()).into(),
            row,
            ring,
            cx,
        );
        let theme = Theme::get(cx);
        let selected = self.model.selected() == Some(row);
        div()
            .id(SharedString::from(format!("older:{}", p.key.display())))
            .role(Role::Button)
            .aria_label(SharedString::from(format!(
                "Show older sessions in {}, {} more",
                p.name, p.older
            )))
            .aria_selected(selected)
            .when(selected, |el| el.aria_active_descendant())
            .child(
                base.pl(INDENT + theme.space.sm)
                    .text_size(theme.font.small)
                    .text_color(quiet_color(theme, selected))
                    .child(format!("Show older ({})", p.older)),
            )
            .into_any_element()
    }

    fn body(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx);
        let note = note(
            self.model.rows().is_empty(),
            self.model.filtering(),
            &self.status,
            self.model.query(),
        );
        let ring = self.list_focus.is_focused(window)
            && window.last_input_was_keyboard()
            && self.model.selected().is_none();
        let tree = div()
            .id("sidebar-list")
            .key_context("List")
            .track_focus(&self.list_focus)
            .role(Role::Tree)
            .aria_label("Projects and threads")
            .flex_1()
            .min_h(px(0.))
            .px(theme.space.xs)
            .rounded(theme.space.radius)
            .when(ring, |el| el.border(RING).border_color(theme.colors.accent));
        let tree = match note {
            Some(words) => tree
                .px(theme.space.md)
                .py(theme.space.sm)
                .child(components::text(theme, Tone::Muted, words)),
            None => tree.child(list(self.list.clone(), cx.processor(Self::item)).size_full()),
        };
        let failed = matches!(self.status, Status::Failed(_)).then(|| {
            div()
                .id("sidebar-failed")
                .role(Role::Alert)
                .aria_label("Couldn't read threads.")
                .mx(theme.space.sm)
                .mb(theme.space.sm)
                .flex()
                .flex_row()
                .items_center()
                .gap(theme.space.sm)
                .child(components::text(theme, Tone::Error, "Couldn't read threads.").flex_1())
                .child(components::button(
                    theme,
                    "sidebar-retry",
                    "Retry",
                    cx.listener(|view, _: &ClickEvent, _, cx| view.reload(cx)),
                ))
        });
        div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .children(failed)
            .child(tree)
            .into_any_element()
    }
}

/// The list items over `rows`: each heading alone, each project with the
/// rows under it.
fn items(rows: &[Row]) -> Vec<Range<usize>> {
    let mut items: Vec<Range<usize>> = Vec::new();
    for (ix, row) in rows.iter().enumerate() {
        match row {
            Row::Heading(_) | Row::Project { .. } => items.push(ix..ix + 1),
            Row::Thread { .. } | Row::Older { .. } => {
                if let Some(last) = items.last_mut() {
                    last.end = ix + 1;
                }
            }
        }
    }
    items
}

/// Where to scroll so a row at `at`, `height` tall, is in a view of
/// `view` from `top`; `None` when it is already.
fn scroll_for(at: Pixels, height: Pixels, top: Pixels, view: Pixels) -> Option<Pixels> {
    if view <= px(0.) {
        None // not laid out yet
    } else if at < top {
        Some(at)
    } else if at + height > top + view {
        Some(at + height - view)
    } else {
        None
    }
}

/// The words in place of the list, when it has no rows. While sessions are
/// still being read nothing is said yet: rows appear as they are read.
fn note(empty: bool, filtering: bool, status: &Status, query: &str) -> Option<String> {
    if !empty {
        return None;
    }
    Some(match status {
        Status::Reading => String::new(),
        Status::Failed(_) => String::new(), // the alert above says it
        Status::Ready if filtering => format!("No threads match “{}”", query.trim()),
        Status::Ready => "No projects yet.".to_string(),
    })
}

/// Quiet text in a row (ages, counts): muted, but the body colour on the
/// selected row's layer, for the same reason.
fn quiet_color(theme: &Theme, selected: bool) -> Hsla {
    placeholder_color(theme, selected)
}

/// A project row's name for screen readers.
fn project_label(name: &str, threads: usize, filtering: bool) -> String {
    let what = match (threads, filtering) {
        (1, false) => "1 thread".to_string(),
        (n, false) => format!("{n} threads"),
        (1, true) => "1 matching thread".to_string(),
        (n, true) => format!("{n} matching threads"),
    };
    format!("{name}, {what}")
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !window.is_window_active() {
            self.tick = None;
        }
        let search = self.search_field(window, cx);
        let body = self.body(window, cx);
        let theme = Theme::get(cx);
        div()
            .id("sidebar")
            .key_context("Sidebar")
            .role(Role::Navigation)
            .aria_label("Sessions")
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_prev))
            .on_action(cx.listener(Self::collapse))
            .on_action(cx.listener(Self::expand))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::toggle_pin))
            .on_action(cx.listener(Self::focus_search))
            .on_action(cx.listener(Self::clear_search))
            .w(WIDTH)
            .h_full()
            .flex()
            .flex_col()
            .pt(theme.space.sm)
            .bg(theme.colors.background)
            .border_r_1()
            .border_color(theme.colors.border)
            .text_color(theme.colors.text)
            .child(search)
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::Home;
    use super::*;
    use crate::theme::{Mode, Theme};
    use gpui::{Entity, TestAppContext, VisualTestContext, point};
    use std::cell::RefCell;
    use std::rc::Rc;

    const MIN: Duration = Duration::from_secs(60);

    /// Two projects: app (newest, two threads) and lib (one thread).
    fn home(name: &str) -> Home {
        let home = Home::new(name);
        home.session("/w/app", "a1", &["Fix the parser"], 5 * MIN);
        home.session("/w/app", "a2", &["Add a lexer test"], MIN);
        home.session("/w/lib", "l1", &["Speed up the parser"], 3 * MIN);
        home
    }

    struct Open {
        view: Entity<Sidebar>,
        opened: Rc<RefCell<Vec<PathBuf>>>,
    }

    async fn open(home: &Home, cx: &mut TestAppContext) -> (Open, VisualTestContext) {
        cx.update(|cx| {
            cx.set_global(Theme::new(Mode::Light));
            crate::keys::init(None, cx);
            bind_keys(cx);
        });
        let path = home.0.clone();
        let window = cx
            .update(|cx| {
                cx.open_window(Default::default(), |window, cx| {
                    cx.new(|cx| Sidebar::new(path, window, cx))
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut cx).unwrap();
        let opened = Rc::new(RefCell::new(Vec::new()));
        let seen = opened.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, event: &OpenSession, _| {
                seen.borrow_mut().push(event.path.clone())
            })
            .detach();
        });
        let open = Open { view, opened };
        settle(&open, &mut cx);
        (open, cx)
    }

    /// Runs the reader to its end, through its waits between catalogs.
    fn settle(open: &Open, cx: &mut VisualTestContext) {
        for _ in 0..100 {
            cx.run_until_parked();
            if open.view.read_with(cx, |v, _| v.status != Status::Reading) {
                return;
            }
            cx.executor().advance_clock(PUBLISH_EVERY);
        }
        panic!("the sessions were never read");
    }

    fn titles(open: &Open, cx: &mut VisualTestContext) -> Vec<String> {
        open.view.read_with(cx, |view, _| {
            let m = view.model();
            m.rows()
                .iter()
                .enumerate()
                .map(|(ix, row)| {
                    let mark = if m.selected() == Some(ix) { ">" } else { " " };
                    let text = match *row {
                        Row::Heading(h) => format!("# {h:?}"),
                        Row::Project { project, open, .. } => format!(
                            "{} {}",
                            if open { "v" } else { ">" },
                            m.projects()[project].name
                        ),
                        Row::Thread { project, thread } => {
                            format!("  {}", m.thread(project, thread).shown_title())
                        }
                        Row::Older { .. } => "  Show older".to_string(),
                    };
                    format!("{mark}{text}")
                })
                .collect()
        })
    }

    fn focus(open: &Open, cx: &mut VisualTestContext, search: bool) {
        let view = open.view.clone();
        cx.update(|window, cx| {
            let v = view.read(cx);
            let handle = if search {
                v.search_focus.clone()
            } else {
                v.list_focus.clone()
            };
            window.focus(&handle, cx);
        });
        cx.run_until_parked();
    }

    fn focused(open: &Open, cx: &mut VisualTestContext) -> (bool, bool) {
        let view = open.view.clone();
        cx.update(|window, cx| {
            let v = view.read(cx);
            (
                v.search_focus.is_focused(window),
                v.list_focus.is_focused(window),
            )
        })
    }

    #[gpui::test]
    async fn sessions_are_read_in_the_background_and_listed_by_project(cx: &mut TestAppContext) {
        let home = home("view-list");
        let (open, mut cx) = open(&home, cx).await;
        assert_eq!(
            open.view.read_with(&cx, |v, _| v.status.clone()),
            Status::Ready
        );
        assert_eq!(
            titles(&open, &mut cx),
            [
                " # Projects",
                " v app",
                "   Add a lexer test",
                "   Fix the parser",
                " v lib",
                "   Speed up the parser",
            ]
        );
        // A session saved later shows on the next read.
        home.session("/w/new", "n1", &["Brand new"], Duration::ZERO);
        open.view.update(&mut cx, |v, cx| v.reload(cx));
        settle(&open, &mut cx);
        assert_eq!(titles(&open, &mut cx)[1], " v new");
    }

    #[gpui::test]
    async fn an_empty_home_reads_as_no_projects(cx: &mut TestAppContext) {
        let home = Home::new("view-empty");
        let (open, cx) = open(&home, cx).await;
        let (status, rows) = open
            .view
            .read_with(&cx, |v, _| (v.status.clone(), v.model().rows().len()));
        assert_eq!((status, rows), (Status::Ready, 0));
    }

    #[gpui::test]
    async fn a_failed_read_keeps_what_was_read_and_offers_a_retry(cx: &mut TestAppContext) {
        let home = home("view-failed");
        let (open, mut cx) = open(&home, cx).await;
        let before = titles(&open, &mut cx);
        // The sessions folder becomes something that cannot be listed.
        let sessions = home.0.join("sessions");
        std::fs::rename(&sessions, home.0.join("moved")).unwrap();
        std::fs::write(&sessions, "").unwrap();
        open.view.update(&mut cx, |v, cx| v.reload(cx));
        settle(&open, &mut cx);
        assert!(matches!(
            open.view.read_with(&cx, |v, _| v.status.clone()),
            Status::Failed(_)
        ));
        assert_eq!(titles(&open, &mut cx), before);
        assert!(cx.debug_bounds("sidebar-row-1").is_some(), "still drawn");
        // Put back, a retry reads again.
        std::fs::remove_file(&sessions).unwrap();
        std::fs::rename(home.0.join("moved"), &sessions).unwrap();
        open.view.update(&mut cx, |v, cx| v.reload(cx));
        settle(&open, &mut cx);
        assert_eq!(
            open.view.read_with(&cx, |v, _| v.status.clone()),
            Status::Ready
        );
    }

    #[gpui::test]
    async fn the_keys_move_open_close_and_pin(cx: &mut TestAppContext) {
        let home = home("view-keys");
        let (open, mut cx) = open(&home, cx).await;
        focus(&open, &mut cx, false);
        cx.simulate_keystrokes("down down enter");
        assert_eq!(
            *open.opened.borrow(),
            [home.0.join("sessions/--w-app-/a2.jsonl")]
        );
        cx.simulate_keystrokes("left left");
        assert_eq!(titles(&open, &mut cx)[1], ">> app");
        cx.simulate_keystrokes("right right down");
        assert_eq!(titles(&open, &mut cx)[3], ">  Fix the parser");
        // P pins the cursor's project, wherever the cursor is in it.
        cx.simulate_keystrokes("down down p");
        assert_eq!(
            titles(&open, &mut cx)[..3],
            [" # Pinned", " v lib", ">  Speed up the parser"]
        );
        cx.simulate_keystrokes("p");
        assert_eq!(titles(&open, &mut cx)[0], " # Projects");
        assert_eq!(
            open.opened.borrow().len(),
            1,
            "only Enter on a thread opens"
        );
    }

    #[gpui::test]
    async fn tab_stops_once_at_the_search_field_and_once_at_the_list(cx: &mut TestAppContext) {
        let home = home("view-tab");
        let (open, mut cx) = open(&home, cx).await;
        focus(&open, &mut cx, true);
        cx.update(|window, cx| window.focus_next(cx));
        assert_eq!(focused(&open, &mut cx), (false, true));
        cx.update(|window, cx| window.focus_next(cx));
        assert_eq!(focused(&open, &mut cx), (true, false), "and round again");
        cx.update(|window, cx| window.focus_prev(cx));
        assert_eq!(focused(&open, &mut cx), (false, true));
    }

    #[gpui::test]
    async fn enter_commits_search_composition_before_opening_a_thread(cx: &mut TestAppContext) {
        use gpui::EntityInputHandler;
        let home = home("search-compose");
        let (open, mut cx) = open(&home, cx).await;
        focus(&open, &mut cx, true);
        let field = open.view.read_with(&cx, |view, _| view.search.clone());
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(None, "speed", None, window, cx);
            })
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        assert!(open.opened.borrow().is_empty());
        assert!(!field.read_with(&cx, |field, _| field.is_composing()));
        cx.simulate_keystrokes("enter");
        assert_eq!(
            *open.opened.borrow(),
            [home.0.join("sessions/--w-lib-/l1.jsonl")]
        );
    }

    #[gpui::test]
    async fn enter_just_after_an_ime_commit_stays_in_search(cx: &mut TestAppContext) {
        use gpui::EntityInputHandler;
        let home = home("search-commit");
        let (open, mut cx) = open(&home, cx).await;
        focus(&open, &mut cx, true);
        let field = open.view.read_with(&cx, |view, _| view.search.clone());
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(None, "speed", None, window, cx)
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_text_in_range(None, "speed", window, cx)
            })
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        assert!(open.opened.borrow().is_empty());
        cx.simulate_keystrokes("enter");
        assert_eq!(
            *open.opened.borrow(),
            [home.0.join("sessions/--w-lib-/l1.jsonl")]
        );
    }

    #[gpui::test]
    async fn search_replaces_the_selected_text(cx: &mut TestAppContext) {
        let home = home("search-select");
        let (open, mut cx) = open(&home, cx).await;
        focus(&open, &mut cx, true);
        cx.simulate_input("parser");
        cx.simulate_keystrokes("secondary-a");
        cx.simulate_input("speed");
        assert_eq!(
            open.view
                .read_with(&cx, |v, _| v.model().query().to_string()),
            "speed"
        );
    }

    #[gpui::test]
    async fn the_search_narrows_the_list_and_enter_opens_the_first_match(cx: &mut TestAppContext) {
        let home = home("view-search");
        let (open, mut cx) = open(&home, cx).await;
        focus(&open, &mut cx, false);
        cx.simulate_keystrokes("/");
        cx.simulate_input("Parsers");
        cx.simulate_keystrokes("backspace");
        let query = open
            .view
            .read_with(&cx, |v, _| v.model().query().to_string());
        assert_eq!(query, "Parser");
        assert_eq!(
            titles(&open, &mut cx),
            [
                " # Projects",
                " v app",
                ">  Fix the parser",
                " v lib",
                "   Speed up the parser",
            ]
        );
        // Typing never moves the cursor out of the field: p and / are text.
        cx.simulate_input(" p/");
        let query = open
            .view
            .read_with(&cx, |v, _| v.model().query().to_string());
        assert_eq!(query, "Parser p/");
        cx.simulate_keystrokes("escape");
        assert!(titles(&open, &mut cx).len() == 6, "escape clears");
        cx.simulate_input("speed");
        cx.simulate_keystrokes("enter");
        assert_eq!(
            *open.opened.borrow(),
            [home.0.join("sessions/--w-lib-/l1.jsonl")]
        );
        // Down goes into the list without moving off the first match.
        cx.simulate_keystrokes("escape down down");
        assert_eq!(focused(&open, &mut cx), (false, true));
    }

    #[gpui::test]
    async fn a_click_on_a_thread_opens_it_and_on_a_project_closes_it(cx: &mut TestAppContext) {
        let home = home("view-click");
        let (open, mut cx) = open(&home, cx).await;
        let row = cx.debug_bounds("sidebar-row-3").expect("row 3 drawn");
        cx.simulate_click(row.center(), Default::default());
        assert_eq!(
            *open.opened.borrow(),
            [home.0.join("sessions/--w-app-/a1.jsonl")]
        );
        let header = cx.debug_bounds("sidebar-row-1").expect("row 1 drawn");
        cx.simulate_click(
            point(header.left() + px(20.), header.center().y),
            Default::default(),
        );
        assert_eq!(titles(&open, &mut cx)[1], ">> app");
    }

    #[gpui::test]
    async fn the_cursor_stays_in_sight_across_a_reload(cx: &mut TestAppContext) {
        let home = Home::new("view-reveal");
        for n in 0..60 {
            home.session(&format!("/w/p{n}"), "1", &[&format!("Task {n}")], MIN * n);
        }
        let (open, mut cx) = open(&home, cx).await;
        focus(&open, &mut cx, false);
        cx.simulate_keystrokes("up"); // the last row, far below the fold
        let last = open
            .view
            .read_with(&cx, |v, _| v.model().selected().unwrap());
        let selector: &'static str = format!("sidebar-row-{last}").leak();
        assert!(cx.debug_bounds(selector).is_some(), "scrolled to it");
        assert!(
            cx.debug_bounds("sidebar-row-1").is_none(),
            "the top is out of sight"
        );
        home.session("/w/newer", "1", &["Newer"], Duration::ZERO);
        open.view.update(&mut cx, |v, cx| v.reload(cx));
        settle(&open, &mut cx);
        let moved = open
            .view
            .read_with(&cx, |v, _| v.model().selected().unwrap());
        assert_eq!(moved, last + 2, "a project and its thread came in above");
        let selector: &'static str = format!("sidebar-row-{moved}").leak();
        assert!(cx.debug_bounds(selector).is_some(), "still in sight");
    }

    #[gpui::test]
    async fn show_older_reads_the_next_page(cx: &mut TestAppContext) {
        let home = Home::new("view-older");
        for n in 0..scan::PAGE as u64 + 3 {
            home.session(
                "/w/app",
                &format!("{n}"),
                &["A task"],
                Duration::from_secs(n),
            );
        }
        let (open, mut cx) = open(&home, cx).await;
        assert_eq!(
            open.view.read_with(&cx, |v, _| v.model().thread_count()),
            scan::PAGE
        );
        focus(&open, &mut cx, false);
        cx.simulate_keystrokes("up");
        assert_eq!(titles(&open, &mut cx).last().unwrap(), ">  Show older");
        cx.simulate_keystrokes("enter");
        settle(&open, &mut cx);
        assert_eq!(
            open.view.read_with(&cx, |v, _| v.model().thread_count()),
            scan::PAGE + 3
        );
        assert!(
            !titles(&open, &mut cx)
                .iter()
                .any(|t| t.contains("Show older"))
        );
    }

    #[gpui::test]
    async fn ages_are_drawn_again_when_they_change_while_in_front(cx: &mut TestAppContext) {
        let home = home("view-ages");
        let (open, mut cx) = open(&home, cx).await;
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let waiting = |cx: &mut VisualTestContext| {
            open.view
                .read_with(cx, |v, _| v.tick.as_ref().map(|(at, _)| *at))
        };
        let at = waiting(&mut cx).expect("a wait for the next age");
        // The newest thread is a minute old: it reads "1m" until 2 minutes.
        assert!(at <= Instant::now() + MIN, "{:?}", at - Instant::now());
        cx.deactivate_window();
        cx.run_until_parked();
        assert_eq!(waiting(&mut cx), None, "no waits in the background");
    }

    #[test]
    fn rows_group_into_headings_and_project_blocks() {
        let rows = [
            Row::Heading(Heading::Projects),
            Row::Project {
                project: 0,
                open: true,
                shown: 2,
            },
            Row::Thread {
                project: 0,
                thread: 0,
            },
            Row::Thread {
                project: 0,
                thread: 1,
            },
            Row::Older { project: 0 },
            Row::Project {
                project: 1,
                open: false,
                shown: 4,
            },
        ];
        assert_eq!(items(&rows), [0..1, 1..5, 5..6]);
    }

    #[test]
    fn scrolling_reveals_a_row_only_when_it_is_out_of_sight() {
        let h = px(31.);
        assert_eq!(scroll_for(px(100.), h, px(0.), px(300.)), None);
        assert_eq!(scroll_for(px(100.), h, px(200.), px(300.)), Some(px(100.)));
        assert_eq!(scroll_for(px(400.), h, px(0.), px(300.)), Some(px(131.)));
        assert_eq!(
            scroll_for(px(400.), h, px(0.), px(0.)),
            None,
            "before layout"
        );
    }

    #[test]
    fn nothing_is_said_of_an_empty_list_until_the_read_ends() {
        let ready = Status::Ready;
        assert_eq!(note(false, false, &ready, ""), None);
        assert_eq!(note(true, false, &Status::Reading, ""), Some(String::new()));
        assert_eq!(
            note(true, true, &Status::Reading, "axo"),
            Some(String::new())
        );
        assert_eq!(
            note(true, true, &ready, " axo "),
            Some("No threads match “axo”".to_string())
        );
        assert_eq!(
            note(true, false, &ready, ""),
            Some("No projects yet.".into())
        );
        let failed = Status::Failed("denied".into());
        assert_eq!(note(true, false, &failed, ""), Some(String::new()));
    }

    #[test]
    fn quiet_text_reads_on_the_focused_and_selected_layers() {
        // WCAG's relative luminance; text needs a 4.5:1 contrast.
        fn luminance(c: Hsla) -> f32 {
            let c = c.to_rgb();
            let lin = |v: f32| {
                if v <= 0.040_45 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
        }
        fn contrast(a: Hsla, b: Hsla) -> f32 {
            let (a, b) = (luminance(a), luminance(b));
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        }
        for mode in [Mode::Light, Mode::Dark] {
            let theme = Theme::new(mode);
            let c = theme.colors;
            // As drawn: the focused field and the selected row on `hover`,
            // the resting field and rows on the background.
            for (fg, bg, what) in [
                (
                    placeholder_color(&theme, true),
                    c.hover,
                    "focused placeholder",
                ),
                (
                    placeholder_color(&theme, false),
                    c.background,
                    "placeholder",
                ),
                (quiet_color(&theme, true), c.hover, "selected row"),
                (quiet_color(&theme, false), c.background, "row"),
                (
                    quiet_color(&theme, false),
                    c.raised,
                    "row under the pointer",
                ),
            ] {
                let ratio = contrast(fg, bg);
                assert!(ratio >= 4.5, "{mode:?} {what}: {ratio:.2}");
            }
        }
    }

    #[test]
    fn a_project_says_how_many_threads_it_holds() {
        assert_eq!(project_label("app", 1, false), "app, 1 thread");
        assert_eq!(project_label("app", 3, false), "app, 3 threads");
        assert_eq!(project_label("app", 2, true), "app, 2 matching threads");
    }
}
