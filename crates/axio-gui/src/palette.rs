//! The command palette: one field over the commands that work where focus
//! was, grouped, each with its key, run by keyboard alone.
//!
//! [`WithPalette`] wraps a window's content: it holds the palette, opens it
//! on `axio::OpenPalette` (⌘K), and when a command is chosen closes it,
//! gives focus back to what had it and dispatches the command's action
//! there, so context-scoped commands run where the person was.

pub mod fuzzy;
pub mod model;

use crate::components::{self, Tone};
use crate::keys::{self, OpenPalette, commands, file};
use crate::text_field::{TextField, TextFieldEvent};
use crate::theme::Theme;
use gpui::{
    AnyView, App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Global,
    HighlightStyle, MouseButton, Role, ScrollStrategy, StyledText, Subscription,
    UniformListScrollHandle, Window, actions, deferred, div, prelude::*, px, relative, rems,
    uniform_list,
};
use model::{Entry, Line, Model};

actions!(
    palette,
    [
        /// Highlight the next result.
        SelectNext,
        /// Highlight the previous result.
        SelectPrevious,
        /// Run the highlighted command.
        Confirm,
        /// Close the palette.
        Dismiss,
    ]
);

// Sizes in rems, so the palette grows with the app's text size. The theme
// has no rem tokens yet.
/// Every list row and heading is this tall, as `uniform_list` needs.
const ROW: f32 = 1.875;
/// The search field's height.
const FIELD: f32 = 2.75;
/// Rows shown before the list scrolls.
const ROWS: usize = 12;

