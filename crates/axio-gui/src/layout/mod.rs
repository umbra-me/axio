//! Windows, tabs and splits for one desktop session.
//!
//! A window is a binary tree of panes. Each split keeps a ratio from
//! 0.15 to 0.85. Each window has its own draft, so the same thread can
//! be open in two windows without sharing what the person has not sent.
//! Nothing here opens a window or runs at startup.

use std::collections::BTreeSet;

pub mod store;

use crate::thread_id;

/// At most this many windows are restored from a file.
pub const MAX_WINDOWS: usize = 16;

/// At most this many panes are kept in one window.
pub const MAX_PANES: usize = 64;

/// At most this many tabs can occupy one pane.
pub const MAX_TABS: usize = 64;

/// 0.15, in ten-thousandths of the split.
pub const MIN_RATIO_BP: u16 = 1_500;

/// 0.85, in ten-thousandths of the split.
pub const MAX_RATIO_BP: u16 = 8_500;

pub(crate) const VERSION: u32 = 1;

macro_rules! id_ty {
    ($($name:ident),*) => {$(
        /// An identifier local to one saved layout.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(u64);

        impl $name {
            /// The number stored in the layout file.
            #[must_use]
            pub fn get(self) -> u64 {
                self.0
            }

            pub(crate) fn new(id: u64) -> Self {
                Self(id)
            }
        }
    )*};
}

id_ty!(WindowId, PaneId, TabId, DraftId);

/// Why a layout change was refused. The layout is left as it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutError {
    UnknownWindow,
    UnknownPane,
    UnknownTab,
    /// This session already has [`MAX_WINDOWS`] windows.
    WindowLimit,
    /// That window already has [`MAX_PANES`] panes.
    PaneLimit,
    TabLimit,
    InvalidThread,
    IdLimit,
}

impl std::fmt::Display for LayoutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            LayoutError::UnknownWindow => "That window is not open.",
            LayoutError::UnknownPane => "That pane is not in the window.",
            LayoutError::UnknownTab => "That tab is not in the window.",
            LayoutError::WindowLimit => "This session already has 16 windows.",
            LayoutError::PaneLimit => "This window already has 64 panes.",
            LayoutError::TabLimit => "This pane already has 64 tabs.",
            LayoutError::InvalidThread => "The thread id is invalid.",
            LayoutError::IdLimit => "This layout has exhausted its identifiers.",
        })
    }
}

impl std::error::Error for LayoutError {}

/// Left-to-right, or top-to-bottom. The first child is the earlier side
/// in reading order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Horizontal,
    Vertical,
}

/// One tab in a pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tab {
    pub id: TabId,
    pub body: TabBody,
}

/// What a tab shows. An empty tab is a pane with nothing open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TabBody {
    Empty,
    Thread(String),
}

