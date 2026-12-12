//! The composer's editable text and its platform input handler.

use crate::{components, theme::Theme};
use gpui::{
    Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler, EntityInputHandler,
    FocusHandle, HighlightStyle, KeyDownEvent, MouseButton, Pixels, Point, Role, ScrollHandle,
    StyledText, TextLayout, UTF16Selection, UnderlineStyle, Window, canvas, div, fill, prelude::*,
    px, relative, size,
};
use std::ops::Range;

const PASTE_LIMIT: usize = 256 * 1024;

pub(crate) struct Prompt {
    pub focus: FocusHandle,
    pub text: String,
    anchor: usize,
    caret: usize,
    marked: Option<Range<usize>>,
    layout: Option<TextLayout>,
    selecting: bool,
    scroll: ScrollHandle,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    typing: bool,
    paste_rejected: bool,
}

struct Edit {
    start: usize,
    removed: String,
    inserted: String,
    before: (usize, usize),
    after: usize,
    composition: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    Typing,
    Composition,
    Other,
}

impl Prompt {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle().tab_stop(true),
            text: String::new(),
            anchor: 0,
            caret: 0,
            marked: None,
            layout: None,
            selecting: false,
            scroll: ScrollHandle::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            typing: false,
            paste_rejected: false,
        }
    }

    pub fn ready(&self) -> bool {
        self.marked.is_none() && !self.text.trim().is_empty()
    }

    pub fn clear(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.text.clear();
        self.marked = None;
        self.undo.clear();
        self.redo.clear();
        self.paste_rejected = false;
        self.select(0, false, window, cx);
        window.notify_text_input_changed(&self.focus);
    }

    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }

    fn select(&mut self, at: usize, extend: bool, window: &Window, cx: &mut Context<Self>) {
        self.typing = false;
        self.caret = at;
        if !extend {
            self.anchor = at;
        }
        if at == self.text.len() {
            self.scroll.scroll_to_bottom();
        }
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    fn byte(&self, units: usize) -> usize {
        let mut consumed = 0;
        for (byte, ch) in self.text.char_indices() {
            consumed += ch.len_utf16();
            if consumed > units {
                return byte;
            }
        }
        self.text.len()
    }

    fn units(&self, byte: usize) -> usize {
        self.text[..byte].encode_utf16().count()
    }

    fn replace(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Range<usize> {
        self.replace_as(range, text, Change::Other, window, cx)
    }

    fn replace_as(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        kind: Change,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Range<usize> {
        let range = range
            .map(|r| self.byte(r.start)..self.byte(r.end))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection());
        let inserted = range.start..range.start + text.len();
        let typing = kind == Change::Typing
            && range.is_empty()
            && text.chars().count() == 1
            && !text.contains('\n')
            && self.marked.is_none();
        if self.text[range.clone()] != *text {
            if let Some(edit) = self.undo.last_mut()
                && edit.composition
                && self.marked.as_ref() == Some(&range)
            {
                edit.inserted = text.to_owned();
                edit.after = inserted.end;
            } else if let Some(edit) = self.undo.last_mut()
                && typing
                && self.typing
                && edit.after == range.start
            {
                edit.inserted.push_str(text);
                edit.after = inserted.end;
            } else {
                if self.undo.len() == 32 {
                    self.undo.remove(0);
                }
                self.undo.push(Edit {
                    start: range.start,
                    removed: self.text[range.clone()].to_owned(),
                    inserted: text.to_owned(),
                    before: (self.anchor, self.caret),
                    after: inserted.end,
                    composition: kind == Change::Composition,
                });
            }
            self.redo.clear();
        }
        self.text.replace_range(range.clone(), text);
        self.marked = None;
        self.layout = None;
        self.paste_rejected = false;
        self.select(inserted.end, false, window, cx);
        self.typing = typing;
        window.notify_text_input_changed(&self.focus);
        inserted
    }

    fn undo(&mut self, forward: bool, window: &Window, cx: &mut Context<Self>) {
        let popped = if forward {
            self.redo.pop()
        } else {
            self.undo.pop()
        };
        if let Some(edit) = popped {
            let (old, new, selection) = if forward {
                (&edit.removed, &edit.inserted, (edit.after, edit.after))
            } else {
                (&edit.inserted, &edit.removed, edit.before)
            };
            self.text
                .replace_range(edit.start..edit.start + old.len(), new);
            self.anchor = selection.0;
            self.layout = None;
            self.select(selection.1, true, window, cx);
            window.notify_text_input_changed(&self.focus);
            if forward {
                self.undo.push(edit);
            } else {
                self.redo.push(edit);
            }
        }
    }

    fn paste_text(&mut self, text: &str, window: &Window, cx: &mut Context<Self>) {
        if self.text.len() - self.selection().len() + text.len() > PASTE_LIMIT {
            self.paste_rejected = true;
            cx.notify();
        } else {
            self.replace(None, &text.replace("\r\n", "\n"), window, cx);
        }
    }

    fn index(&self, position: Point<Pixels>) -> Option<usize> {
        let layout = self.layout.as_ref()?;
        Some(
            layout
                .index_for_position(position)
                .unwrap_or_else(|at| at)
                .min(self.text.len()),
        )
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        let key = stroke.key.as_str();
        let m = stroke.modifiers;
        if self.marked.is_some() {
            return;
        }
        let mac = cx.platform_info().is_mac();
        if m.secondary(cx) && matches!(key, "z" | "y" | "a" | "c" | "x" | "v") {
            match key {
                "z" => self.undo(m.shift, window, cx),
                "y" if !cx.platform_info().is_mac() => self.undo(true, window, cx),
                "a" => {
                    self.anchor = 0;
                    self.select(self.text.len(), true, window, cx);
                }
                "c" | "x" => {
                    let range = self.selection();
                    if !range.is_empty() {
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            self.text[range].to_owned(),
                        ));
                        if key == "x" {
                            self.replace(None, "", window, cx);
                        }
                    }
                }
                "v" => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        self.paste_text(&text, window, cx);
                    }
                }
                _ => return,
            }
            cx.stop_propagation();
            return;
        }
        let words = if mac { m.alt } else { m.control };
        let line = mac && m.platform;
        let mut previous = self.text[..self.caret]
            .char_indices()
            .next_back()
            .map_or(0, |(ix, _)| ix);
        let mut next = self.text[self.caret..]
            .chars()
            .next()
            .map_or(self.caret, |c| self.caret + c.len_utf8());
        let selection = self.selection();
        if line {
            previous = line_start(&self.text, self.caret);
            next = line_end(&self.text, self.caret);
        } else if words {
            previous = word_left(&self.text, self.caret);
            next = word_right(&self.text, self.caret, !mac && key == "right");
        }
        let at = match key {
            "left" if !m.shift && !selection.is_empty() => selection.start,
            "right" if !m.shift && !selection.is_empty() => selection.end,
            "left" => previous,
            "right" => next,
            "home" => line_start(&self.text, self.caret),
            "end" => line_end(&self.text, self.caret),
            "up" if line => 0,
            "down" if line => self.text.len(),
            "up" | "down" => {
                let Some(layout) = &self.layout else { return };
                let Some(mut position) = layout.position_for_index(self.caret) else {
                    return;
                };
                let step = if key == "up" { -0.5 } else { 1.5 };
                position.y += layout.line_height() * step;
                self.index(position).unwrap_or(self.caret)
            }
            "backspace" | "delete" => {
                let range = if selection.is_empty() {
                    if key == "backspace" {
                        previous..self.caret
                    } else {
                        self.caret..next
                    }
                } else {
                    selection
                };
                self.replace(
                    Some(self.units(range.start)..self.units(range.end)),
                    "",
                    window,
                    cx,
                );
                cx.stop_propagation();
                return;
            }
            "enter" if m.shift => {
                self.replace(None, "\n", window, cx);
                cx.stop_propagation();
                return;
            }
            _ => return,
        };
        self.select(at, m.shift, window, cx);
        cx.stop_propagation();
    }
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |ix| ix + 1)
}

fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |ix| at + ix)
}

fn word_class(ch: char) -> u8 {
    if ch.is_whitespace() {
        0
    } else if ch.is_alphanumeric() || ch == '_' {
        1
    } else {
        2
    }
}

fn word_left(text: &str, at: usize) -> usize {
    let before = text[..at].trim_end_matches(char::is_whitespace);
    let Some(last) = before.chars().next_back() else {
        return 0;
    };
    before
        .trim_end_matches(|ch| word_class(ch) == word_class(last))
        .len()
}

fn word_right(text: &str, at: usize, skip_trailing_space: bool) -> usize {
    let tail = text[at..].trim_start_matches(char::is_whitespace);
    let Some(first) = tail.chars().next() else {
        return text.len();
    };
    let tail = tail.trim_start_matches(|ch| word_class(ch) == word_class(first));
    text.len()
        - if skip_trailing_space {
            tail.trim_start_matches(char::is_whitespace).len()
        } else {
            tail.len()
        }
}

fn click_selection(text: &str, at: usize, clicks: usize) -> Range<usize> {
    match clicks {
        3.. => line_start(text, at)..line_end(text, at),
        2 => {
            let Some(ch) = text[at..].chars().next() else {
                return at..at;
            };
            let class = word_class(ch);
            let start = text[..at]
                .trim_end_matches(|c| word_class(c) == class)
                .len();
            let end = text.len()
                - text[at..]
                    .trim_start_matches(|c| word_class(c) == class)
                    .len();
            start..end
        }
        _ => at..at,
    }
}