/// Commands run from the palette, most recent first, for this run of the
/// app.
#[derive(Default)]
pub struct Recent(pub Vec<&'static str>);

impl Global for Recent {}

pub enum PaletteEvent {
    Run(&'static str),
    Dismissed,
}

pub struct Palette {
    model: Model,
    field: Entity<TextField>,
    scroll: UniformListScrollHandle,
    _field_events: Subscription,
}

impl EventEmitter<PaletteEvent> for Palette {}

impl Focusable for Palette {
    /// Focus goes to the search field.
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl Palette {
    pub fn new(model: Model, cx: &mut Context<Palette>) -> Palette {
        let field = cx.new(|cx| TextField::new("Search commands", "Search commands…", cx));
        let events = cx.subscribe(&field, |palette, field, event, cx| match event {
            TextFieldEvent::Changed => {
                palette.model.set_query(field.read(cx).text());
                palette.changed(cx);
            }
        });
        Palette {
            model,
            field,
            scroll: UniformListScrollHandle::new(),
            _field_events: events,
        }
    }

    pub fn model(&self) -> &Model {
        &self.model
    }

    pub fn field(&self) -> &Entity<TextField> {
        &self.field
    }

    fn changed(&mut self, cx: &mut Context<Palette>) {
        if let Some(line) = self.model.selected_line() {
            // Show the group's heading with its first row.
            let line = if self.model.selected_ix() == Some(0) {
                0
            } else {
                line
            };
            self.scroll.scroll_to_item(line, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Palette>) {
        self.model.select_next();
        self.changed(cx);
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Palette>) {
        self.model.select_previous();
        self.changed(cx);
    }

    /// The key right after an input method commits ends the composition;
    /// it neither runs nor closes.
    fn just_committed(&self, cx: &Context<Palette>) -> bool {
        self.field.read(cx).just_committed()
    }

    fn confirm(&mut self, _: &Confirm, _: &mut Window, cx: &mut Context<Palette>) {
        if self.just_committed(cx) {
            return;
        }
        if let Some(entry) = self.model.selected() {
            cx.emit(PaletteEvent::Run(entry.id));
        }
    }

    fn dismiss(&mut self, _: &Dismiss, _: &mut Window, cx: &mut Context<Palette>) {
        if self.just_committed(cx) {
            return;
        }
        cx.emit(PaletteEvent::Dismissed);
    }

    fn field_row(&self, theme: &Theme) -> impl IntoElement {
        div()
            .flex()
            .flex_row()
            .items_center()
            .h(rems(FIELD))
            .px(theme.space.lg)
            .border_b_1()
            .border_color(theme.colors.border)
            .font_family(theme.font.sans.clone())
            .text_size(theme.font.body)
            .text_color(theme.colors.text)
            .child(self.field.clone())
    }

    fn row(&self, line: Line, ix: usize, theme: &Theme, cx: &Context<Palette>) -> gpui::AnyElement {
        let base = div()
            .h(rems(ROW))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .px(theme.space.lg)
            .gap(theme.space.md);
        let item = match line {
            Line::Heading(heading) => {
                return base
                    .id(("palette-heading", ix))
                    .role(Role::Heading)
                    .aria_level(2)
                    .aria_label(heading)
                    .child(components::text(theme, Tone::Muted, heading))
                    .into_any_element();
            }
            Line::Item(item) => item,
        };
        let shown = &self.model.shown()[item];
        let entry = self.model.entry(shown.entry);
        let selected = self.model.selected_ix() == Some(item);
        let label = match &entry.keys {
            Some(keys) => format!("{}, {keys}", entry.title),
            None => entry.title.to_string(),
        };
        let title = highlighted(entry.title, &shown.positions);
        let hover = theme.colors.hover;
        base.id(("palette-row", item))
            .role(Role::ListBoxOption)
            .aria_label(label)
            .aria_selected(selected)
            .aria_position_in_set(item + 1)
            .aria_size_of_set(self.model.shown().len())
            .when(selected, |el| el.aria_active_descendant().bg(hover))
            .when_some(entry.aria_keys.clone(), |el, keys| {
                el.aria_keyshortcuts(keys)
            })
            .rounded(theme.space.radius)
            .cursor_pointer()
            .on_click(cx.listener(move |palette, _, _, cx| {
                palette.model.select(item);
                let id = palette.model.selected().map(|e| e.id);
                if let Some(id) = id {
                    cx.emit(PaletteEvent::Run(id));
                }
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .font_family(theme.font.sans.clone())
                    .text_size(theme.font.body)
                    .text_color(theme.colors.text)
                    .child(title),
            )
            .when_some(entry.keys.clone(), |el, keys| {
                el.child(components::text(theme, Tone::Muted, keys).flex_shrink_0())
            })
            .into_any_element()
    }
}

/// The title with its matched letters in semibold.
fn highlighted(title: &'static str, positions: &[usize]) -> StyledText {
    let strong = HighlightStyle {
        font_weight: Some(FontWeight::SEMIBOLD),
        ..Default::default()
    };
    let ranges = title
        .char_indices()
        .enumerate()
        .filter(|(n, _)| positions.contains(n))
        .map(|(_, (at, ch))| (at..at + ch.len_utf8(), strong));
    StyledText::new(title).with_highlights(ranges)
}

impl Render for Palette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let lines = self.model.lines().len();
        let found = self.model.shown().len();
        let status = match found {
            0 => "No commands".to_string(),
            1 => "1 command".to_string(),
            n => format!("{n} commands"),
        };
        let list = if lines == 0 {
            let message = format!("No commands match “{}”", self.model.query());
            div()
                .id("palette-empty")
                .role(Role::Paragraph)
                .aria_label(message.clone())
                .p(theme.space.lg)
                .child(components::text(&theme, Tone::Muted, message))
                .into_any_element()
        } else {
            let rows = cx.processor(|palette, range: std::ops::Range<usize>, _, cx| {
                let theme = Theme::get(cx).clone();
                range
                    .map(|ix| palette.row(palette.model.lines()[ix], ix, &theme, cx))
                    .collect::<Vec<_>>()
            });
            uniform_list("palette-results", lines, rows)
                .track_scroll(&self.scroll)
                .h(rems(ROW * lines.min(ROWS) as f32))
                .into_any_element()
        };
        div()
            .id("palette")
            .key_context(keys::key_context(Some("Palette"), cx))
            .role(Role::Dialog)
            .aria_label("Command palette")
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::dismiss))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(PaletteEvent::Dismissed)))
            .w(rems(40.))
            .max_w(relative(0.9))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(theme.space.radius)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface)
            .shadow_lg()
            .child(self.field_row(&theme))
            .child(
                // Read out as the results change; takes no room.
                div()
                    .id("palette-status")
                    .role(Role::Status)
                    .aria_label(status)
                    .absolute()
                    .size_0()
                    .overflow_hidden(),
            )
            .child(
                div()
                    .id("palette-list")
                    .role(Role::ListBox)
                    .aria_label("Commands")
                    .p(theme.space.xs)
                    .child(list),
            )
    }
}