/// A split as the layout reports it. `ratio_bp` is ten-thousandths:
/// 1500 is 0.15 and 8500 is 0.85.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SplitInfo {
    pub axis: Axis,
    pub ratio_bp: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Pane(Pane),
    Split {
        axis: Axis,
        ratio_bp: u16,
        first: Box<Node>,
        second: Box<Node>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pane {
    id: PaneId,
    tabs: Vec<Tab>,
    active: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Window {
    id: WindowId,
    root: Node,
    focused_pane: PaneId,
    draft_id: DraftId,
}

/// Every open window of one session. Draft IDs are stored with the windows
/// and scoped to this layout file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    windows: Vec<Window>,
    focused: WindowId,
    next_id: u64,
}

impl Layout {
    /// One window, one empty pane, and a draft that belongs to that window.
    #[must_use]
    pub fn fresh() -> Layout {
        Layout {
            windows: vec![Window {
                id: WindowId(1),
                root: Node::Pane(Pane {
                    id: PaneId(2),
                    tabs: vec![Tab {
                        id: TabId(3),
                        body: TabBody::Empty,
                    }],
                    active: 0,
                }),
                focused_pane: PaneId(2),
                draft_id: DraftId(4),
            }],
            focused: WindowId(1),
            next_id: 5,
        }
    }

    #[must_use]
    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    #[must_use]
    pub fn focused_window(&self) -> WindowId {
        self.focused
    }

    /// Windows in the order they were opened.
    #[must_use]
    pub fn windows(&self) -> Vec<WindowId> {
        self.windows.iter().map(|window| window.id).collect()
    }

    pub fn focus_window(&mut self, window: WindowId) -> Result<(), LayoutError> {
        self.window_index(window)?;
        self.focused = window;
        Ok(())
    }

    pub fn draft_id(&self, window: WindowId) -> Result<DraftId, LayoutError> {
        Ok(self.window(window)?.draft_id)
    }

    /// Replace this window's draft and return the retired ID.
    pub fn new_draft(&mut self, window: WindowId) -> Result<DraftId, LayoutError> {
        let index = self.window_index(window)?;
        let [id] = self.allocate()?;
        let id = DraftId(id);
        Ok(std::mem::replace(&mut self.windows[index].draft_id, id))
    }

    pub fn focused_pane(&self, window: WindowId) -> Result<PaneId, LayoutError> {
        Ok(self.window(window)?.focused_pane)
    }

    pub fn pane_count(&self, window: WindowId) -> Result<usize, LayoutError> {
        Ok(count_panes(&self.window(window)?.root))
    }

    /// Panes in reading order: a split's first child, then its second.
    pub fn pane_order(&self, window: WindowId) -> Result<Vec<PaneId>, LayoutError> {
        let mut order = Vec::new();
        collect_panes(&self.window(window)?.root, &mut order);
        Ok(order)
    }

    /// Splits in preorder: the split, then splits in its first child,
    /// then splits in its second.
    pub fn splits(&self, window: WindowId) -> Result<Vec<SplitInfo>, LayoutError> {
        let mut splits = Vec::new();
        collect_splits(&self.window(window)?.root, &mut splits);
        Ok(splits)
    }

    /// The split tree is exposed read-only for rendering.
    pub fn root(&self, window: WindowId) -> Result<&Node, LayoutError> {
        Ok(&self.window(window)?.root)
    }

    pub fn tabs(&self, window: WindowId, pane: PaneId) -> Result<&[Tab], LayoutError> {
        self.root(window)?
            .find_pane(&|candidate| candidate.id == pane)
            .map(Pane::tabs)
            .ok_or(LayoutError::UnknownPane)
    }

    /// Thread ids in window order, then reading order.
    #[must_use]
    pub fn thread_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        for window in &self.windows {
            collect_threads(&window.root, &mut ids);
        }
        ids
    }

    pub fn split(
        &mut self,
        window: WindowId,
        pane: PaneId,
        axis: Axis,
        ratio: f64,
    ) -> Result<PaneId, LayoutError> {
        let index = self.window_index(window)?;
        if count_panes(&self.windows[index].root) >= MAX_PANES {
            return Err(LayoutError::PaneLimit);
        }
        if !contains_pane(&self.windows[index].root, pane) {
            return Err(LayoutError::UnknownPane);
        }
        let [id, tab] = self.allocate()?;
        let target = self.windows[index].root.leaf_mut(pane);
        let old = std::mem::replace(target, placeholder());
        *target = Node::Split {
            axis,
            ratio_bp: ratio_bp(ratio),
            first: Box::new(old),
            second: Box::new(Node::Pane(Pane::empty(PaneId(id), TabId(tab)))),
        };
        Ok(PaneId(id))
    }

    /// Remove a pane. The parent split collapses to the sibling that
    /// remains. The last pane of the last window becomes a new empty pane
    /// and keeps the window's draft. The last pane of any other window
    /// closes that window and returns its retired draft ID.
    pub fn close_pane(
        &mut self,
        window: WindowId,
        pane: PaneId,
    ) -> Result<Option<DraftId>, LayoutError> {
        let index = self.window_index(window)?;
        if !contains_pane(&self.windows[index].root, pane) {
            return Err(LayoutError::UnknownPane);
        }
        if count_panes(&self.windows[index].root) == 1 {
            if self.windows.len() == 1 {
                let [pane, tab] = self.allocate()?;
                let replacement = Pane::empty(PaneId(pane), TabId(tab));
                let focused = replacement.id;
                self.windows[0].root = Node::Pane(replacement);
                self.windows[0].focused_pane = focused;
            } else {
                let dropped = self.windows.remove(index).draft_id;
                if self.focused == window {
                    self.focused = self.windows[0].id;
                }
                return Ok(Some(dropped));
            }
            return Ok(None);
        }
        let removed_root = cut(&mut self.windows[index].root, pane);
        debug_assert!(!removed_root, "a split root cannot be a single pane");
        if !contains_pane(&self.windows[index].root, self.windows[index].focused_pane) {
            self.windows[index].focused_pane = self.windows[index].root.first_pane().id;
        }
        Ok(None)
    }

    /// Move a tab into a pane. The source pane stays, with an empty tab
    /// if it had no other tab. Drafts are not moved.
    pub fn move_tab(
        &mut self,
        from: WindowId,
        tab: TabId,
        to: WindowId,
        to_pane: PaneId,
    ) -> Result<(), LayoutError> {
        let from_index = self.window_index(from)?;
        let to_index = self.window_index(to)?;
        let dest = self.windows[to_index]
            .root
            .find_pane(&|candidate| candidate.id == to_pane)
            .ok_or(LayoutError::UnknownPane)?;
        let source = self.windows[from_index]
            .root
            .find_pane(&|pane| pane.tabs.iter().any(|candidate| candidate.id == tab))
            .ok_or(LayoutError::UnknownTab)?;
        let source_id = source.id;
        if from == to && source_id == to_pane {
            return Ok(());
        }
        if dest.tabs.len() >= MAX_TABS {
            return Err(LayoutError::TabLimit);
        }
        let empty = if source.tabs.len() == 1 {
            let [id] = self.allocate()?;
            Some(Tab {
                id: TabId(id),
                body: TabBody::Empty,
            })
        } else {
            None
        };
        let source = self.windows[from_index].root.pane_mut(source_id);
        let pos = source
            .tabs
            .iter()
            .position(|candidate| candidate.id == tab)
            .expect("tab was found in this pane");
        let taken = source.tabs.remove(pos);
        source.tabs.extend(empty);
        if pos < source.active || source.active == source.tabs.len() {
            source.active -= 1;
        }
        self.windows[to_index].root.pane_mut(to_pane).push(taken);
        Ok(())
    }

    /// Open a thread in a pane. The same thread may already be open in
    /// another window; this does not copy that window's draft.
    pub fn open_thread(
        &mut self,
        window: WindowId,
        pane: PaneId,
        thread: &str,
    ) -> Result<TabId, LayoutError> {
        if !thread_id::is_valid(thread) {
            return Err(LayoutError::InvalidThread);
        }
        let index = self.window_index(window)?;
        let found = self.windows[index]
            .root
            .find_pane(&|candidate| candidate.id == pane)
            .ok_or(LayoutError::UnknownPane)?;
        let body = TabBody::Thread(thread.to_owned());
        if let [tab] = found.tabs.as_slice()
            && tab.body == TabBody::Empty
        {
            let id = tab.id;
            self.windows[index].root.pane_mut(pane).tabs[0].body = body;
            return Ok(id);
        }
        if found.tabs.len() >= MAX_TABS {
            return Err(LayoutError::TabLimit);
        }
        let [id] = self.allocate()?;
        let id = TabId(id);
        self.windows[index]
            .root
            .pane_mut(pane)
            .push(Tab { id, body });
        Ok(id)
    }

    /// A new window with its own empty pane and its own draft.
    pub fn new_window(&mut self) -> Result<WindowId, LayoutError> {
        if self.windows.len() >= MAX_WINDOWS {
            return Err(LayoutError::WindowLimit);
        }
        let [window, draft, pane, tab] = self.allocate()?;
        let id = WindowId(window);
        let draft_id = DraftId(draft);
        let pane = Pane::empty(PaneId(pane), TabId(tab));
        let focused_pane = pane.id;
        self.windows.push(Window {
            id,
            root: Node::Pane(pane),
            focused_pane,
            draft_id,
        });
        self.focused = id;
        Ok(id)
    }

    /// Focus the next pane in reading order in the focused window.
    pub fn focus_next(&mut self) {
        self.focus_step(1);
    }

    /// Focus the previous pane in reading order in the focused window.
    pub fn focus_prev(&mut self) {
        self.focus_step(-1);
    }

    pub fn to_json(&self) -> String {
        store::to_json(self)
    }

    pub fn from_json(text: &str) -> Result<Layout, &'static str> {
        store::from_json(text)
    }

    fn focus_step(&mut self, step: isize) {
        let Some(index) = self
            .windows
            .iter()
            .position(|window| window.id == self.focused)
        else {
            return;
        };
        let order = {
            let mut order = Vec::new();
            collect_panes(&self.windows[index].root, &mut order);
            order
        };
        if order.is_empty() {
            return;
        }
        let pos = order
            .iter()
            .position(|id| *id == self.windows[index].focused_pane)
            .unwrap_or(0);
        let len = order.len() as isize;
        let next = (pos as isize + step).rem_euclid(len) as usize;
        self.windows[index].focused_pane = order[next];
    }

    fn window(&self, id: WindowId) -> Result<&Window, LayoutError> {
        self.windows
            .iter()
            .find(|window| window.id == id)
            .ok_or(LayoutError::UnknownWindow)
    }

    fn window_index(&self, id: WindowId) -> Result<usize, LayoutError> {
        self.windows
            .iter()
            .position(|window| window.id == id)
            .ok_or(LayoutError::UnknownWindow)
    }

    fn allocate<const N: usize>(&mut self) -> Result<[u64; N], LayoutError> {
        let start = self.next_id;
        self.next_id = start.checked_add(N as u64).ok_or(LayoutError::IdLimit)?;
        Ok(std::array::from_fn(|offset| start + offset as u64))
    }

    pub(crate) fn blank_missing(&mut self, exists: impl Fn(&str) -> bool) -> Vec<String> {
        let mut gone = Vec::new();
        for window in &mut self.windows {
            blank_node(&mut window.root, &exists, &mut gone);
        }
        gone
    }

    pub(crate) fn enforce_bounds(&mut self, emptied: &mut Vec<String>) -> Vec<DraftId> {
        let mut dropped_drafts = Vec::new();
        if self.windows.len() > MAX_WINDOWS {
            for window in self.windows.drain(MAX_WINDOWS..) {
                collect_threads(&window.root, emptied);
                dropped_drafts.push(window.draft_id);
            }
        }
        if !self.windows.iter().any(|window| window.id == self.focused) {
            self.focused = self.windows[0].id;
        }
        for window in &mut self.windows {
            if count_panes(&window.root) > MAX_PANES {
                collect_threads(&window.root, emptied);
                let pane = window.root.first_pane();
                window.focused_pane = pane.id;
                window.root = Node::Pane(Pane::empty(pane.id, pane.tabs[0].id));
            }
        }
        dropped_drafts
    }

    /// Leave ordinary saved IDs intact. Recover a counter that has almost
    /// exhausted the ID space by remapping the retained layout and its focus.
    fn repair_next_id(&mut self, saved_ids: &BTreeSet<u64>) {
        let max_id = saved_ids.last().copied().unwrap_or_default();
        const HEADROOM: u64 = 1 << 32;
        self.next_id = self.next_id.max(max_id.saturating_add(1));
        if self.next_id <= u64::MAX - HEADROOM {
            return;
        }

        // The restore report still refers to retired IDs in the saved file.
        let mut ids = (1..).filter(|id| !saved_ids.contains(id));
        let mut next = || ids.next().expect("bounded layout fits in u64");
        let old_focus = self.focused;
        for window in &mut self.windows {
            let id = WindowId(next());
            if window.id == old_focus {
                self.focused = id;
            }
            window.id = id;
            window.draft_id = DraftId(next());
            let old_pane = window.focused_pane;
            renumber_node(
                &mut window.root,
                old_pane,
                &mut window.focused_pane,
                &mut next,
            );
        }
        self.next_id = next();
    }

    #[cfg(test)]
    fn check(&self) -> Result<(), String> {
        if self.windows.is_empty() || self.windows.len() > MAX_WINDOWS {
            return Err(format!("window count {}", self.windows.len()));
        }
        if !self.windows.iter().any(|window| window.id == self.focused) {
            return Err("focused window is missing".into());
        }
        let mut ids = BTreeSet::new();
        for window in &self.windows {
            if window.id.get() == 0 || !ids.insert(window.id.get()) {
                return Err("window id".into());
            }
            if window.draft_id.get() == 0 || !ids.insert(window.draft_id.get()) {
                return Err("draft id".into());
            }
            if count_panes(&window.root) == 0 || count_panes(&window.root) > MAX_PANES {
                return Err("pane count".into());
            }
            if !contains_pane(&window.root, window.focused_pane) {
                return Err("focused pane is missing".into());
            }
            check_node(&window.root, &mut ids)?;
        }
        if ids.last().is_some_and(|max| self.next_id <= *max) {
            return Err("next id overlaps".into());
        }
        Ok(())
    }
}

