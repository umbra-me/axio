use super::{ToolCardView, ToolRowView};
use crate::theme::{Mode, Theme};
use crate::tools::{ToolCard, tests::recorded, tool_rows};
use axio_core::message::Block;
use gpui::{
    KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, TestAppContext, VisualTestContext, point, px,
};
use serde_json::{Value, json};
use std::path::Path;

fn tree(cx: &mut VisualTestContext) -> Value {
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap()
    })
}

fn aria<'a>(tree: &'a Value, label: &str) -> Option<&'a Value> {
    tree["nodes"]
        .as_object()
        .unwrap()
        .values()
        .map(|node| &node["aria"])
        .find(|aria| aria["label"].as_str().is_some_and(|s| s.starts_with(label)))
}

fn press(cx: &mut VisualTestContext, key: &str) {
    let keystroke =
        cx.update(|_, cx| Keystroke::parse_with_os(key, cx.platform_info().os).unwrap());
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(KeyUpEvent { keystroke });
}

#[gpui::test]
fn the_card_exposes_its_label_and_toggles_with_enter_and_space(cx: &mut TestAppContext) {
    let rows = tool_rows(&recorded("small.jsonl"), Path::new("/work"), false);
    let card = rows[0].cards()[0].clone();
    cx.update(|cx| cx.set_global(Theme::new(Mode::Light)));
    let window = cx.add_window(|_, cx| ToolCardView::new(card, cx));
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.simulate_accessibility_activation();

    let label = "Bash cargo test -p parser, failed";
    let closed = tree(&mut cx);
    let toggle = aria(&closed, label).unwrap();
    assert_eq!(toggle["role"], "Button");
    assert_eq!(toggle["expanded"], false);
    assert!(aria(&closed, "Output\n").is_none());

    cx.update(|window, cx| window.focus_next(cx));
    let focused = tree(&mut cx);
    let focus = focused["gpui_focus"].as_str().unwrap();
    assert_eq!(focused["nodes"][focus]["aria"], *toggle);
    press(&mut cx, "enter");
    let open = tree(&mut cx);
    assert_eq!(aria(&open, label).unwrap()["expanded"], true);
    let output = aria(&open, "Output\n").unwrap()["label"].as_str().unwrap();
    assert!(output.ends_with("line 8"));
    assert!(aria(&open, "Show 2 more lines").is_some());

    press(&mut cx, "space");
    let closed = tree(&mut cx);
    assert_eq!(aria(&closed, label).unwrap()["expanded"], false);
    assert!(aria(&closed, "Output\n").is_none());
}

#[gpui::test]
fn expanding_a_read_group_exposes_each_cards_label(cx: &mut TestAppContext) {
    let row = tool_rows(&recorded("tool-cards.jsonl"), Path::new("/work"), false).remove(0);
    cx.update(|cx| cx.set_global(Theme::new(Mode::Dark)));
    let window = cx.add_window(|_, cx| ToolRowView::new(row, cx));
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.simulate_accessibility_activation();

    let group = "Read 1 file, searched 2 times, done";
    let closed = tree(&mut cx);
    assert_eq!(aria(&closed, group).unwrap()["expanded"], false);
    assert!(aria(&closed, "Read diagram.png").is_none());

    cx.update(|window, cx| window.focus_next(cx));
    tree(&mut cx);
    press(&mut cx, "enter");
    let open = tree(&mut cx);
    assert_eq!(aria(&open, group).unwrap()["expanded"], true);
    for label in [
        "Read diagram.png, done",
        "Grep main in src, done",
        "Glob *.rs, done",
    ] {
        let child = aria(&open, label).unwrap();
        assert_eq!(child["role"], "Button");
        assert_eq!(child["expanded"], false);
    }
}

#[gpui::test]
fn a_large_write_exposes_only_its_visible_input_and_restores_focus_on_click(
    cx: &mut TestAppContext,
) {
    let content: String = (1..=20_000).map(|n| format!("write line {n}\n")).collect();
    let card = ToolCard::from_call(
        &Block::ToolCall {
            id: "write".into(),
            name: "Write".into(),
            input: json!({"file_path": "sample.txt", "content": content}),
        },
        Path::new("/work"),
    )
    .unwrap();
    cx.update(|cx| cx.set_global(Theme::new(Mode::Light)));
    let window = cx.add_window(|_, cx| ToolCardView::new(card, cx));
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.simulate_accessibility_activation();
    tree(&mut cx);
    cx.update(|window, cx| window.focus_next(cx));
    tree(&mut cx);
    press(&mut cx, "enter");
    let open = tree(&mut cx);
    let input = aria(&open, "Input\n").unwrap()["label"].as_str().unwrap();
    assert_eq!(input.lines().count(), 9);
    assert!(!input.contains("write line 20000"));
    assert!(aria(&open, "Show more input").is_some());

    cx.update(|window, cx| window.focus_next(cx));
    let preview_focused = tree(&mut cx);
    let focus = preview_focused["gpui_focus"].as_str().unwrap();
    assert_eq!(
        preview_focused["nodes"][focus]["aria"]["label"],
        "Show more input"
    );
    press(&mut cx, "space");
    let more = tree(&mut cx);
    let input = aria(&more, "Input\n").unwrap()["label"].as_str().unwrap();
    assert!(input.lines().count() > 9);
    assert!(!input.contains("write line 20000"));

    cx.simulate_click(point(px(12.), px(12.)), Modifiers::default());
    let closed = tree(&mut cx);
    let focus = closed["gpui_focus"].as_str().unwrap();
    let header = &closed["nodes"][focus]["aria"];
    assert_eq!(header["label"], "Write sample.txt, running");
    assert_eq!(header["expanded"], false);
    assert!(aria(&closed, "Input\n").is_none());
}

#[cfg(debug_assertions)]
#[gpui::test]
fn header_height_follows_card_density(cx: &mut TestAppContext) {
    let rows = tool_rows(&recorded("small.jsonl"), Path::new("/work"), false);
    let card = rows[0].cards()[0].clone();
    cx.update(|cx| cx.set_global(Theme::new(Mode::Light)));
    let window = cx.add_window(|_, cx| ToolCardView::new(card, cx));
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    let view = window.root(&mut cx).unwrap();
    cx.simulate_accessibility_activation();
    tree(&mut cx);
    assert_eq!(
        cx.debug_bounds("tool-disclosure").unwrap().size.height,
        px(30.)
    );
    view.update(&mut cx, |view, cx| view.set_compact(true, cx));
    tree(&mut cx);
    assert_eq!(
        cx.debug_bounds("tool-disclosure").unwrap().size.height,
        px(26.)
    );
}
