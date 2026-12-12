//! One file's unified diff, for a tool card (U2) and a review (U8).
//!
//! The model ([`model`]) is plain Rust. This view paints it: a header, then
//! a virtual list of lines. Tab stops on the diff once; up and down move
//! between hunks and the "show unchanged lines" rows; Enter opens those rows.

mod model;

pub use model::{
    ApplyError, DiffLine, DiffOptions, DiffRow, FileDiff, FileStatus, Gap, Hunk, HunkId,
    LineEnding, LineKind, apply, compute, compute_bytes, layout,
};

use crate::theme::Theme;
use gpui::{
    AnyElement, App, ClickEvent, Context, FocusHandle, Focusable, FontFeatures, HighlightStyle,
    Hsla, IntoElement, KeyBinding, ListSizingBehavior, Render, ScrollStrategy, SharedString,
    StyledText, UnderlineStyle, UniformListScrollHandle, Window, actions, div, prelude::*, px,
    uniform_list,
};
use std::ops::Range;
use std::sync::{Arc, LazyLock};

actions!(diff, [DiffMoveUp, DiffMoveDown, DiffOpen]);

struct DiffKeysSet;
impl gpui::Global for DiffKeysSet {}

/// Bind plain up, down and enter in the `Diff` key context. Shift and ctrl
/// are not bound, so they do not move the selection. A second call on the
/// same app does nothing.
pub fn bind_keys(cx: &mut App) {
    if cx.has_global::<DiffKeysSet>() {
        return;
    }
    cx.set_global(DiffKeysSet);
    cx.bind_keys([
        KeyBinding::new("up", DiffMoveUp, Some("Diff")),
        KeyBinding::new("down", DiffMoveDown, Some("Diff")),
        KeyBinding::new("enter", DiffOpen, Some("Diff")),
    ]);
}

/// Added and removed lines want their own washes. Until `theme.rs` has
/// them, added uses a light `accent` and removed a light `error`.
fn added_wash(theme: &Theme) -> Hsla {
    theme.colors.accent.opacity(0.16)
}

fn removed_wash(theme: &Theme) -> Hsla {
    theme.colors.error.opacity(0.16)
}

fn added_word(theme: &Theme) -> Hsla {
    theme.colors.accent.opacity(0.45)
}

fn removed_word(theme: &Theme) -> Hsla {
    theme.colors.error.opacity(0.45)
}