impl EntityInputHandler for Prompt {
    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text() {
            self.paste_text(&text, window, cx);
        }
    }
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.byte(range.start)..self.byte(range.end);
        *actual = Some(self.units(range.start)..self.units(range.end));
        Some(self.text[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let range = self.selection();
        Some(UTF16Selection {
            range: self.units(range.start)..self.units(range.end),
            reversed: self.caret < self.anchor,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.anchor = self.byte(range.start);
        self.select(self.byte(range.end), true, window, cx);
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.units(self.text.len()))
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked
            .as_ref()
            .map(|r| self.units(r.start)..self.units(r.end))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace_as(range, text, Change::Typing, window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let inserted = self.replace_as(range, text, Change::Composition, window, cx);
        if let Some(selected) = selected {
            let start = self.units(inserted.start);
            let end = self.units(inserted.end);
            self.anchor = self.byte((start + selected.start).min(end));
            self.select(self.byte((start + selected.end).min(end)), true, window, cx);
        }
        self.marked = (!inserted.is_empty()).then_some(inserted);
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.layout.as_ref()?;
        let start = layout.position_for_index(self.byte(range.start))?;
        let end = layout.position_for_index(self.byte(range.end))?;
        Some(Bounds::new(
            start,
            size((end.x - start.x).max(px(1.)), layout.line_height()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        self.index(position).map(|byte| self.units(byte))
    }
}

impl Render for Prompt {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        let accent = theme.colors.accent;
        let ring = components::focus_ring(theme);
        let empty = self.text.is_empty();
        let focused = self.focus.is_focused(window);
        let display_text = if empty {
            "Write a message".to_owned()
        } else {
            self.text.clone() + " "
        };
        let selected = self.selection();
        let highlights = if let Some(marked) = &self.marked {
            Some((
                marked.clone(),
                HighlightStyle {
                    underline: Some(UnderlineStyle {
                        color: Some(accent),
                        thickness: px(1.),
                        wavy: false,
                    }),
                    ..Default::default()
                },
            ))
        } else {
            (!selected.is_empty() && focused).then_some((
                selected,
                HighlightStyle {
                    background_color: Some(accent.opacity(0.24)),
                    ..Default::default()
                },
            ))
        };
        let display = StyledText::new(display_text).with_highlights(highlights);
        let layout = display.layout().clone();
        let entity = cx.entity();
        let caret = self.caret;
        let focus = self.focus.clone();
        let editor = canvas(
            |_, _, _| (),
            move |bounds, (), window, cx| {
                window.handle_input(&focus, ElementInputHandler::new(bounds, entity.clone()), cx);
                if focus.is_focused(window)
                    && let Some(at) = layout.position_for_index(caret)
                {
                    window.paint_quad(fill(
                        Bounds::new(at, size(px(1.), layout.line_height())),
                        accent,
                    ));
                }
                entity.update(cx, |prompt, _| prompt.layout = Some(layout));
            },
        );
        let accessible_text = self.text.clone();
        div()
            .id("message")
            .role(Role::MultilineTextInput)
            .aria_label("Message")
            .aria_value(self.text.clone())
            .aria_placeholder("Write a message")
            .aria_description("Enter sends. Shift Enter inserts a new line.")
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .w_full()
            .min_h(theme.space.prompt_min)
            .max_h(theme.space.prompt_height)
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p(theme.space.sm)
            .rounded(theme.space.radius)
            .border_1()
            .border_color(theme.colors.border.opacity(0.))
            .focus_visible(move |style| style.shadow(ring))
            .font_family(theme.font.sans.clone())
            .text_size(theme.font.body)
            .line_height(relative(theme.font.line))
            .text_color(if empty {
                theme.colors.muted
            } else {
                theme.colors.text
            })
            .on_key_down(cx.listener(Self::key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|prompt, event: &gpui::MouseDownEvent, window, cx| {
                    prompt.focus.focus(window, cx);
                    prompt.selecting = true;
                    if let Some(at) = prompt.index(event.position) {
                        if event.click_count == 1 {
                            prompt.select(at, event.modifiers.shift, window, cx);
                        } else {
                            let range = click_selection(&prompt.text, at, event.click_count);
                            prompt.anchor = range.start;
                            prompt.select(range.end, true, window, cx);
                        }
                    }
                }),
            )
            .on_mouse_move(
                cx.listener(|prompt, event: &gpui::MouseMoveEvent, window, cx| {
                    if prompt.selecting
                        && event.pressed_button == Some(MouseButton::Left)
                        && let Some(at) = prompt.index(event.position)
                    {
                        prompt.select(at, true, window, cx);
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|prompt, _, _, _| prompt.selecting = false),
            )
            .a11y_synthetic_children(move |builder| {
                fn empty_like<T: Default>(_: &T) -> T {
                    T::default()
                }
                for (line, value) in accessible_text.split_inclusive('\n').enumerate() {
                    let id = builder.synthetic_node_id(line);
                    let mut run = empty_like(builder.parent_node());
                    run.set_role(Role::TextRun);
                    run.set_character_lengths(
                        value
                            .chars()
                            .map(|c| c.len_utf8() as u8)
                            .collect::<Vec<_>>(),
                    );
                    run.set_value(value);
                    builder.push_child(id, run);
                }
            })
            .child(
                div()
                    .relative()
                    .w_full()
                    .child(display)
                    .child(editor.absolute().top_0().left_0().size_full()),
            )
            .when(self.paste_rejected, |field| {
                field.child(
                    components::text(
                        theme,
                        components::Tone::Error,
                        "Paste exceeds the 256 KB message limit.",
                    )
                    .id("paste-limit")
                    .role(Role::Alert)
                    .aria_label("Paste exceeds the 256 KB message limit."),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_and_click_ranges_keep_unicode_and_line_boundaries() {
        let text = "🪷 hello_world next\nlast";
        let word = "🪷 ".len();
        assert_eq!(word_right(text, word, false), "🪷 hello_world".len());
        assert_eq!(word_right(text, word, true), "🪷 hello_world ".len());
        assert_eq!(word_left(text, "🪷 hello_world ".len()), word);
        assert_eq!(&text[click_selection(text, word + 2, 2)], "hello_world");
        assert_eq!(
            &text[click_selection(text, word + 2, 3)],
            "🪷 hello_world next"
        );
    }

    #[gpui::test]
    async fn navigation_uses_platform_word_and_line_keys(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| cx.set_global(Theme::new(crate::theme::Mode::Light)));
        let window = cx
            .update(|cx| cx.open_window(Default::default(), |_, cx| cx.new(Prompt::new)))
            .await
            .unwrap();
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        let prompt = window.root(&mut cx).unwrap();
        cx.update(|window, cx| {
            prompt.update(cx, |prompt, cx| {
                let mac = cx.platform_info().is_mac();
                let key =
                    |prompt: &mut Prompt, name, window: &mut Window, cx: &mut Context<Prompt>| {
                        prompt.key(
                            &KeyDownEvent {
                                keystroke: gpui::Keystroke::parse(name).unwrap(),
                                is_held: false,
                                prefer_character_input: false,
                            },
                            window,
                            cx,
                        );
                    };
                prompt.replace(None, "one two\nthree four", window, cx);
                key(
                    prompt,
                    if mac { "alt-left" } else { "ctrl-left" },
                    window,
                    cx,
                );
                assert_eq!(&prompt.text[prompt.caret..], "four");
                key(
                    prompt,
                    if mac { "alt-right" } else { "ctrl-right" },
                    window,
                    cx,
                );
                assert_eq!(prompt.caret, prompt.text.len());
                key(
                    prompt,
                    if mac {
                        "alt-backspace"
                    } else {
                        "ctrl-backspace"
                    },
                    window,
                    cx,
                );
                assert_eq!(prompt.text, "one two\nthree ");
                if mac {
                    key(prompt, "cmd-left", window, cx);
                    assert_eq!(&prompt.text[prompt.caret..], "three ");
                    key(prompt, "cmd-right", window, cx);
                    assert_eq!(prompt.caret, prompt.text.len());
                    key(prompt, "cmd-backspace", window, cx);
                    assert_eq!(prompt.text, "one two\n");
                    key(prompt, "cmd-up", window, cx);
                    assert_eq!(prompt.caret, 0);
                    key(prompt, "cmd-down", window, cx);
                    assert_eq!(prompt.caret, prompt.text.len());
                }
            })
        });
    }

    #[gpui::test]
    async fn composing_and_undoing_preserves_unicode_and_lines(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| cx.set_global(Theme::new(crate::theme::Mode::Light)));
        let window = cx
            .update(|cx| cx.open_window(Default::default(), |_, cx| cx.new(Prompt::new)))
            .await
            .unwrap();
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        let prompt = window.root(&mut cx).unwrap();
        cx.update(|window, cx| {
            prompt.update(cx, |prompt, cx| {
                prompt.replace_text_in_range(None, "🪷\n", window, cx);
                prompt.replace_and_mark_text_in_range(None, "ni", None, window, cx);
                assert!(!prompt.ready());
                prompt.replace_and_mark_text_in_range(None, "你", Some(1..1), window, cx);
                assert_eq!(prompt.marked_text_range(window, cx), Some(3..4));
                prompt.replace_text_in_range(None, "你好", window, cx);
                assert_eq!(prompt.text, "🪷\n你好");
                assert!(prompt.ready());
                prompt.undo(false, window, cx);
                assert_eq!(prompt.text, "🪷\n");
                prompt.undo(true, window, cx);
                assert_eq!(prompt.text, "🪷\n你好");
                for ch in ["a", "b", "c"] {
                    prompt.replace_text_in_range(None, ch, window, cx);
                }
                prompt.undo(false, window, cx);
                assert_eq!(prompt.text, "🪷\n你好");
                prompt.paste_text(&"é".repeat(PASTE_LIMIT / 2 + 1), window, cx);
                assert!(prompt.paste_rejected);
                assert_eq!(prompt.text, "🪷\n你好");
            })
        });
    }
}
