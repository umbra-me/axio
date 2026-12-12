//! One saved session and its live turn.

use crate::bench::{self, Bench, Phase};
use crate::components::{self, Tone};
use crate::prompt::Prompt;
use crate::theme::{Mode, Theme};
use crate::transcript::{Item, Transcript};
use crate::turn::{PermissionRequest, Running, Update, Worker};
use axio_core::front_end::{Event, FrontEnd, SavedSession, Session, SessionInfo};
use axio_core::text;
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Entity, FocusHandle, KeyDownEvent, ListAlignment,
    ListState, MouseButton, SharedString, TitlebarOptions, Window, WindowBounds, WindowOptions,
    div, list, prelude::*, px, size,
};
use std::{
    future::{Future, poll_fn},
    path::PathBuf,
    pin::Pin,
    sync::mpsc,
    task::Poll,
    time::{Duration, Instant},
};

const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);
const PERMISSION_INPUT_DELAY: Duration = Duration::from_millis(400);
const PERMISSION_PREVIEW: usize = 64 * 1024;

/// Where a window's session is in loading.
enum State {
    Loading,
    Ready,
    Failed(String),
}

pub struct SessionView {
    transcript: Transcript,
    list: ListState,
    state: State,
    /// What the theme button chose; `None` follows the system.
    chosen: Option<Mode>,
    bench: Option<Bench>,
    session_info: Option<SessionInfo>,
    saved: Option<SavedSession>,
    prompt: Entity<Prompt>,
    worker: Option<Worker>,
    running: Option<Running>,
    permission: Option<PermissionDialog>,
    pending_permission: Option<PermissionRequest>,
    dialog_focus: FocusHandle,
    close_when_done: bool,
    started: Option<Instant>,
    elapsed: u64,
    activity: &'static str,
}

struct PermissionDialog {
    request: PermissionRequest,
    choices: Vec<FocusHandle>,
    previous_focus: Option<FocusHandle>,
    ready_at: Instant,
    expanded: bool,
}