#[cfg(test)]
fn check_node(node: &Node, ids: &mut BTreeSet<u64>) -> Result<(), String> {
    match node {
        Node::Pane(pane) => {
            if pane.id.get() == 0 || !ids.insert(pane.id.get()) {
                return Err("pane id".into());
            }
            if pane.tabs.is_empty() || pane.tabs.len() > MAX_TABS || pane.active >= pane.tabs.len()
            {
                return Err("active tab".into());
            }
            for tab in &pane.tabs {
                if tab.id.get() == 0 || !ids.insert(tab.id.get()) {
                    return Err("tab id".into());
                }
                if matches!(&tab.body, TabBody::Thread(id) if !thread_id::is_valid(id)) {
                    return Err("invalid thread".into());
                }
            }
            Ok(())
        }
        Node::Split {
            ratio_bp: ratio,
            first,
            second,
            ..
        } => {
            if !(MIN_RATIO_BP..=MAX_RATIO_BP).contains(ratio) {
                return Err(format!("ratio {ratio}"));
            }
            check_node(first, ids)?;
            check_node(second, ids)
        }
    }
}

fn renumber_node(
    node: &mut Node,
    old_focus: PaneId,
    new_focus: &mut PaneId,
    next: &mut impl FnMut() -> u64,
) {
    match node {
        Node::Pane(pane) => {
            let id = PaneId(next());
            if pane.id == old_focus {
                *new_focus = id;
            }
            pane.id = id;
            for tab in &mut pane.tabs {
                tab.id = TabId(next());
            }
        }
        Node::Split { first, second, .. } => {
            renumber_node(first, old_focus, new_focus, next);
            renumber_node(second, old_focus, new_focus, next);
        }
    }
}