fn tabular() -> FontFeatures {
    static FEATURES: LazyLock<FontFeatures> =
        LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".into(), 1)])));
    FEATURES.clone()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopKind {
    Hunk(usize),
    Collapse(usize),
    More,
    Binary,
}

struct Stop {
    row: usize,
    kind: StopKind,
}

fn stops_in(rows: &[DiffRow]) -> Vec<Stop> {
    let mut stops = Vec::new();
    let mut seen_hunk = None;
    for (row, item) in rows.iter().enumerate() {
        match *item {
            DiffRow::Line { hunk, .. } => {
                if seen_hunk != Some(hunk) {
                    stops.push(Stop {
                        row,
                        kind: StopKind::Hunk(hunk),
                    });
                    seen_hunk = Some(hunk);
                }
            }
            DiffRow::Collapse { gap, .. } => stops.push(Stop {
                row,
                kind: StopKind::Collapse(gap),
            }),
            DiffRow::More { .. } => stops.push(Stop {
                row,
                kind: StopKind::More,
            }),
            DiffRow::Binary | DiffRow::TooLarge => stops.push(Stop {
                row,
                kind: StopKind::Binary,
            }),
            DiffRow::GapLine { .. } | DiffRow::Unchanged => {}
        }
    }
    stops
}

fn first_hunk(stops: &[Stop]) -> usize {
    stops
        .iter()
        .position(|stop| matches!(stop.kind, StopKind::Hunk(_)))
        .unwrap_or(0)
}

/// Unified diff of one file. Give it a bounded height; the line list
/// virtualises.
pub struct DiffView {
    diff: FileDiff,
    expanded: Vec<bool>,
    max_lines: usize,
    rows: Vec<DiffRow>,
    stops: Vec<Stop>,
    active: usize,
    list_id: SharedString,
    /// Digits for both gutters, computed once when the diff is opened.
    number_width: usize,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
}

impl DiffView {
    pub fn new(
        diff: FileDiff,
        max_lines: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let list_id = SharedString::from(format!("diff-lines-{:?}", cx.entity_id()));
        let focus = cx.focus_handle().tab_stop(true);
        bind_keys(cx);
        let number_width = diff.line_number_width();
        let mut view = Self {
            expanded: vec![false; diff.gaps.len()],
            max_lines,
            rows: Vec::new(),
            stops: Vec::new(),
            active: 0,
            list_id,
            number_width,
            focus: focus.clone(),
            scroll: UniformListScrollHandle::new(),
            diff,
        };
        view.rebuild(false);
        cx.on_focus(&focus, window, |this, _, cx| {
            this.scroll_active();
            cx.notify();
        })
        .detach();
        view
    }

    pub fn diff(&self) -> &FileDiff {
        &self.diff
    }

    pub fn rows(&self) -> &[DiffRow] {
        &self.rows
    }

    /// Gutter width chosen when the view was built. Not recomputed per row.
    pub fn number_width(&self) -> usize {
        self.number_width
    }

    /// The hunk up/down has landed on, if the selection is a hunk.
    pub fn active_hunk(&self) -> Option<HunkId> {
        let StopKind::Hunk(index) = self.stops.get(self.active)?.kind else {
            return None;
        };
        self.diff.hunks.get(index).map(|hunk| hunk.id)
    }

    fn rebuild(&mut self, keep_place: bool) {
        let previous = self.stops.get(self.active).map(|stop| stop.kind);
        self.rows = layout(&self.diff, &self.expanded, self.max_lines);
        self.stops = stops_in(&self.rows);
        if self.stops.is_empty() {
            self.active = 0;
            return;
        }
        if keep_place
            && let Some(kind) = previous
            && let Some(index) = self.stops.iter().position(|stop| stop.kind == kind)
        {
            self.active = index;
            return;
        }
        self.active = first_hunk(&self.stops);
    }

    fn scroll_active(&self) {
        if let Some(stop) = self.stops.get(self.active) {
            self.scroll
                .scroll_to_item(stop.row, ScrollStrategy::Nearest);
        }
    }

    fn nudge(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.stops.is_empty() {
            return;
        }
        let last = self.stops.len() - 1;
        let next = (self.active as isize + delta).clamp(0, last as isize) as usize;
        if next == self.active {
            return;
        }
        self.active = next;
        self.scroll_active();
        cx.notify();
    }

    fn activate(&mut self, cx: &mut Context<Self>) {
        let Some(kind) = self.stops.get(self.active).map(|stop| stop.kind) else {
            return;
        };
        match kind {
            StopKind::Collapse(gap) => self.open_gap(gap, cx),
            StopKind::More => self.show_more(cx),
            StopKind::Hunk(_) | StopKind::Binary => {}
        }
    }

    fn open_gap(&mut self, gap: usize, cx: &mut Context<Self>) {
        if let Some(flag) = self.expanded.get_mut(gap) {
            *flag = true;
            let hunks = self.diff.hunks.len();
            self.rebuild(false);
            if let Some(hunk) = model::hunk_index_for_gap(gap, hunks)
                && let Some(index) = self
                    .stops
                    .iter()
                    .position(|stop| stop.kind == StopKind::Hunk(hunk))
            {
                self.active = index;
            }
            self.scroll_active();
            cx.notify();
        }
    }

    fn show_more(&mut self, cx: &mut Context<Self>) {
        let more_row = self
            .stops
            .iter()
            .find(|stop| stop.kind == StopKind::More)
            .map(|stop| stop.row);
        self.max_lines = usize::MAX;
        self.rebuild(false);
        if let Some(row) = more_row {
            let rows: Vec<usize> = self.stops.iter().map(|stop| stop.row).collect();
            if let Some(index) = model::first_stop_on_row(&rows, row) {
                self.active = index;
            }
        }
        self.scroll_active();
        cx.notify();
    }

    fn summary(&self) -> String {
        let path = &self.diff.path;
        if self.diff.too_large {
            format!("{path}, too large to show, keep or discard the whole file")
        } else if self.diff.binary {
            if self.diff.hunks.is_empty() {
                format!("{path}, binary file, unchanged")
            } else {
                format!("{path}, binary file")
            }
        } else if self.diff.hunks.is_empty() {
            format!("{path}, unchanged")
        } else {
            format!(
                "{path}, {}, {}",
                line_phrase(self.diff.added, "added"),
                line_phrase(self.diff.removed, "removed"),
            )
        }
    }
}

impl Focusable for DiffView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DiffView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let summary = SharedString::from(self.summary());
        let list_id = self.list_id.clone();
        let root_id = SharedString::from(format!("{list_id}-root"));
        let count = self.rows.len();
        let accent = Theme::get(cx).colors.accent;
        let surface = Theme::get(cx).colors.surface;
        let header = self.header(cx);
        let lines = uniform_list(
            list_id,
            count,
            cx.processor(|this, range: Range<usize>, window, cx| {
                range
                    .map(|index| this.row(index, window, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .track_scroll(&self.scroll)
        .flex_1()
        .min_h(px(0.))
        .w_full();
        div()
            .id(root_id)
            .track_focus(&self.focus)
            .tab_stop(true)
            .key_context("Diff")
            .on_action(cx.listener(|this, _: &DiffMoveUp, _, cx| this.nudge(-1, cx)))
            .on_action(cx.listener(|this, _: &DiffMoveDown, _, cx| this.nudge(1, cx)))
            .on_action(cx.listener(|this, _: &DiffOpen, _, cx| this.activate(cx)))
            .role(gpui::Role::Group)
            .aria_label(summary)
            .aria_description("Up and down move between changes. Enter shows hidden lines.")
            .border_2()
            .border_color(accent.opacity(0.))
            .focus_visible(move |style| style.border_color(accent))
            .size_full()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .bg(surface)
            .child(header)
            .child(lines)
    }
}

impl DiffView {
    fn header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx);
        let row_h = theme.space.xl;
        div()
            .w_full()
            .h(row_h)
            .flex()
            .flex_row()
            .items_center()
            .flex_shrink_0()
            .gap(theme.space.md)
            .px(theme.space.md)
            .border_b_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface)
            .font_family(theme.font.mono.clone())
            .text_size(theme.font.small)
            .font_features(tabular())
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(theme.colors.text)
                    .child(self.diff.path.clone()),
            )
            .child(self.counts(theme))
            .into_any_element()
    }

    fn counts(&self, theme: &Theme) -> AnyElement {
        if self.diff.binary {
            let label = if self.diff.hunks.is_empty() {
                "unchanged"
            } else {
                "binary"
            };
            return div()
                .text_color(theme.colors.muted)
                .child(label)
                .into_any_element();
        }
        div()
            .flex()
            .flex_row()
            .gap(theme.space.sm)
            .child(
                div()
                    .text_color(theme.colors.accent)
                    .child(format!("+{}", self.diff.added)),
            )
            .child(
                div()
                    .text_color(theme.colors.error)
                    .child(format!("−{}", self.diff.removed)),
            )
            .into_any_element()
    }

    fn row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(item) = self.rows.get(index).copied() else {
            return div().into_any_element();
        };
        match item {
            DiffRow::Collapse { gap, lines } => self.collapse_row(gap, lines, cx),
            DiffRow::More { lines } => self.more_row(lines, cx),
            DiffRow::Binary => {
                let label = self.diff.whole_label();
                self.note_row("binary", label, cx)
            }
            DiffRow::TooLarge => {
                let label = self.diff.whole_label();
                self.note_row("large", label, cx)
            }
            DiffRow::Unchanged => self.note_row("unchanged", "Unchanged", cx),
            DiffRow::GapLine { gap, line } => self.gap_line(gap, line, cx),
            DiffRow::Line { hunk, line } => self.hunk_line(hunk, line, window, cx),
        }
    }

    fn note_row(&self, id: &str, label: &'static str, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx);
        self.row_shell(theme, theme.colors.surface, false)
            .id(SharedString::from(format!("{}-{id}", self.list_id)))
            .role(gpui::Role::Group)
            .aria_label(label)
            .px(theme.space.md)
            .text_color(theme.colors.muted)
            .font_family(theme.font.sans.clone())
            .child(label)
            .into_any_element()
    }

    fn collapse_row(&mut self, gap: usize, lines: usize, cx: &mut Context<Self>) -> AnyElement {
        let label = SharedString::from(show_unchanged(lines));
        let selected = self
            .stops
            .get(self.active)
            .is_some_and(|stop| stop.kind == StopKind::Collapse(gap));
        let focus = self.focus.clone();
        let click = cx.listener(move |this, _: &ClickEvent, window, cx| {
            focus.focus(window, cx);
            this.open_gap(gap, cx);
        });
        let theme = Theme::get(cx);
        let hover = theme.colors.hover;
        self.row_shell(theme, theme.colors.surface, selected)
            .id(SharedString::from(format!("{}-gap-{gap}", self.list_id)))
            .role(gpui::Role::Button)
            .aria_label(label.clone())
            .aria_expanded(false)
            .when(selected, |row| row.aria_active_descendant())
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .on_click(click)
            .px(theme.space.md)
            .text_color(theme.colors.muted)
            .font_family(theme.font.sans.clone())
            .child(label)
            .into_any_element()
    }

    fn more_row(&mut self, lines: usize, cx: &mut Context<Self>) -> AnyElement {
        let label = SharedString::from(show_more(lines));
        let selected = self
            .stops
            .get(self.active)
            .is_some_and(|stop| stop.kind == StopKind::More);
        let focus = self.focus.clone();
        let click = cx.listener(move |this, _: &ClickEvent, window, cx| {
            focus.focus(window, cx);
            this.show_more(cx);
        });
        let theme = Theme::get(cx);
        let hover = theme.colors.hover;
        self.row_shell(theme, theme.colors.surface, selected)
            .id(SharedString::from(format!("{}-more", self.list_id)))
            .role(gpui::Role::Button)
            .aria_label(label.clone())
            .when(selected, |row| row.aria_active_descendant())
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .on_click(click)
            .px(theme.space.md)
            .text_color(theme.colors.muted)
            .font_family(theme.font.sans.clone())
            .child(label)
            .into_any_element()
    }

    fn hunk_line(
        &mut self,
        hunk: usize,
        line: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(text) = self
            .diff
            .hunks
            .get(hunk)
            .and_then(|hunk| hunk.lines.get(line))
            .cloned()
        else {
            return div().into_any_element();
        };
        let selected = self
            .stops
            .get(self.active)
            .is_some_and(|stop| stop.kind == StopKind::Hunk(hunk));
        let hunks = self.diff.hunks.len();
        let first = line == 0;
        let focus = self.focus.clone();
        let click = cx.listener(move |this, _: &ClickEvent, window, cx| {
            focus.focus(window, cx);
            this.select_row_hunk(hunk, cx);
        });
        self.paint_line(
            &text,
            selected && self.focus.is_focused(window),
            first.then_some((hunk + 1, hunks)),
            click,
            cx,
        )
    }

    fn select_row_hunk(&mut self, hunk: usize, cx: &mut Context<Self>) {
        if let Some(index) = self
            .stops
            .iter()
            .position(|stop| stop.kind == StopKind::Hunk(hunk))
        {
            self.active = index;
            self.scroll_active();
            cx.notify();
        }
    }

    fn gap_line(&self, gap: usize, line: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(text) = self.diff.gap_line(gap, line).cloned() else {
            return div().into_any_element();
        };
        let focus = self.focus.clone();
        self.paint_line(
            &text,
            false,
            None,
            move |_, window, cx| {
                focus.focus(window, cx);
            },
            cx,
        )
    }

    fn paint_line(
        &self,
        line: &DiffLine,
        marked: bool,
        place: Option<(usize, usize)>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        let wash = match line.kind {
            LineKind::Added => added_wash(theme),
            LineKind::Removed => removed_wash(theme),
            LineKind::Context if marked => theme.colors.hover,
            LineKind::Context => theme.colors.surface,
        };
        let mark = match line.kind {
            LineKind::Added => "+",
            LineKind::Removed => "−",
            LineKind::Context => " ",
        };
        let width = self.number_width;
        let old_no = pad_no(line.old_no, width);
        let new_no = pad_no(line.new_no, width);
        let label = SharedString::from(line_label(line));
        let tag = match line.kind {
            LineKind::Added => "a",
            LineKind::Removed => "r",
            LineKind::Context => "c",
        };
        let id = SharedString::from(format!(
            "{}-{tag}-{}-{}",
            self.list_id,
            line.old_no.unwrap_or(0),
            line.new_no.unwrap_or(0)
        ));
        let word = match line.kind {
            LineKind::Added => added_word(theme),
            LineKind::Removed => removed_word(theme),
            LineKind::Context => theme.colors.surface,
        };
        let highlights = line.highlight.clone();
        let text = line.text.clone();
        let group = place.is_some();
        self.row_shell(theme, wash, marked)
            .id(id)
            .role(if group {
                gpui::Role::Group
            } else {
                gpui::Role::ListItem
            })
            .aria_label(label)
            .cursor_pointer()
            .on_click(on_click)
            .when(marked, |row| row.aria_selected(true))
            .when(marked && group, |row| row.aria_active_descendant())
            .when_some(place, |row, (position, size)| {
                row.aria_position_in_set(position).aria_size_of_set(size)
            })
            .child(gutter_mark(theme, mark))
            .child(gutter_no(theme, old_no))
            .child(gutter_no(theme, new_no))
            .child(line_text(theme, text, highlights, word))
            .into_any_element()
    }

    /// Every row is the same height, with a 2px leading edge so a marked
    /// hunk does not shift the text. The edge uses `text` as a stand-in
    /// for `focus_ring`; the keyboard ring on the diff itself is separate.
    fn row_shell(&self, theme: &Theme, wash: Hsla, marked: bool) -> gpui::Div {
        let edge = if marked {
            theme.colors.text
        } else {
            theme.colors.text.opacity(0.)
        };
        div()
            .w_full()
            .h(theme.space.xl)
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_center()
            .overflow_hidden()
            .border_l_2()
            .border_color(edge)
            .bg(wash)
    }
}

