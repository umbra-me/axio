//! The first components: text, a button, a list row and a panel. Each takes
//! its look from the [`Theme`]; screens put them together and style nothing
//! themselves.

use crate::{markdown, theme::Theme};
use gpui::{
    App, BoxShadow, ClickEvent, Div, ElementId, FontStyle, FontWeight, HighlightStyle, Role,
    SharedString, Stateful, StyledText, Window, div, prelude::*, px, relative,
};

/// What a piece of text is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Ordinary reading text.
    Body,
    /// A heading.
    Title,
    /// Secondary: labels, counts, notes.
    Muted,
    /// Program text: commands, paths, output.
    Code,
    /// Something went wrong.
    Error,
}

/// Text in one of the theme's tones. It wraps to its container.
pub fn text(theme: &Theme, tone: Tone, content: impl Into<SharedString>) -> Div {
    text_container(theme, tone).child(content.into())
}

fn text_container(theme: &Theme, tone: Tone) -> Div {
    let (font, size, color, weight) = match tone {
        Tone::Body => (&theme.font.sans, theme.font.body, theme.colors.text, None),
        Tone::Title => (
            &theme.font.sans,
            theme.font.title,
            theme.colors.text,
            Some(FontWeight::SEMIBOLD),
        ),
        Tone::Muted => (&theme.font.sans, theme.font.small, theme.colors.muted, None),
        Tone::Code => (&theme.font.mono, theme.font.small, theme.colors.muted, None),
        Tone::Error => (&theme.font.mono, theme.font.small, theme.colors.error, None),
    };
    div()
        .font_family(font.clone())
        .text_size(size)
        .line_height(relative(theme.font.line))
        .text_color(color)
        .when_some(weight, |el, w| el.font_weight(w))
}

/// A button with a text label, which is also its name for screen readers.
pub fn button(
    theme: &Theme,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let label = label.into();
    let hover = theme.colors.hover;
    let ring = focus_ring(theme);
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .flex_shrink_0()
        .min_h(theme.space.control)
        .px(theme.space.md)
        .py(theme.space.xs)
        .rounded(theme.space.radius)
        .border_1()
        .border_color(theme.colors.border)
        .bg(theme.colors.raised)
        .hover(move |style| style.bg(hover))
        .active(move |style| style.bg(hover))
        .tab_index(0)
        .focus_visible(move |style| style.shadow(ring))
        .cursor_pointer()
        .font_family(theme.font.sans.clone())
        .text_size(theme.font.small)
        .text_color(theme.colors.text)
        .on_click(on_click)
        .child(label)
}

pub(crate) fn focus_ring(theme: &Theme) -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(px(0.), px(0.), theme.colors.accent).spread_radius(px(4.)),
        BoxShadow::new(px(0.), px(0.), theme.colors.background).spread_radius(px(2.)),
    ]
}

/// A row of a list: a short leading label in the gutter, then the body,
/// which takes the rest of the width.
pub fn list_row(theme: &Theme, leading: impl Into<SharedString>, body: impl IntoElement) -> Div {
    div()
        .w_full()
        .flex()
        .flex_row()
        .gap(theme.space.md)
        .px(theme.space.xl)
        .py(theme.space.sm)
        .child(
            div()
                .w(theme.space.gutter)
                .flex_shrink_0()
                .font_family(theme.font.sans.clone())
                .text_size(theme.font.small)
                .line_height(relative(theme.font.line))
                .text_color(theme.colors.muted)
                .child(leading.into()),
        )
        .child(div().flex_1().min_w(px(0.)).child(body))
}

/// A raised area that groups what is inside it.
pub fn panel(theme: &Theme) -> Div {
    div()
        .p(theme.space.md)
        .rounded(theme.space.radius)
        .border_1()
        .border_color(theme.colors.border)
        .bg(theme.colors.surface)
}

pub(crate) fn composer(theme: &Theme, draft: impl IntoElement, actions: impl IntoElement) -> Div {
    div()
        .flex()
        .justify_center()
        .px(theme.space.xl)
        .pb(theme.space.lg)
        .child(
            panel(theme)
                .w_full()
                .max_w(theme.space.composer_width)
                .flex()
                .flex_col()
                .gap(theme.space.xs)
                .bg(theme.colors.surface.opacity(0.94))
                .rounded(theme.space.composer_radius)
                .child(draft)
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .items_center()
                        .min_h(theme.space.xl)
                        .child(actions),
                ),
        )
}

pub(crate) fn dialog_backdrop(theme: &Theme) -> Div {
    div()
        .absolute()
        .inset_0()
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .p(theme.space.xl)
        .bg(theme.colors.background.opacity(0.78))
}