fn blank_node(node: &mut Node, exists: &impl Fn(&str) -> bool, gone: &mut Vec<String>) {
    match node {
        Node::Pane(pane) => {
            let old_active = pane.active_tab().id;
            let mut before_active = 0;
            let mut index = 0;
            let active = pane.active;
            pane.tabs.retain(|tab| {
                let missing = matches!(&tab.body, TabBody::Thread(id) if !exists(id));
                if let TabBody::Thread(id) = &tab.body
                    && missing
                {
                    gone.push(id.clone());
                }
                if index < active && !missing {
                    before_active += 1;
                }
                index += 1;
                !missing
            });
            if pane.tabs.is_empty() {
                *pane = Pane::empty(pane.id, old_active);
            } else {
                pane.active = before_active.min(pane.tabs.len() - 1);
            }
        }
        Node::Split { first, second, .. } => {
            blank_node(first, exists, gone);
            blank_node(second, exists, gone);
        }
    }
}

impl Pane {
    fn empty(id: PaneId, tab: TabId) -> Self {
        Self {
            id,
            tabs: vec![Tab {
                id: tab,
                body: TabBody::Empty,
            }],
            active: 0,
        }
    }

    pub fn id(&self) -> PaneId {
        self.id
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    pub fn active_tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn push(&mut self, tab: Tab) {
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
    }
}

impl Node {
    fn find_pane(&self, matches: &impl Fn(&Pane) -> bool) -> Option<&Pane> {
        match self {
            Node::Pane(pane) => matches(pane).then_some(pane),
            Node::Split { first, second, .. } => first
                .find_pane(matches)
                .or_else(|| second.find_pane(matches)),
        }
    }

    fn first_pane(&self) -> &Pane {
        match self {
            Node::Pane(pane) => pane,
            Node::Split { first, .. } => first.first_pane(),
        }
    }

    fn leaf_mut(&mut self, id: PaneId) -> &mut Node {
        match self {
            Node::Pane(pane) => {
                debug_assert_eq!(id, pane.id);
                self
            }
            Node::Split { first, second, .. } => {
                if contains_pane(first, id) {
                    first.leaf_mut(id)
                } else {
                    second.leaf_mut(id)
                }
            }
        }
    }