fn gutter_mark(theme: &Theme, mark: &'static str) -> gpui::Div {
    div()
        .w(theme.space.lg)
        .flex_shrink_0()
        .font_family(theme.font.mono.clone())
        .text_size(theme.font.small)
        .text_color(theme.colors.text)
        .child(mark)
}

fn gutter_no(theme: &Theme, text: String) -> gpui::Div {
    div()
        .w(theme.space.gutter)
        .flex_shrink_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .font_family(theme.font.mono.clone())
        .text_size(theme.font.small)
        .text_color(theme.colors.text)
        .font_features(tabular())
        .child(text)
}

fn line_text(theme: &Theme, text: String, highlights: Vec<Range<usize>>, word: Hsla) -> gpui::Div {
    let body = if highlights.is_empty() {
        div().child(text).into_any_element()
    } else {
        let style = HighlightStyle {
            background_color: Some(word),
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(word),
                wavy: false,
            }),
            ..Default::default()
        };
        StyledText::new(text)
            .with_highlights(highlights.into_iter().map(|range| (range, style)))
            .into_any_element()
    };
    div()
        .flex_1()
        .min_w(px(0.))
        .overflow_hidden()
        .whitespace_nowrap()
        .font_family(theme.font.mono.clone())
        .text_size(theme.font.small)
        .text_color(theme.colors.text)
        .child(body)
}