/// The open palette, and where focus goes back to.
struct Open {
    palette: Entity<Palette>,
    restore: Option<FocusHandle>,
    _events: Subscription,
}

/// A window's root: its content, with the palette over it when open.
pub struct WithPalette {
    content: AnyView,
    focus: FocusHandle,
    open: Option<Open>,
}

impl WithPalette {
    pub fn new(content: AnyView, window: &mut Window, cx: &mut Context<WithPalette>) -> Self {
        let focus = cx.focus_handle();
        if window.focused(cx).is_none() {
            window.focus(&focus, cx);
        }
        WithPalette {
            content,
            focus,
            open: None,
        }
    }

    pub fn palette(&self) -> Option<&Entity<Palette>> {
        self.open.as_ref().map(|open| &open.palette)
    }

    fn toggle(&mut self, _: &OpenPalette, window: &mut Window, cx: &mut Context<WithPalette>) {
        if self.open.is_some() {
            self.close(window, cx);
            return;
        }
        let model = Model::new(entries(window, cx), cx.default_global::<Recent>().0.clone());
        let restore = window.focused(cx);
        let palette = cx.new(|cx| Palette::new(model, cx));
        let events = cx.subscribe_in(&palette, window, |root, _, event, window, cx| match event {
            PaletteEvent::Dismissed => root.close(window, cx),
            PaletteEvent::Run(id) => root.run(id, window, cx),
        });
        window.focus(&palette.focus_handle(cx), cx);
        self.open = Some(Open {
            palette,
            restore,
            _events: events,
        });
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<WithPalette>) {
        if let Some(open) = self.open.take() {
            let back = open.restore.unwrap_or_else(|| self.focus.clone());
            window.focus(&back, cx);
            cx.notify();
        }
    }

    fn run(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<WithPalette>) {
        self.close(window, cx);
        let recent = &mut cx.default_global::<Recent>().0;
        recent.retain(|r| *r != id);
        recent.insert(0, id);
        recent.truncate(model::RECENT);
        let action = commands::find(id).and_then(|c| cx.build_action(c.action, None).ok());
        if let Some(action) = action {
            window.dispatch_action(action, cx);
        }
    }
}

/// The commands that work where focus is now, each with its key.
fn entries(window: &Window, cx: &App) -> Vec<Entry> {
    let os = cx.platform_info().os;
    let stack = window.context_stack();
    commands::COMMANDS
        .iter()
        .filter(|c| c.available(os) && c.group != commands::Group::Hidden)
        .filter(|c| {
            c.when.is_none_or(|when| {
                file::parse_when(when).is_ok_and(|p| p.depth_of(&stack).is_some())
            })
        })
        .filter_map(|c| {
            let action = cx.build_action(c.action, None).ok()?;
            let binding = window.highest_precedence_binding_for_action(action.as_ref());
            Some(Entry {
                id: c.id,
                title: c.title,
                group: c.group,
                keys: binding.as_ref().map(|b| keys::display(b, os)),
                aria_keys: binding.as_ref().and_then(keys::aria),
            })
        })
        .collect()
}