    fn pane_mut(&mut self, id: PaneId) -> &mut Pane {
        let Node::Pane(pane) = self.leaf_mut(id) else {
            unreachable!()
        };
        pane
    }
}

fn count_panes(node: &Node) -> usize {
    match node {
        Node::Pane(_) => 1,
        Node::Split { first, second, .. } => count_panes(first) + count_panes(second),
    }
}

fn contains_pane(node: &Node, pane: PaneId) -> bool {
    match node {
        Node::Pane(found) => found.id == pane,
        Node::Split { first, second, .. } => {
            contains_pane(first, pane) || contains_pane(second, pane)
        }
    }
}

fn collect_panes(node: &Node, out: &mut Vec<PaneId>) {
    match node {
        Node::Pane(pane) => out.push(pane.id),
        Node::Split { first, second, .. } => {
            collect_panes(first, out);
            collect_panes(second, out);
        }
    }
}

fn collect_splits(node: &Node, out: &mut Vec<SplitInfo>) {
    if let Node::Split {
        axis,
        ratio_bp,
        first,
        second,
    } = node
    {
        out.push(SplitInfo {
            axis: *axis,
            ratio_bp: *ratio_bp,
        });
        collect_splits(first, out);
        collect_splits(second, out);
    }
}

fn collect_threads(node: &Node, out: &mut Vec<String>) {
    match node {
        Node::Pane(pane) => {
            for tab in &pane.tabs {
                if let TabBody::Thread(id) = &tab.body {
                    out.push(id.clone());
                }
            }
        }
        Node::Split { first, second, .. } => {
            collect_threads(first, out);
            collect_threads(second, out);
        }
    }
}

/// An empty temporary node used only while moving a subtree.
fn placeholder() -> Node {
    Node::Pane(Pane {
        id: PaneId(0),
        tabs: Vec::new(),
        active: 0,
    })
}

/// Collapse the immediate parent of the removed pane into its other child.
fn cut(node: &mut Node, target: PaneId) -> bool {
    let Node::Split { first, second, .. } = node else {
        return matches!(node, Node::Pane(pane) if pane.id == target);
    };
    if cut(first, target) {
        *node = std::mem::replace(second, placeholder());
    } else if cut(second, target) {
        *node = std::mem::replace(first, placeholder());
    }
    false
}

fn ratio_bp(ratio: f64) -> u16 {
    if ratio.is_nan() {
        return 5_000;
    }
    (ratio * 10_000.0)
        .round()
        .clamp(f64::from(MIN_RATIO_BP), f64::from(MAX_RATIO_BP)) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ratios_clamp_and_round_trip_as_decimals() {
        assert_eq!(ratio_bp(0.0), 1_500);
        assert_eq!(ratio_bp(0.15), 1_500);
        assert_eq!(ratio_bp(0.5), 5_000);
        assert_eq!(ratio_bp(0.85), 8_500);
        assert_eq!(ratio_bp(1.0), 8_500);
        assert_eq!(ratio_bp(f64::NAN), 5_000);
        assert_eq!(ratio_bp(f64::INFINITY), 8_500);
        assert_eq!(ratio_bp(f64::NEG_INFINITY), 1_500);
        for bp in [1_500_u16, 5_000, 8_500, 3_333, 1_501] {
            assert_eq!(ratio_bp(f64::from(bp) / 10_000.0), bp);
        }
    }

    #[test]
    fn split_clamps_and_close_collapses_to_the_sibling() {
        let mut layout = Layout::fresh();
        let window = layout.focused_window();
        let first = layout.focused_pane(window).unwrap();
        let draft = layout.draft_id(window).unwrap();
        layout.open_thread(window, first, "alpha").unwrap();

        let second = layout.split(window, first, Axis::Horizontal, 0.5).unwrap();
        assert_eq!(layout.pane_order(window).unwrap(), vec![first, second]);
        assert_eq!(
            layout.splits(window).unwrap(),
            vec![SplitInfo {
                axis: Axis::Horizontal,
                ratio_bp: 5_000,
            }]
        );

        let third = layout.split(window, second, Axis::Vertical, 0.01).unwrap();
        assert_eq!(
            layout.pane_order(window).unwrap(),
            vec![first, second, third]
        );
        let splits = layout.splits(window).unwrap();
        assert_eq!(splits[0].ratio_bp, 5_000);
        assert_eq!(splits[1].axis, Axis::Vertical);
        assert_eq!(splits[1].ratio_bp, MIN_RATIO_BP);

        let wide = layout.split(window, third, Axis::Horizontal, 2.0).unwrap();
        assert_eq!(
            layout.splits(window).unwrap().last().unwrap().ratio_bp,
            MAX_RATIO_BP
        );
        layout.close_pane(window, wide).unwrap();
        assert_eq!(
            layout.pane_order(window).unwrap(),
            vec![first, second, third]
        );

        layout.close_pane(window, second).unwrap();
        assert_eq!(layout.pane_order(window).unwrap(), vec![first, third]);
        assert_eq!(layout.splits(window).unwrap()[0].ratio_bp, 5_000);
        assert!(layout.thread_ids().contains(&"alpha".into()));
        assert_eq!(layout.draft_id(window).unwrap(), draft);

        layout.close_pane(window, first).unwrap();
        assert_eq!(layout.pane_order(window).unwrap(), vec![third]);
        layout.close_pane(window, third).unwrap();
        assert_eq!(layout.window_count(), 1);
        assert_eq!(layout.pane_count(window).unwrap(), 1);
        assert_ne!(layout.focused_pane(window).unwrap(), third);
        assert_eq!(layout.draft_id(window).unwrap(), draft);
        assert!(layout.thread_ids().is_empty());
        layout.check().unwrap();
    }

    #[test]
    fn focus_walks_reading_order_and_wraps() {
        let mut layout = Layout::fresh();
        let window = layout.focused_window();
        let first = layout.focused_pane(window).unwrap();
        let second = layout.split(window, first, Axis::Horizontal, 0.5).unwrap();
        let third = layout.split(window, second, Axis::Vertical, 0.4).unwrap();
        assert_eq!(layout.focused_pane(window).unwrap(), first);
        layout.focus_next();
        assert_eq!(layout.focused_pane(window).unwrap(), second);
        layout.focus_next();
        assert_eq!(layout.focused_pane(window).unwrap(), third);
        layout.focus_next();
        assert_eq!(layout.focused_pane(window).unwrap(), first);
        layout.focus_prev();
        assert_eq!(layout.focused_pane(window).unwrap(), third);
    }

    #[test]
    fn the_same_thread_keeps_an_independent_draft_in_each_window() {
        let mut layout = Layout::fresh();
        let first = layout.focused_window();
        let pane = layout.focused_pane(first).unwrap();
        layout.open_thread(first, pane, "session-a").unwrap();
        let draft = layout.draft_id(first).unwrap();

        let second = layout.new_window().unwrap();
        let other = layout.focused_pane(second).unwrap();
        layout.open_thread(second, other, "session-a").unwrap();
        let other_draft = layout.draft_id(second).unwrap();
        assert_ne!(draft, other_draft);
        assert_eq!(
            layout.thread_ids(),
            vec!["session-a".to_string(), "session-a".to_string()]
        );

        assert_eq!(layout.new_draft(second).unwrap(), other_draft);
        assert_eq!(layout.draft_id(first).unwrap(), draft);
        assert_ne!(layout.draft_id(second).unwrap(), other_draft);
        layout.check().unwrap();
    }

    #[test]
    fn replacing_or_closing_drafts_reports_the_retired_ids() {
        let mut layout = Layout::fresh();
        let first = layout.focused_window();
        let pane = layout.focused_pane(first).unwrap();
        let initial = layout.draft_id(first).unwrap();
        assert_eq!(layout.new_draft(first).unwrap(), initial);
        assert_ne!(layout.draft_id(first).unwrap(), initial);
        let second = layout.new_window().unwrap();
        let other = layout.focused_pane(second).unwrap();
        let removed = layout.draft_id(second).unwrap();
        assert_eq!(layout.close_pane(second, other).unwrap(), Some(removed));
        assert_eq!(layout.close_pane(first, pane).unwrap(), None);
        layout.check().unwrap();
    }

    #[test]
    fn moving_a_tab_leaves_the_source_pane_and_both_drafts() {
        let mut layout = Layout::fresh();
        let first = layout.focused_window();
        let source = layout.focused_pane(first).unwrap();
        let tab = layout.open_thread(first, source, "session-a").unwrap();
        let draft = layout.draft_id(first).unwrap();
        let second = layout.new_window().unwrap();
        let dest = layout.focused_pane(second).unwrap();
        let other_draft = layout.draft_id(second).unwrap();

        layout.move_tab(first, tab, second, dest).unwrap();
        assert_eq!(layout.pane_count(first).unwrap(), 1);
        assert_eq!(
            layout.tabs(first, source).unwrap(),
            vec![Tab {
                id: layout.tabs(first, source).unwrap()[0].id,
                body: TabBody::Empty,
            }]
        );
        assert_eq!(layout.tabs(second, dest).unwrap().len(), 2);
        assert!(layout.thread_ids().iter().any(|id| id == "session-a"));
        assert_eq!(layout.draft_id(first).unwrap(), draft);
        assert_eq!(layout.draft_id(second).unwrap(), other_draft);

        layout.close_pane(second, dest).unwrap();
        assert_eq!(layout.window_count(), 1);
        assert_eq!(layout.focused_window(), first);
        layout.check().unwrap();
    }

    #[test]
    fn caps_refuse_another_window_or_pane_without_changing_the_layout() {
        let mut layout = Layout::fresh();
        for _ in 0..MAX_WINDOWS - 1 {
            layout.new_window().unwrap();
        }
        let full = layout.clone();
        assert_eq!(layout.new_window().unwrap_err(), LayoutError::WindowLimit);
        assert_eq!(layout, full);

        let mut layout = Layout::fresh();
        let window = layout.focused_window();
        let mut pane = layout.focused_pane(window).unwrap();
        for _ in 0..MAX_PANES - 1 {
            pane = layout.split(window, pane, Axis::Horizontal, 0.5).unwrap();
        }
        assert_eq!(layout.pane_count(window).unwrap(), MAX_PANES);
        let full = layout.clone();
        assert_eq!(
            layout.split(window, pane, Axis::Vertical, 0.5).unwrap_err(),
            LayoutError::PaneLimit
        );
        assert_eq!(layout, full);
    }

    #[test]
    fn deepest_supported_tree_round_trips() {
        let mut layout = Layout::fresh();
        let window = layout.focused_window();
        let mut pane = layout.focused_pane(window).unwrap();
        for _ in 1..MAX_PANES {
            pane = layout.split(window, pane, Axis::Horizontal, 0.5).unwrap();
        }
        assert_eq!(Layout::from_json(&layout.to_json()).unwrap(), layout);
    }

    #[test]
    fn restored_layout_renumbers_exhausted_ids() {
        let mut value: serde_json::Value =
            serde_json::from_str(&Layout::fresh().to_json()).unwrap();
        value["next_id"] = u64::MAX.into();
        value["windows"][0]["id"] = (u64::MAX - 1).into();
        value["focused_window"] = (u64::MAX - 1).into();
        value["windows"][0]["root"]["id"] = u64::MAX.into();
        value["windows"][0]["focused_pane"] = u64::MAX.into();
        let mut restored = Layout::from_json(&value.to_string()).unwrap();
        restored.check().unwrap();
        assert!(restored.new_window().is_ok());
        restored.check().unwrap();
    }

    #[test]
    fn tab_limits_apply_to_open_move_and_restore() {
        let mut layout = Layout::fresh();
        let window = layout.focused_window();
        let pane = layout.focused_pane(window).unwrap();
        for i in 0..64 {
            layout
                .open_thread(window, pane, &format!("thread-{i}"))
                .unwrap();
        }
        assert!(layout.open_thread(window, pane, "extra").is_err());
        let other = layout.new_window().unwrap();
        let source = layout.focused_pane(other).unwrap();
        let tab = layout.open_thread(other, source, "kept").unwrap();
        let before = layout.clone();
        assert!(layout.move_tab(other, tab, window, pane).is_err());
        assert_eq!(layout, before);

        let mut value: serde_json::Value = serde_json::from_str(&layout.to_json()).unwrap();
        value["windows"][0]["root"]["tabs"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"id":9000,"thread":"too-many"}));
        assert!(Layout::from_json(&value.to_string()).is_err());
    }

    #[test]
    fn a_tab_moved_to_its_own_pane_stays_in_place() {
        let mut layout = Layout::fresh();
        let window = layout.focused_window();
        let pane = layout.focused_pane(window).unwrap();
        let first = layout.open_thread(window, pane, "first").unwrap();
        layout.open_thread(window, pane, "second").unwrap();
        let before = layout.clone();
        layout.move_tab(window, first, window, pane).unwrap();
        assert_eq!(layout, before);
    }

    #[test]
    fn restoring_tabs_keeps_the_active_thread_when_a_tab_before_it_disappears() {
        let mut layout = Layout::fresh();
        let window = layout.focused_window();
        let pane = layout.focused_pane(window).unwrap();
        for thread in ["gone", "active", "other"] {
            layout.open_thread(window, pane, thread).unwrap();
        }
        let mut json: serde_json::Value = serde_json::from_str(&layout.to_json()).unwrap();
        json["windows"][0]["root"]["active"] = 1.into();
        let mut layout = Layout::from_json(&json.to_string()).unwrap();
        assert_eq!(layout.blank_missing(|id| id != "gone"), ["gone"]);
        let Node::Pane(pane) = &layout.windows[0].root else {
            panic!("expected a pane")
        };
        assert_eq!(
            pane.tabs[pane.active].body,
            TabBody::Thread("active".into())
        );
    }

    #[test]
    fn json_round_trip_keeps_two_windows_and_their_drafts() {
        let mut layout = Layout::fresh();
        let first = layout.focused_window();
        layout
            .open_thread(first, layout.focused_pane(first).unwrap(), "session-a")
            .unwrap();
        let second = layout.new_window().unwrap();
        layout
            .open_thread(second, layout.focused_pane(second).unwrap(), "session-a")
            .unwrap();
        layout
            .split(
                second,
                layout.focused_pane(second).unwrap(),
                Axis::Vertical,
                0.33,
            )
            .unwrap();
        let restored = Layout::from_json(&layout.to_json()).unwrap();
        assert_eq!(restored, layout);
    }

    struct Rng(u64);

    impl Rng {
        fn new(seed: u64) -> Rng {
            Rng(seed)
        }

        fn next_u64(&mut self) -> u64 {
            // SplitMix64. The sequence depends only on the seed.
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn below(&mut self, n: usize) -> usize {
            let n = u64::try_from(n).unwrap_or(1).max(1);
            usize::try_from(self.next_u64() % n).unwrap_or(0)
        }
    }

    #[test]
    fn random_splits_and_closes_hold_the_tree_invariants() {
        let tmp = store::tests::Tmp::new();
        let path = tmp.file("seeded-layout.json");
        for seed in [1_u64, 0xA710_1A70, 0xDEAD_BEEF] {
            let mut rng = Rng::new(seed);
            let mut layout = Layout::fresh();
            let first = layout.focused_window();
            for _ in 1..MAX_WINDOWS {
                layout.new_window().unwrap();
            }
            assert_eq!(layout.new_window(), Err(LayoutError::WindowLimit));
            let root = layout.focused_pane(first).unwrap();
            for _ in 1..MAX_PANES {
                let panes = layout.pane_order(first).unwrap();
                let pane = panes[rng.below(panes.len())];
                layout.split(first, pane, Axis::Horizontal, 0.5).unwrap();
            }
            assert_eq!(
                layout.split(first, root, Axis::Vertical, 0.5),
                Err(LayoutError::PaneLimit)
            );
            store::save(&path, &layout).unwrap();
            assert_eq!(store::load(&path, |_| true).unwrap().layout, layout);
            for step in 0..400 {
                let before = layout.clone();
                let op = rng.below(9);
                let changed = match op {
                    0 => split_random(&mut layout, &mut rng),
                    1 => close_random(&mut layout, &mut rng, &before),
                    2 => move_random(&mut layout, &mut rng),
                    3 => {
                        layout.focus_next();
                        true
                    }
                    4 => {
                        layout.focus_prev();
                        true
                    }
                    5 => open_or_window(&mut layout, &mut rng),
                    6 => {
                        let window = pick_window(&layout, &mut rng);
                        let previous = layout.draft_id(window).unwrap();
                        assert_eq!(layout.new_draft(window).unwrap(), previous);
                        assert_ne!(layout.draft_id(window).unwrap(), previous);
                        true
                    }
                    7 => {
                        let gone = layout.blank_missing(|id| id != "beta");
                        assert!(gone.iter().all(|id| id == "beta"));
                        assert!(!layout.thread_ids().iter().any(|id| id == "beta"));
                        !gone.is_empty()
                    }
                    _ => {
                        store::save(&path, &layout).unwrap();
                        layout = store::load(&path, |_| true).unwrap().layout;
                        false
                    }
                };
                if !changed {
                    assert_eq!(layout, before, "seed {seed:#x} step {step} op {op}");
                }
                layout
                    .check()
                    .unwrap_or_else(|err| panic!("seed {seed:#x} step {step} op {op}: {err}"));
                if step % 20 == 0 {
                    let order = layout.pane_order(layout.focused_window()).unwrap();
                    let start = layout.focused_pane(layout.focused_window()).unwrap();
                    for _ in 0..order.len() {
                        layout.focus_next();
                    }
                    assert_eq!(layout.focused_pane(layout.focused_window()).unwrap(), start);
                    let again = Layout::from_json(&layout.to_json()).unwrap();
                    assert_eq!(again, layout, "seed {seed:#x} step {step}");
                }
            }
        }
    }

    fn split_random(layout: &mut Layout, rng: &mut Rng) -> bool {
        let window = pick_window(layout, rng);
        let order = layout.pane_order(window).unwrap();
        let pane = order[rng.below(order.len())];
        let axis = if rng.below(2) == 0 {
            Axis::Horizontal
        } else {
            Axis::Vertical
        };
        let ratio = [0.0, 0.1, 0.15, 0.5, 0.85, 0.9, 1.0, f64::NAN][rng.below(8)];
        layout.split(window, pane, axis, ratio).is_ok()
    }

    fn close_random(layout: &mut Layout, rng: &mut Rng, before: &Layout) -> bool {
        let window = pick_window(layout, rng);
        let order = layout.pane_order(window).unwrap();
        let pane = order[rng.below(order.len())];
        let count = order.len();
        let windows = layout.window_count();
        let draft = layout.draft_id(window).unwrap();
        let dropped = layout.close_pane(window, pane).unwrap();
        assert_eq!(dropped, (count == 1 && windows > 1).then_some(draft));
        if count > 1 {
            let after = layout.pane_order(window).unwrap();
            assert_eq!(after.len(), count - 1);
            assert!(!after.contains(&pane));
            for id in &order {
                if *id != pane {
                    assert!(after.contains(id));
                }
            }
            assert_eq!(layout.draft_id(window).unwrap(), draft);
            assert_eq!(layout.window_count(), windows);
        } else if windows == 1 {
            assert_eq!(layout.window_count(), 1);
            assert_eq!(layout.pane_count(window).unwrap(), 1);
            assert_ne!(layout.focused_pane(window).unwrap(), pane);
            assert_eq!(layout.draft_id(window).unwrap(), draft);
        } else {
            assert_eq!(layout.window_count(), windows - 1);
            assert!(!layout.windows().contains(&window));
            let kept: Vec<_> = before
                .windows()
                .into_iter()
                .filter(|id| *id != window)
                .collect();
            assert_eq!(layout.windows(), kept);
        }
        true
    }

    fn move_random(layout: &mut Layout, rng: &mut Rng) -> bool {
        let from = pick_window(layout, rng);
        let panes = layout.pane_order(from).unwrap();
        let source = panes[rng.below(panes.len())];
        let tabs = layout.tabs(from, source).unwrap();
        let tab = tabs[rng.below(tabs.len())].id;
        let to = pick_window(layout, rng);
        let dest_panes = layout.pane_order(to).unwrap();
        let dest = dest_panes[rng.below(dest_panes.len())];
        let drafts: Vec<_> = layout
            .windows()
            .into_iter()
            .map(|id| layout.draft_id(id).unwrap())
            .collect();
        if let Err(error) = layout.move_tab(from, tab, to, dest) {
            assert_eq!(error, LayoutError::TabLimit);
            return false;
        }
        let after: Vec<_> = layout
            .windows()
            .into_iter()
            .map(|id| layout.draft_id(id).unwrap())
            .collect();
        assert_eq!(drafts, after);
        true
    }

    fn open_or_window(layout: &mut Layout, rng: &mut Rng) -> bool {
        if rng.below(3) == 0 {
            return layout.new_window().is_ok();
        }
        let window = pick_window(layout, rng);
        let pane = layout.focused_pane(window).unwrap();
        let thread = ["alpha", "beta", "gamma"][rng.below(3)];
        let before = layout.draft_id(window).unwrap();
        if let Err(error) = layout.open_thread(window, pane, thread) {
            assert_eq!(error, LayoutError::TabLimit);
            return false;
        }
        assert_eq!(layout.draft_id(window).unwrap(), before);
        true
    }

    fn pick_window(layout: &Layout, rng: &mut Rng) -> WindowId {
        let windows = layout.windows();
        windows[rng.below(windows.len())]
    }
}