fn pad_no(no: Option<usize>, width: usize) -> String {
    match no {
        Some(no) => format!("{no:>width$}"),
        None => " ".repeat(width),
    }
}

fn line_phrase(count: usize, word: &str) -> String {
    if count == 1 {
        format!("1 line {word}")
    } else {
        format!("{count} lines {word}")
    }
}

fn show_unchanged(lines: usize) -> String {
    if lines == 1 {
        "Show 1 unchanged line".to_string()
    } else {
        format!("Show {lines} unchanged lines")
    }
}

fn show_more(lines: usize) -> String {
    if lines == 1 {
        "Show 1 more line".to_string()
    } else {
        format!("Show {lines} more lines")
    }
}

fn line_label(line: &DiffLine) -> String {
    let kind = match line.kind {
        LineKind::Added => "Added",
        LineKind::Removed => "Removed",
        LineKind::Context => "Unchanged",
    };
    let place = match (line.old_no, line.new_no) {
        (Some(old), Some(new)) => format!("lines {old} and {new}"),
        (Some(old), None) => format!("line {old}"),
        (None, Some(new)) => format!("line {new}"),
        (None, None) => "line".to_string(),
    };
    if let Some(note) = line.ending_announcement() {
        return format!("{kind}, {place}, {note}");
    }
    let text = clip(&line.text, 200);
    let mut label = format!("{kind}, {place}, {text}");
    if line.no_newline && line.kind != LineKind::Context {
        label.push_str(", no trailing newline");
    }
    label
}

fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{Mode, Theme};
    use gpui::{Bounds, TestAppContext, VisualTestContext, WindowBounds, WindowOptions, size};

    const BEFORE: &str = "a\nb\nc\nd\ne\nf\ng\nh\ni\n";
    const AFTER: &str = "a\nb\nC\nd\ne\nf\ng\nH\ni\n";

    fn fixture() -> FileDiff {
        compute(
            "src/auth.rs",
            BEFORE,
            AFTER,
            DiffOptions {
                context: 1,
                max_lines: 4_000,
            },
        )
    }

    #[gpui::test]
    async fn a_fixture_diff_exposes_its_structure(cx: &mut TestAppContext) {
        let diff = fixture();
        assert_eq!(diff.hunks.len(), 2);
        let window = cx
            .update(|cx| {
                cx.set_global(Theme::new(Mode::Light));
                let bounds = Bounds::centered(None, size(px(800.), px(700.)), cx);
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        ..Default::default()
                    },
                    |window, cx| cx.new(|cx| DiffView::new(diff, 4_000, window, cx)),
                )
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut cx).unwrap();
        cx.run_until_parked();

        let (rows, active) =
            view.read_with(&cx, |view, _| (view.rows().to_vec(), view.active_hunk()));
        let collapses: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                DiffRow::Collapse { lines, .. } => Some(*lines),
                _ => None,
            })
            .collect();
        assert_eq!(collapses, vec![1, 2]);
        assert!(rows.iter().any(|row| matches!(row, DiffRow::Line { .. })));
        assert_eq!(active, Some(diff_hunk(&view, &cx, 0)));
        let (stored, fresh) = view.read_with(&cx, |view, _| {
            (view.number_width(), view.diff.line_number_width())
        });
        assert_eq!(stored, fresh);

        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        draw(&mut cx);
        let tree = cx
            .update(|window, _| window.debug_a11y_tree_json())
            .expect("accessibility tree");
        assert!(tree.contains("src/auth.rs"), "{tree}");
        assert!(tree.contains("2 lines added"), "{tree}");
        assert!(tree.contains("Show 2 unchanged lines"), "{tree}");
        assert!(tree.contains("Added, line"), "{tree}");

        cx.update(|_, app| app.set_global(Theme::new(Mode::Dark)));
        view.update(&mut cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert_eq!(view.read_with(&cx, |view, _| view.rows().len()), rows.len());
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.update(|window, app| {
            window.draw(app).clear(app);
        });
    }

    fn diff_hunk(view: &gpui::Entity<DiffView>, cx: &VisualTestContext, index: usize) -> HunkId {
        view.read_with(cx, |view, _| view.diff.hunks[index].id)
    }

    #[gpui::test]
    async fn arrows_move_between_hunks_and_enter_opens_a_gap(cx: &mut TestAppContext) {
        let diff = fixture();
        let window = cx
            .update(|cx| {
                cx.set_global(Theme::new(Mode::Light));
                cx.open_window(Default::default(), |window, cx| {
                    cx.new(|cx| DiffView::new(diff, 4_000, window, cx))
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut cx).unwrap();
        cx.run_until_parked();
        let handle = view.read_with(&cx, |view, _| view.focus.clone());
        cx.update(|window, app| window.focus(&handle, app));
        cx.run_until_parked();
        draw(&mut cx);
        let before_move = view.read_with(&cx, |view, _| view.active);
        cx.simulate_keystrokes("shift-down");
        cx.simulate_keystrokes("ctrl-down");
        assert_eq!(view.read_with(&cx, |view, _| view.active), before_move);
        cx.simulate_keystrokes("down");
        let kind = view.read_with(&cx, |view, _| view.stops[view.active].kind);
        assert_eq!(kind, StopKind::Collapse(1));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let opened = view.read_with(&cx, |view, _| {
            view.rows
                .iter()
                .any(|row| matches!(row, DiffRow::GapLine { gap: 1, .. }))
        });
        assert!(opened);
    }

    #[gpui::test]
    async fn a_binary_file_says_so(cx: &mut TestAppContext) {
        let diff = compute("data.bin", "a\0b", "a\0c", DiffOptions::default());
        let window = cx
            .update(|cx| {
                cx.set_global(Theme::new(Mode::Dark));
                cx.open_window(Default::default(), |window, cx| {
                    cx.new(|cx| DiffView::new(diff, 4_000, window, cx))
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut cx).unwrap();
        cx.run_until_parked();
        assert_eq!(
            view.read_with(&cx, |view, _| view.rows().to_vec()),
            vec![DiffRow::Binary]
        );
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        draw(&mut cx);
        let tree = cx
            .update(|window, _| window.debug_a11y_tree_json())
            .unwrap_or_default();
        assert!(
            tree.contains("Binary file") || tree.contains("binary file"),
            "{tree}"
        );
    }

    struct TabHost {
        before: FocusHandle,
        diff: gpui::Entity<DiffView>,
    }

    impl Render for TabHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            // The app's root window moves focus on Tab; this host stands in for it.
            div()
                .size_full()
                .flex()
                .flex_col()
                .on_key_down(|event: &gpui::KeyDownEvent, window, cx| {
                    if event.keystroke.key == "tab" {
                        if event.keystroke.modifiers.shift {
                            window.focus_prev(cx);
                        } else {
                            window.focus_next(cx);
                        }
                    }
                })
                .child(
                    div()
                        .id("before-diff")
                        .track_focus(&self.before)
                        .tab_stop(true)
                        .child("Before"),
                )
                .child(self.diff.clone())
        }
    }

    #[gpui::test]
    async fn tab_from_another_control_focuses_the_diff(cx: &mut TestAppContext) {
        let diff = fixture();
        let window = cx
            .update(|cx| {
                cx.set_global(Theme::new(Mode::Light));
                cx.open_window(Default::default(), |window, cx| {
                    cx.new(|cx| {
                        let diff = cx.new(|cx| DiffView::new(diff, 4_000, window, cx));
                        TabHost {
                            before: cx.focus_handle().tab_stop(true),
                            diff,
                        }
                    })
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let host = window.root(&mut cx).unwrap();
        cx.run_until_parked();
        let (before, diff_focus) = host.read_with(&cx, |host, app| {
            (host.before.clone(), host.diff.read(app).focus.clone())
        });
        cx.update(|window, app| before.focus(window, app));
        draw(&mut cx);
        cx.simulate_keystrokes("tab");
        draw(&mut cx);
        let focused = cx.update(|window, _| diff_focus.is_focused(window));
        assert!(focused);
    }
}