pub(crate) fn dialog(theme: &Theme) -> Stateful<Div> {
    panel(theme)
        .id("tool-permission")
        .role(Role::AlertDialog)
        .tab_group()
        .w_full()
        .max_w(theme.space.dialog_width)
        .max_h(relative(0.9))
        .overflow_y_scroll()
        .p(theme.space.lg)
        .gap(theme.space.md)
        .flex()
        .flex_col()
        .shadow_lg()
}

pub(crate) fn working_line(theme: &Theme, label: String) -> Div {
    list_row(
        theme,
        "",
        div()
            .id("turn-status")
            .role(Role::Status)
            .aria_label(label.clone())
            .flex()
            .items_center()
            .gap(theme.space.sm)
            .child(
                div()
                    .size(theme.space.xs)
                    .rounded_full()
                    .bg(theme.colors.accent),
            )
            .child(text(theme, Tone::Muted, label)),
    )
}

pub(crate) fn send_button(
    theme: &Theme,
    ready: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let ring = focus_ring(theme);
    div()
        .id("send")
        .role(Role::Button)
        .aria_label("Send")
        .tab_index(0)
        .size(theme.space.send_size)
        .rounded_full()
        .border_1()
        .border_color(theme.colors.text.opacity(0.))
        .focus_visible(move |style| style.shadow(ring))
        .bg(theme.colors.text.opacity(if ready { 1. } else { 0.30 }))
        .text_color(theme.colors.background)
        .flex()
        .items_center()
        .justify_center()
        .when(ready, |button| {
            button
                .cursor_pointer()
                .aria_keyshortcuts("Enter")
                .on_click(on_click)
        })
        .when(!ready, |button| button.aria_description("Nothing to send"))
        .child("↑")
}

pub(crate) fn assistant_markdown(theme: &Theme, content: &str) -> Div {
    div().flex().flex_col().gap(theme.space.sm).children(
        markdown::blocks(content)
            .into_iter()
            .enumerate()
            .map(|(ix, block)| match block {
                markdown::Block::Code(code) => div().child(
                    panel(theme)
                        .id(("code", ix))
                        .role(Role::Code)
                        .aria_label(code.to_owned())
                        .bg(theme.colors.raised)
                        .child(text(
                            theme,
                            Tone::Code,
                            code.trim_end_matches('\n').to_owned(),
                        )),
                ),
                markdown::Block::Heading(level, value) => div().child(
                    prose(theme, Tone::Title, value)
                        .id(("heading", ix))
                        .role(Role::Heading)
                        .aria_level(level)
                        .aria_label(value.to_owned()),
                ),
                markdown::Block::Paragraph(value) => div().child(
                    prose(theme, Tone::Body, value)
                        .id(("paragraph", ix))
                        .role(Role::Paragraph)
                        .aria_label(value.to_owned()),
                ),
                markdown::Block::Quote(value) => prose(theme, Tone::Muted, value)
                    .pl(theme.space.md)
                    .border_l_1()
                    .border_color(theme.colors.border),
                markdown::Block::List(indent, marker, value) => div().child(
                    div()
                        .id(("list-item", ix))
                        .role(Role::ListItem)
                        .aria_label(format!("{marker} {value}"))
                        .pl(theme.space.sm * indent.min(12) as f32)
                        .flex()
                        .gap(theme.space.sm)
                        .child(text(theme, Tone::Muted, marker.to_owned()).flex_shrink_0())
                        .child(prose(theme, Tone::Body, value).min_w(px(0.))),
                ),
            }),
    )
}

fn prose(theme: &Theme, tone: Tone, source: &str) -> Div {
    let mut value = String::with_capacity(source.len());
    let mut highlights = Vec::new();
    let mut fonts = Vec::new();
    for (part, style) in markdown::spans(source) {
        let from = value.len();
        value.push_str(part);
        let range = from..value.len();
        let mut highlight = HighlightStyle::default();
        match style {
            markdown::Style::Plain => continue,
            markdown::Style::Strong => highlight.font_weight = Some(FontWeight::SEMIBOLD),
            markdown::Style::Emphasis => highlight.font_style = Some(FontStyle::Italic),
            markdown::Style::Link => highlight.color = Some(theme.colors.accent),
            markdown::Style::Code => {
                highlight.background_color = Some(theme.colors.raised);
                fonts.push((range.clone(), theme.font.mono.clone()));
            }
        }
        highlights.push((range, highlight));
    }
    let mut text = StyledText::new(value).with_highlights(highlights);
    if !fonts.is_empty() {
        text = text.with_font_family_overrides(fonts);
    }
    text_container(theme, tone).child(text)
}