impl SessionView {
    pub fn new(
        path: PathBuf,
        home: PathBuf,
        chosen: Option<Mode>,
        bench: Option<Bench>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SessionView {
        // Reading a long session takes a while; the window opens first.
        let loading_home = home.clone();
        let load = cx.background_executor().spawn(async move {
            let mut saved = Session::directory(&loading_home, &path)?;
            let history = saved.history()?;
            let transcript = Transcript::from_history(&history, &saved.info().cwd);
            Ok((transcript, saved))
        });
        cx.spawn(async move |view, cx| {
            let loaded = load.await;
            view.update(cx, |view, cx| match loaded {
                Ok((transcript, saved)) => {
                    view.session_info = Some(saved.info().clone());
                    view.saved = Some(saved);
                    view.show(Ok(transcript), cx);
                }
                Err(error) => view.show(Err(error), cx),
            })
            .ok();
        })
        .detach();
        cx.observe_window_appearance(window, |view, window, cx| {
            if view.chosen.is_none() {
                cx.set_global(Theme::new(Mode::of(window.appearance())));
                cx.notify();
            }
        })
        .detach();
        let dialog_focus = cx.focus_handle();
        cx.on_focus_out(&dialog_focus, window, |view, _, window, cx| {
            view.close_permission(None, window, cx);
        })
        .detach();
        cx.observe_window_activation(window, |view, window, cx| {
            if !window.is_window_active() {
                view.close_permission(None, window, cx);
            } else if let Some(request) = view.pending_permission.take() {
                view.show_permission(request, window, cx);
            }
        })
        .detach();
        window.on_window_should_close(cx, {
            let view = cx.weak_entity();
            move |window, cx| {
                view.update(cx, |view, cx| view.close_window(window, cx))
                    .unwrap_or(true)
            }
        });
        cx.on_app_quit(|view, cx| {
            let ending = view.shutdown(cx);
            async move {
                if let Some(ending) = ending {
                    ending.await;
                }
            }
        })
        .detach();
        let prompt = cx.new(Prompt::new);
        cx.observe(&prompt, |_, _, cx| cx.notify()).detach();
        SessionView {
            transcript: Transcript::default(),
            list: ListState::new(0, ListAlignment::Top, px(800.)),
            state: State::Loading,
            chosen,
            bench,
            session_info: None,
            saved: None,
            prompt,
            worker: None,
            running: None,
            permission: None,
            pending_permission: None,
            dialog_focus,
            close_when_done: false,
            started: None,
            elapsed: 0,
            activity: "Working",
        }
    }

    fn show(&mut self, loaded: Result<Transcript, String>, cx: &mut Context<Self>) {
        match loaded {
            Ok(transcript) => {
                self.list.reset(transcript.items.len());
                self.transcript = transcript;
                self.state = State::Ready;
            }
            Err(e) => self.state = State::Failed(e),
        }
        cx.notify();
    }

    fn toggle_mode(&mut self, cx: &mut Context<Self>) {
        if self.permission.is_some() {
            return;
        }
        let mode = Theme::get(cx).mode.other();
        self.chosen = Some(mode);
        cx.set_global(Theme::new(mode));
        cx.notify();
    }

    fn header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx);
        let title = self
            .transcript
            .first_prompt()
            .map_or("Saved session".to_string(), |p| text::clip(p, 90));
        let facts = match &self.state {
            State::Loading => "opening…".to_string(),
            State::Failed(_) => "could not be read".to_string(),
            State::Ready => self.session_info.as_ref().map_or_else(
                || "Saved transcript".into(),
                |info| text::clean(&info.cwd.display().to_string()),
            ),
        };
        let label = match theme.mode {
            Mode::Light => "Dark",
            Mode::Dark => "Light",
        };
        let toggle = components::button(
            theme,
            "theme",
            label,
            cx.listener(|view, _: &ClickEvent, _, cx| view.toggle_mode(cx)),
        );
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(theme.space.md)
            .px(theme.space.xl)
            .py(theme.space.md)
            .border_b_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(components::text(theme, Tone::Title, title).truncate())
                    .child(components::text(theme, Tone::Muted, facts).truncate()),
            )
            .child(toggle)
            .into_any_element()
    }

    fn row(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx);
        let Some(item) = self.transcript.items.get(ix) else {
            return div().into_any_element();
        };
        let row = |leading: &'static str, body: AnyElement| {
            components::list_row(theme, leading, body)
                .id(("message-row", ix))
                .into_any_element()
        };
        match item {
            Item::Prompt(prompt) => row(
                "You",
                components::panel(theme)
                    .bg(theme.colors.raised)
                    .child(components::text(theme, Tone::Body, prompt.clone()))
                    .into_any_element(),
            ),
            Item::Reply(reply) => row(
                "axio",
                components::assistant_markdown(theme, reply.trim()).into_any_element(),
            ),
            Item::Thinking(thought) => row(
                "Thinking",
                components::text(theme, Tone::Muted, thought.clone()).into_any_element(),
            ),
            Item::Tool { title, detail } => row(
                "",
                div()
                    .flex()
                    .flex_row()
                    .gap(theme.space.sm)
                    .child(components::text(theme, Tone::Body, title.clone()).flex_shrink_0())
                    .child(
                        components::text(theme, Tone::Code, detail.clone())
                            .min_w(px(0.))
                            .truncate(),
                    )
                    .into_any_element(),
            ),
            Item::Output {
                preview,
                more,
                error,
            } => {
                let tone = if *error { Tone::Error } else { Tone::Code };
                let more = match more {
                    0 => None,
                    1 => Some("1 more line".to_string()),
                    n => Some(format!("{n} more lines")),
                };
                row(
                    "",
                    div()
                        .flex()
                        .flex_col()
                        .child(components::text(theme, tone, preview.clone()))
                        .when_some(more, |el, more| {
                            el.child(components::text(theme, Tone::Muted, more))
                        })
                        .into_any_element(),
                )
            }
            Item::Image => row(
                "",
                components::text(theme, Tone::Muted, "an image").into_any_element(),
            ),
            Item::Stopped => row(
                "",
                components::text(theme, Tone::Muted, "Stopped by the user.").into_any_element(),
            ),
            Item::Compacted => row(
                "",
                components::text(
                    theme,
                    Tone::Muted,
                    "The conversation was compacted here: the agent went on from a summary of everything above.",
                )
                .into_any_element(),
            ),
            Item::Notice { text, error } => row(
                "",
                components::text(
                    theme,
                    if *error { Tone::Error } else { Tone::Muted },
                    text.clone(),
                )
                .into_any_element(),
            ),
        }
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.prompt.read(cx).ready() {
            return;
        }
        let prompt = self.prompt.read(cx).text.clone();
        if self.send_prompt(prompt, window, cx) {
            self.prompt
                .update(cx, |prompt, cx| prompt.clear(window, cx));
            self.prompt.read(cx).focus.clone().focus(window, cx);
        }
    }

    fn send_prompt(&mut self, prompt: String, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.state, State::Ready)
            || self.running.is_some()
            || self.permission.is_some()
        {
            return false;
        }
        if self.worker.is_none() {
            let Some(saved) = self.saved.take() else {
                return false;
            };
            match Worker::spawn(saved) {
                Ok(worker) => self.worker = Some(worker),
                Err(error) => {
                    self.notice(error, cx);
                    return false;
                }
            }
        }
        let running = match self.worker.as_ref().unwrap().send(prompt.clone()) {
            Ok(running) => running,
            Err(error) => {
                self.worker = None;
                self.notice(error, cx);
                return false;
            }
        };
        let before = self.transcript.items.len();
        self.transcript.push(Item::Prompt(text::clean(&prompt)));
        self.list.splice(before..before, 1);
        self.list.scroll_to_end();
        let wake = running.wake.clone();
        self.running = Some(running);
        self.started = Some(Instant::now());
        self.elapsed = 0;
        self.activity = "Working";
        window.set_window_title("axio · Working");
        let background = cx.background_executor().clone();
        cx.spawn_in(window, async move |view, cx| {
            let mut tick = background.timer(Duration::from_secs(1));
            poll_fn(|task| {
                wake.register(task.waker());
                if Pin::new(&mut tick).poll(task).is_ready() {
                    tick = background.timer(Duration::from_secs(1));
                    task.waker().wake_by_ref();
                }
                let running = cx
                    .update(|window, cx| {
                        view.update(cx, |view, cx| view.receive(window, cx))
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if running {
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            })
            .await;
        })
        .detach();
        cx.notify();
        true
    }

    fn notice(&mut self, text: String, cx: &mut Context<Self>) {
        let before = self.transcript.items.len();
        self.transcript.push(Item::Notice { text, error: true });
        self.list.splice(before..before, 1);
        self.list.scroll_to_end();
        cx.notify();
    }

    fn receive(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.running.is_none() {
            return false;
        }
        let before = self.transcript.items.len();
        let follow = self.list.is_scrolled_to_end().unwrap_or(true);
        let mut changed = false;
        let mut done = false;
        let elapsed = self.started.map_or(0, |at| at.elapsed().as_secs());
        let tick = elapsed != self.elapsed;
        self.elapsed = elapsed;
        // A burst of tokens only invalidates the affected rows once per poll.
        for n in 0..1024 {
            let update = self.running.as_ref().unwrap().updates.try_recv();
            match update {
                Ok(Update::Row(item)) => {
                    if matches!(item, Item::Reply(_))
                        && let Some(Phase::Capture { streamed, .. }) =
                            self.bench.as_mut().map(|bench| &mut bench.phase)
                        && !*streamed
                    {
                        *streamed = true;
                        window.on_next_frame(|_, _| bench::mark("capture-stream"));
                    }
                    self.activity = match &item {
                        Item::Thinking(_) => "Thinking",
                        Item::Reply(_) => "Writing",
                        Item::Tool { .. } => "Running a tool",
                        Item::Output { .. } => "Working",
                        _ => self.activity,
                    };
                    self.transcript.push(item);
                    changed = true;
                }
                Ok(Update::Permission(request)) => self.show_permission(request, window, cx),
                Ok(Update::Done(result)) => {
                    if let Err(error) = result {
                        self.activity = if error == axio_core::front_end::ABORTED {
                            "Stopped"
                        } else {
                            "Failed"
                        };
                    }
                    done = true;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.transcript.push(Item::Notice {
                        text: "The turn worker closed before the reply finished.".into(),
                        error: true,
                    });
                    self.worker = None;
                    changed = true;
                    done = true;
                    break;
                }
            }
            if n == 1023 {
                self.running.as_ref().unwrap().wake.wake();
            }
        }
        if changed {
            let from = before.saturating_sub(1);
            self.list
                .splice(from..before, self.transcript.items.len() - from);
            if follow {
                self.list.scroll_to_end();
            }
        }
        if done {
            self.close_permission(None, window, cx);
            self.running = None;
            self.started = None;
            let title = match self.transcript.items.last() {
                Some(Item::Notice { error: true, .. }) => "axio · Failed",
                Some(Item::Stopped) => "axio · Stopped",
                _ => "axio · Done",
            };
            window.set_window_title(title);
        }
        if changed || done || tick {
            cx.notify();
        }
        !done
    }

    fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(running) = &self.running {
            if running.stopping() {
                self.close_permission(None, window, cx);
                if let Some(ending) = self.shutdown(cx) {
                    ending.detach();
                }
                self.notice(
                    "Force stopped. This window's worker has been detached.".into(),
                    cx,
                );
                window.set_window_title("axio · Stopped");
                return;
            }
            running.stop();
            self.activity = "Stopping";
            self.close_permission(None, window, cx);
            if let Some(request) = self.pending_permission.take() {
                request.reply(None);
            }
            window.set_window_title("axio · Stopping");
            cx.notify();
        }
    }

    fn shutdown(&mut self, cx: &Context<Self>) -> Option<gpui::Task<()>> {
        self.running.take();
        self.pending_permission.take();
        self.permission.take();
        let ended = self.worker.take()?.end();
        Some(cx.background_executor().spawn(async move {
            let _ = ended.recv_timeout(SHUTDOWN_WAIT);
        }))
    }

    fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.close_when_done {
            return false;
        }
        self.close_permission(None, window, cx);
        let Some(ending) = self.shutdown(cx) else {
            return true;
        };
        self.close_when_done = true;
        cx.spawn_in(window, async move |_, cx| {
            ending.await;
            let _ = cx.update(|window, _| window.remove_window());
        })
        .detach();
        cx.notify();
        false
    }

    fn show_permission(
        &mut self,
        request: PermissionRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.close_when_done
            || self.running.as_ref().is_some_and(Running::stopping)
            || self.permission.is_some()
            || self.pending_permission.is_some()
        {
            request.reply(None);
            return;
        }
        window.set_window_title("axio · Needs you");
        if !window.is_window_active() {
            self.pending_permission = Some(request);
            cx.notify();
            return;
        }
        let additional = 1 + usize::from(
            request
                .detail
                .as_ref()
                .is_some_and(|detail| detail.len() > PERMISSION_PREVIEW),
        );
        let choices: Vec<_> = (0..request.options.len() + additional)
            .map(|_| cx.focus_handle().tab_stop(true))
            .collect();
        if let Some(deny) = choices.last() {
            let previous_focus = window.focused(cx);
            deny.focus(window, cx);
            self.permission = Some(PermissionDialog {
                request,
                choices,
                previous_focus,
                ready_at: cx.background_executor().now() + PERMISSION_INPUT_DELAY,
                expanded: false,
            });
            if let Some(Phase::Capture { asked, .. }) =
                self.bench.as_mut().map(|bench| &mut bench.phase)
                && !*asked
            {
                *asked = true;
                window.on_next_frame(|_, _| bench::mark("capture-permission"));
            }
            window.set_window_title("axio · Needs you");
            cx.notify();
        }
    }

    fn close_permission(
        &mut self,
        answer: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if answer.is_some() && !self.permission_input_ready(cx) {
            return;
        }
        if let Some(dialog) = self.permission.take() {
            let answer = answer.filter(|_| {
                window.is_window_active()
                    && !self.close_when_done
                    && cx.background_executor().now() >= dialog.ready_at
            });
            dialog.request.reply(answer);
            if let Some(focus) = dialog.previous_focus {
                focus.focus(window, cx);
            }
            window.set_window_title("axio · Working");
            cx.notify();
        }
    }

    fn permission_input_ready(&self, cx: &App) -> bool {
        self.permission
            .as_ref()
            .is_some_and(|dialog| cx.background_executor().now() >= dialog.ready_at)
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.permission.is_some() && !self.permission_input_ready(cx) {
            cx.stop_propagation();
            return;
        }
        let stroke = &event.keystroke;
        match stroke.key.as_str() {
            "q" if stroke.modifiers.secondary(cx) => {
                if self.close_window(window, cx) {
                    window.remove_window();
                }
            }
            "escape" if self.permission.is_some() => self.close_permission(None, window, cx),
            "." if stroke.modifiers.secondary(cx) && self.permission.is_some() => {
                self.close_permission(None, window, cx);
            }
            "." if stroke.modifiers.secondary(cx) && self.running.is_some() => {
                self.stop(window, cx)
            }
            "enter"
                if !stroke.modifiers.modified()
                    && self.running.is_some()
                    && self.permission.is_none()
                    && self.prompt.read(cx).focus.is_focused(window) =>
            {
                self.activity = "Wait for this turn, or press Stop";
                cx.notify();
            }
            "enter"
                if !stroke.modifiers.modified()
                    && self.permission.is_none()
                    && self.prompt.read(cx).focus.is_focused(window) =>
            {
                self.send(window, cx);
            }
            key @ ("tab" | "up" | "down") if self.permission.is_some() => {
                let choices = &self.permission.as_ref().unwrap().choices;
                let current = choices.iter().position(|choice| choice.is_focused(window));
                let backward = key == "up" || (key == "tab" && stroke.modifiers.shift);
                let next = current.map_or(choices.len() - 1, |ix| {
                    (ix + if backward { choices.len() - 1 } else { 1 }) % choices.len()
                });
                choices[next].focus(window, cx);
            }
            "tab" if stroke.modifiers.shift => window.focus_prev(cx),
            "tab" => window.focus_next(cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn composer(&self, cx: &Context<Self>) -> AnyElement {
        let theme = Theme::get(cx);
        let action = if let Some(running) = &self.running {
            components::button(
                theme,
                "stop",
                if running.stopping() {
                    "Force stop"
                } else {
                    "Stop"
                },
                cx.listener(|view, _, window, cx| view.stop(window, cx)),
            )
            .aria_keyshortcuts(if cx.platform_info().is_mac() {
                "Meta+."
            } else {
                "Control+."
            })
            .into_any_element()
        } else {
            components::send_button(
                theme,
                self.prompt.read(cx).ready() && (self.worker.is_some() || self.saved.is_some()),
                cx.listener(|view, _, window, cx| {
                    view.send(window, cx);
                }),
            )
            .into_any_element()
        };
        let draft = if self.permission.is_some() {
            components::text(theme, Tone::Muted, "Write a message").into_any_element()
        } else {
            self.prompt.clone().into_any_element()
        };
        components::composer(theme, draft, action).into_any_element()
    }

    fn permission_dialog(&self, dialog: &PermissionDialog, cx: &Context<Self>) -> AnyElement {
        let theme = Theme::get(cx);
        let request = &dialog.request;
        let detail = request.detail.as_deref().map(|detail| {
            if detail.len() <= PERMISSION_PREVIEW {
                detail.to_owned()
            } else {
                let end = detail.floor_char_boundary(PERMISSION_PREVIEW);
                format!("{}\n(+{} more bytes)", &detail[..end], detail.len() - end)
            }
        });
        let expandable = request
            .detail
            .as_ref()
            .is_some_and(|detail| detail.len() > PERMISSION_PREVIEW);
        let shown = if dialog.expanded {
            request.detail.as_deref()
        } else {
            detail.as_deref()
        };
        let buttons = request
            .options
            .iter()
            .zip(&dialog.choices[1 + usize::from(expandable)..])
            .enumerate()
            .map(|(ix, (option, focus))| {
                let label = match option.as_str() {
                    "Yes" => "Allow once".into(),
                    "No" => "Deny".into(),
                    _ => option.clone(),
                };
                components::button(
                    theme,
                    ("permission-answer", ix),
                    label,
                    cx.listener(move |view, _, window, cx| {
                        view.close_permission(Some(ix), window, cx)
                    }),
                )
                .track_focus(focus)
            });
        components::dialog_backdrop(theme)
            .child(
                components::dialog(theme)
                    .track_focus(&self.dialog_focus)
                    .aria_label(request.prompt.clone())
                    .when_some(detail.as_ref(), |el, detail| {
                        el.aria_description(detail.clone())
                    })
                    .on_mouse_down_out(cx.listener(|view, _: &gpui::MouseDownEvent, window, cx| {
                        if view.permission_input_ready(cx) {
                            view.close_permission(None, window, cx);
                        }
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(theme.space.md)
                            .child(components::text(theme, Tone::Title, request.prompt.clone()))
                            .child(
                                components::button(
                                    theme,
                                    "dismiss-permission",
                                    "Close",
                                    cx.listener(|view, _, window, cx| {
                                        if view.permission_input_ready(cx) {
                                            view.close_permission(None, window, cx);
                                        }
                                    }),
                                )
                                .track_focus(&dialog.choices[0])
                                .aria_label("Close permission dialog")
                                .aria_keyshortcuts("Escape"),
                            ),
                    )
                    .when_some(shown, |el, detail| {
                        el.child(
                            components::panel(theme)
                                .bg(theme.colors.raised)
                                .id("permission-preview")
                                .max_h(theme.space.prompt_height)
                                .overflow_y_scroll()
                                .child(components::text(theme, Tone::Code, detail.to_owned())),
                        )
                    })
                    .when(expandable, |el| {
                        el.child(
                            components::button(
                                theme,
                                "permission-details",
                                if dialog.expanded {
                                    "Show less detail"
                                } else {
                                    "Show full detail"
                                },
                                cx.listener(|view, _, _, cx| {
                                    if view.permission_input_ready(cx)
                                        && let Some(dialog) = &mut view.permission
                                    {
                                        dialog.expanded = !dialog.expanded;
                                        cx.notify();
                                    }
                                }),
                            )
                            .track_focus(&dialog.choices[1])
                            .aria_expanded(dialog.expanded),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(theme.space.xs)
                            .children(buttons),
                    )
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
            )
            .into_any_element()
    }

    /// The speed kit's next step, run at the start of a frame.
    fn step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ready = matches!(self.state, State::Ready);
        let Some(bench) = self.bench.as_mut() else {
            return;
        };
        let next = match bench.phase {
            Phase::Start => Phase::Start,
            Phase::Window => {
                bench::mark("window");
                if ready { Phase::Shown } else { Phase::Loading }
            }
            Phase::Loading => Phase::Loading,
            Phase::Shown => {
                bench::mark(&format!("shown {}", self.transcript.items.len()));
                if bench.capture {
                    bench.phase = Phase::Capture {
                        streamed: false,
                        asked: false,
                    };
                    self.send_prompt("Run the project check.".into(), window, cx);
                    return;
                }
                bench::mark("scroll");
                Phase::Scroll(bench.scroll_frames)
            }
            Phase::Scroll(0) if bench.stream.is_empty() => Phase::Idle,
            Phase::Scroll(0) => {
                bench::mark("stream");
                Phase::Stream(0)
            }
            Phase::Scroll(left) => {
                self.list.scroll_by(px(bench::SCROLL_STEP));
                Phase::Scroll(left - 1)
            }
            Phase::Stream(at) if at >= bench.stream.len() => Phase::Idle,
            Phase::Stream(at) => {
                let end = (at + bench::PIECES_PER_FRAME).min(bench.stream.len());
                let before = self.transcript.items.len();
                for piece in &bench.stream[at..end] {
                    self.transcript.event(Event::Text(piece.as_str()));
                }
                let after = self.transcript.items.len();
                // The last row grew, and new rows may follow it.
                let from = before.saturating_sub(1);
                self.list.splice(from..before, after - from);
                self.list.scroll_to_end();
                Phase::Stream(end)
            }
            Phase::Idle => Phase::Idle,
            phase @ Phase::Capture { .. } => phase,
        };
        bench.phase = next;
        match next {
            Phase::Idle => bench::mark("idle"),
            Phase::Start | Phase::Loading | Phase::Capture { .. } => {}
            _ => {
                cx.notify();
                schedule_step(window, cx);
            }
        }
    }
}

fn schedule_step(window: &mut Window, cx: &mut Context<SessionView>) {
    let view = cx.entity();
    window.on_next_frame(move |window, cx| view.update(cx, |view, cx| view.step(window, cx)));
}

impl Render for SessionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(bench) = self.bench.as_mut() {
            match bench.phase {
                Phase::Start => {
                    bench.phase = Phase::Window;
                    schedule_step(window, cx);
                }
                Phase::Loading if !matches!(self.state, State::Loading) => {
                    bench.phase = Phase::Shown;
                    schedule_step(window, cx);
                }
                _ => {}
            }
        }
        let header = self.header(cx);
        let theme = Theme::get(cx);
        let body = match &self.state {
            State::Loading => div()
                .flex_1()
                .p(theme.space.xl)
                .child(components::text(theme, Tone::Muted, "Opening the session…"))
                .into_any_element(),
            State::Failed(e) => div()
                .flex_1()
                .p(theme.space.xl)
                .child(components::panel(theme).child(components::text(
                    theme,
                    Tone::Error,
                    e.clone(),
                )))
                .into_any_element(),
            State::Ready => list(
                self.list.clone(),
                cx.processor(|view, ix: usize, _: &mut Window, cx: &mut Context<Self>| {
                    view.row(ix, cx)
                }),
            )
            .flex_1()
            .w_full()
            .into_any_element(),
        };
        let theme = Theme::get(cx);
        let footer = matches!(self.state, State::Ready).then(|| self.composer(cx));
        let permission = self
            .permission
            .as_ref()
            .map(|dialog| self.permission_dialog(dialog, cx));
        let working = (self.running.is_some() && self.permission.is_none()).then(|| {
            let secs = self.elapsed;
            let time = if secs < 60 {
                format!("{secs}s")
            } else {
                format!("{}m {}s", secs / 60, secs % 60)
            };
            components::working_line(theme, format!("{} · {time}", self.activity))
        });
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(theme.colors.background)
            .text_color(theme.colors.text)
            .font_family(theme.font.sans.clone())
            .on_key_down(cx.listener(Self::key))
            .child(header)
            .child(body)
            .children(working)
            .children(footer)
            .children(permission)
    }
}

/// Opens the window and runs until it closes. `chosen` overrides the
/// system's light or dark.
pub fn run(path: PathBuf, home: PathBuf, chosen: Option<Mode>, bench: Option<Bench>) {
    gpui_platform::application().run(move |cx: &mut App| {
        let mode = chosen.unwrap_or_else(|| Mode::of(cx.window_appearance()));
        cx.set_global(Theme::new(mode));
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(960.), px(720.)), cx);
        let mut options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(SharedString::from("axio")),
                ..Default::default()
            }),
            app_id: Some("axio".into()),
            ..Default::default()
        };
        if bench.is_some() {
            // Under a virtual display the window may never be active; the
            // speed kit measures every frame it asks for.
            options.inactive_frame_interval = None;
        }
        cx.open_window(options, move |window, cx| {
            cx.new(|cx| SessionView::new(path, home, chosen, bench, window, cx))
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn recorded(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/sessions")
            .join(name)
    }

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "axio-gui-view-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&root).unwrap();
            Self(root)
        }

        fn session(&self, name: &str) -> (PathBuf, PathBuf) {
            let home = self.0.join("home");
            let dir = axio_core::session::dir_for(&home, &self.0);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(name);
            if name == "small.jsonl" {
                let fixture = std::fs::read_to_string(recorded(name)).unwrap();
                let header = serde_json::json!({"type": "session", "version": 1, "cwd": self.0});
                std::fs::write(
                    &path,
                    format!("{header}\n{}", fixture.split_once('\n').unwrap().1),
                )
                .unwrap();
            }
            (path, home)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[gpui::test]
    async fn permission_is_denied_on_escape_focus_loss_and_close(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(Theme::new(Mode::Light)));
        let fixture = Fixture::new();
        let (path, home) = fixture.session("small.jsonl");
        let window = cx
            .update(|cx| {
                cx.open_window(Default::default(), |window, cx| {
                    cx.new(|cx| SessionView::new(path, home, None, None, window, cx))
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut cx).unwrap();
        cx.run_until_parked();

        for action in [
            "inactive",
            "enter",
            "up enter",
            "tab enter",
            "escape",
            "blur",
            "close",
        ] {
            let (answer, received) = std::sync::mpsc::channel();
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
            if action == "inactive" {
                cx.deactivate_window();
            }
            cx.update(|window, cx| {
                view.update(cx, |view, cx| {
                    view.show_permission(
                        crate::turn::PermissionRequest {
                            prompt: "Run the project check?".into(),
                            detail: Some("touch permission.txt".into()),
                            options: vec!["Yes".into(), "No".into()],
                            answer,
                        },
                        window,
                        cx,
                    )
                })
            });
            cx.run_until_parked();
            if action == "inactive" {
                assert_eq!(received.try_recv(), Err(mpsc::TryRecvError::Empty));
                assert!(view.read_with(&cx, |view, _| view.pending_permission.is_some()));
                cx.update(|window, _| window.activate_window());
                cx.run_until_parked();
                cx.simulate_keystrokes("enter");
                cx.simulate_event(gpui::KeyUpEvent {
                    keystroke: gpui::Keystroke::parse("enter").unwrap(),
                });
                assert_eq!(received.try_recv(), Err(mpsc::TryRecvError::Empty));
            }
            cx.background_executor.advance_clock(PERMISSION_INPUT_DELAY);
            cx.run_until_parked();
            match action {
                "blur" => cx.deactivate_window(),
                "close" => {
                    cx.simulate_close();
                }
                key => {
                    let key = if key == "inactive" { "up enter" } else { key };
                    cx.simulate_keystrokes(key);
                    cx.simulate_event(gpui::KeyUpEvent {
                        keystroke: gpui::Keystroke::parse(key.split_whitespace().last().unwrap())
                            .unwrap(),
                    });
                }
            }
            let expected = match action {
                "enter" => Some(1),
                "up enter" | "inactive" => Some(0),
                _ => None,
            };
            assert_eq!(received.try_recv(), Ok(expected), "{action}");
        }
    }

    #[gpui::test]
    async fn a_recorded_session_opens_in_a_window(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(Theme::new(Mode::Light)));
        let fixture = Fixture::new();
        let (path, home) = fixture.session("small.jsonl");
        let window = cx
            .update(|cx| {
                cx.open_window(Default::default(), |window, cx| {
                    cx.new(|cx| SessionView::new(path, home, None, None, window, cx))
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut cx).unwrap();
        cx.run_until_parked();
        let (ready, rows, listed) = view.read_with(&cx, |view, _| {
            (
                matches!(view.state, State::Ready),
                view.transcript.items.len(),
                view.list.item_count(),
            )
        });
        assert!(ready);
        assert_eq!((rows, listed), (12, 12));
        // Every row draws, in both themes.
        for _ in 0..2 {
            view.update(&mut cx, |view, cx| {
                for ix in 0..rows {
                    let _ = view.row(ix, cx);
                }
                view.toggle_mode(cx);
            });
            cx.run_until_parked();
        }
        let mode = cx.update(|_, cx| Theme::get(cx).mode);
        assert_eq!(mode, Mode::Light);
        assert_eq!(
            view.read_with(&cx, |view, _| view.chosen),
            Some(Mode::Light)
        );
    }

    #[gpui::test]
    async fn a_session_that_cannot_be_read_says_why(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(Theme::new(Mode::Dark)));
        let fixture = Fixture::new();
        let (path, home) = fixture.session("none.jsonl");
        let window = cx
            .update(|cx| {
                cx.open_window(Default::default(), |window, cx| {
                    cx.new(|cx| SessionView::new(path, home, None, None, window, cx))
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut cx).unwrap();
        cx.run_until_parked();
        let failed = view.read_with(&cx, |view, _| match &view.state {
            State::Failed(e) => e.clone(),
            _ => String::new(),
        });
        assert!(failed.contains("none.jsonl"), "{failed}");
    }
}