impl Render for WithPalette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let top = window.viewport_size().height * 0.15;
        div()
            .id("window-root")
            .key_context(keys::key_context(None, cx))
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::toggle))
            .size_full()
            .relative()
            .child(self.content.clone())
            .when_some(self.palette().cloned(), |el, palette| {
                el.child(
                    deferred(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                            .flex()
                            .flex_col()
                            .items_center()
                            .pt(top)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(palette),
                    )
                    .with_priority(1),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Mode;
    use gpui::{TestAppContext, VisualTestContext};

    struct Content;

    impl Render for Content {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    fn open(cx: &mut TestAppContext) -> (Entity<WithPalette>, &mut VisualTestContext) {
        cx.update(|cx| {
            cx.set_global(Theme::new(Mode::Light));
            keys::init(None, cx);
        });
        let (root, cx) = cx.add_window_view(|window, cx| {
            let content = cx.new(|_| Content);
            WithPalette::new(content.into(), window, cx)
        });
        cx.run_until_parked();
        (root, cx)
    }

    fn shown(root: &Entity<WithPalette>, cx: &mut VisualTestContext) -> Option<Vec<&'static str>> {
        root.read_with(&*cx, |root, cx| {
            root.palette().map(|palette| {
                let model = palette.read(cx).model();
                model
                    .shown()
                    .iter()
                    .map(|s| model.entry(s.entry).id)
                    .collect()
            })
        })
    }

    fn selected(root: &Entity<WithPalette>, cx: &mut VisualTestContext) -> Option<usize> {
        root.read_with(&*cx, |root, cx| {
            root.palette()
                .and_then(|palette| palette.read(cx).model().selected_ix())
        })
    }

    #[gpui::test]
    fn the_palette_opens_filters_and_runs_by_keyboard(cx: &mut TestAppContext) {
        let (root, cx) = open(cx);
        assert_eq!(shown(&root, cx), None);
        cx.simulate_keystrokes("secondary-k");
        let listed = shown(&root, cx).expect("open");
        assert!(listed.contains(&"toggle-theme") && listed.contains(&"quit"));
        // Its own keys and the commands not here yet are not listed.
        assert!(!listed.contains(&"palette") && !listed.contains(&"palette-next"));
        assert!(!listed.contains(&"new-chat"));
        // The field has focus, and each row shows its key for this system.
        let (focused, quit_keys) = root.read_with(&*cx, |root, cx| {
            let palette = root.palette().unwrap().read(cx);
            let quit = palette
                .model()
                .shown()
                .iter()
                .map(|s| palette.model().entry(s.entry))
                .find(|e| e.id == "quit")
                .unwrap()
                .keys
                .clone();
            (palette.focus_handle(cx), quit)
        });
        assert!(cx.update(|window, _| focused.is_focused(window)));
        let os = cx.update(|_, cx| cx.platform_info().os);
        let expected = if os == gpui::OperatingSystem::Mac {
            "⌘Q"
        } else {
            "ctrl-Q"
        };
        assert_eq!(quit_keys.as_deref(), Some(expected));

        cx.simulate_keystrokes("t h e m e");
        assert_eq!(shown(&root, cx).unwrap(), ["toggle-theme"]);
        cx.simulate_keystrokes("backspace backspace backspace backspace backspace");
        assert_eq!(shown(&root, cx).unwrap().len(), listed.len());
        cx.simulate_keystrokes("t h e m e enter");
        assert_eq!(shown(&root, cx), None, "closed after running");
        assert_eq!(cx.update(|_, cx| Theme::get(cx).mode), Mode::Dark);
        // Focus is back where it was.
        let back = root.read_with(&*cx, |root, _| root.focus.clone());
        assert!(cx.update(|window, _| back.is_focused(window)));

        // Next time, what ran comes first.
        cx.simulate_keystrokes("secondary-k");
        assert_eq!(shown(&root, cx).unwrap()[0], "toggle-theme");
        cx.simulate_keystrokes("enter");
        assert_eq!(cx.update(|_, cx| Theme::get(cx).mode), Mode::Light);
    }

    #[gpui::test]
    fn arrows_move_and_escape_closes(cx: &mut TestAppContext) {
        let (root, cx) = open(cx);
        cx.simulate_keystrokes("secondary-k");
        let count = shown(&root, cx).unwrap().len();
        assert_eq!(selected(&root, cx), Some(0));
        cx.simulate_keystrokes("down down");
        assert_eq!(selected(&root, cx), Some(2));
        cx.simulate_keystrokes("up up up");
        assert_eq!(selected(&root, cx), Some(count - 1));
        cx.simulate_keystrokes("escape");
        assert_eq!(shown(&root, cx), None);
        assert_eq!(cx.update(|_, cx| Theme::get(cx).mode), Mode::Light);
        let back = root.read_with(&*cx, |root, _| root.focus.clone());
        assert!(cx.update(|window, _| back.is_focused(window)));
        // The palette's key closes it too.
        cx.simulate_keystrokes("secondary-k");
        assert!(shown(&root, cx).is_some());
        cx.simulate_keystrokes("secondary-k");
        assert_eq!(shown(&root, cx), None);
    }

    #[gpui::test]
    fn enter_while_composing_finishes_the_word_and_runs_nothing(cx: &mut TestAppContext) {
        let (root, cx) = open(cx);
        cx.simulate_keystrokes("secondary-k");
        let field = root.read_with(&*cx, |root, cx| {
            root.palette().unwrap().read(cx).field().clone()
        });
        // An input method composing a word in Latin letters, as pinyin does.
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                use gpui::EntityInputHandler;
                field.replace_and_mark_text_in_range(None, "theme", None, window, cx)
            })
        });
        cx.run_until_parked();
        assert_eq!(shown(&root, cx).unwrap(), ["toggle-theme"]);
        cx.simulate_keystrokes("enter");
        assert_eq!(shown(&root, cx).unwrap(), ["toggle-theme"], "still open");
        assert!(!field.read_with(&*cx, |field, _| field.is_composing()));
        assert_eq!(
            field.read_with(&*cx, |field, _| field.text().to_string()),
            "theme"
        );
        assert_eq!(cx.update(|_, cx| Theme::get(cx).mode), Mode::Light);
        // Now Enter runs the command.
        cx.simulate_keystrokes("enter");
        assert_eq!(shown(&root, cx), None);
        assert_eq!(cx.update(|_, cx| Theme::get(cx).mode), Mode::Dark);
    }

    #[gpui::test]
    fn the_key_after_an_input_method_commits_runs_nothing(cx: &mut TestAppContext) {
        use gpui::EntityInputHandler;
        let (root, cx) = open(cx);
        cx.simulate_keystrokes("secondary-k");
        let field = root.read_with(&*cx, |root, cx| {
            root.palette().unwrap().read(cx).field().clone()
        });
        // Composed, then committed by the input method before the key
        // that ended it is matched.
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(None, "theme", None, window, cx);
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_text_in_range(None, "theme", window, cx);
            })
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        assert_eq!(shown(&root, cx).unwrap(), ["toggle-theme"], "still open");
        assert_eq!(cx.update(|_, cx| Theme::get(cx).mode), Mode::Light);
        // Escape after a commit does not close it either.
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(None, " ", None, window, cx);
                field.replace_text_in_range(None, "", window, cx);
            })
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        assert!(shown(&root, cx).is_some(), "still open");
        // The next Enter runs.
        cx.simulate_keystrokes("enter");
        assert_eq!(shown(&root, cx), None);
        assert_eq!(cx.update(|_, cx| Theme::get(cx).mode), Mode::Dark);
    }

    #[gpui::test]
    fn nothing_found_runs_nothing(cx: &mut TestAppContext) {
        let (root, cx) = open(cx);
        cx.simulate_keystrokes("secondary-k z z z z enter");
        assert_eq!(shown(&root, cx), Some(Vec::new()), "still open");
        assert_eq!(cx.update(|_, cx| Theme::get(cx).mode), Mode::Light);
    }
}
