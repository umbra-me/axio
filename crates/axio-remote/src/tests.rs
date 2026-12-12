use super::*;
use axio_protocol::{self as wire, Frame, InputKind, method};
use serde_json::{Value, json};
use std::sync::Mutex;
use std::time::Duration;

const SID: &str = "1765497600000-4242";
const EPOCH: &str = "6f1c9a2e4b7d8c01";
const QUESTION: &str = "6a289cc5baf7b7a5";
const TOOL_CALL: &str = "call_12";

#[derive(Default)]
struct FakeClock(u64);

struct Harness {
    clock: FakeClock,
    client: Client,
    server: fake::Script,
}

impl Harness {
    fn new() -> Self {
        Self {
            clock: FakeClock::default(),
            client: client(),
            server: fake::Script::default(),
        }
    }

    fn step(&mut self, input: Input) -> Vec<Output> {
        self.client.handle(input)
    }

    fn exchange(&mut self, outputs: Vec<Output>) -> Vec<Output> {
        let mut queue = std::collections::VecDeque::from(outputs);
        let mut done = Vec::new();
        while let Some(output) = queue.pop_front() {
            if let Output::Send(frame) = &output {
                for reply in self.server.receive(frame.clone()).unwrap() {
                    queue.extend(self.step(Input::Frame(reply)));
                }
            }
            done.push(output);
        }
        done
    }

    fn connect(&mut self) -> Vec<Output> {
        self.server.connected();
        let outputs = self.step(Input::TransportUp);
        self.exchange(outputs)
    }

    fn online(&mut self) {
        self.server.expect_fixture(method::LIST, 0);
        self.step(Input::Command(Command::Foreground));
        self.connect();
        assert_eq!(self.client.connection(), Connection::Online);
    }

    fn open(&mut self) {
        self.server.expect_fixture(method::ATTACH, 0);
        let outputs = self.step(Input::Command(Command::Open(SID.into())));
        self.exchange(outputs);
    }

    fn tick(&mut self, time: u64) -> Vec<Output> {
        self.clock.0 = time;
        self.step(Input::Tick(self.clock.0))
    }

    fn live(&mut self, seq: u64, update: Value) -> Vec<Output> {
        self.step(Input::Frame(live(seq, update)))
    }

    fn view(&self) -> &ThreadView {
        self.client.thread(SID).unwrap()
    }
}

fn client() -> Client {
    Client::new(
        wire::Info {
            name: "axio-ios".into(),
            version: "0.1.0".into(),
            title: None,
        },
        0,
    )
}

fn live(seq: u64, update: Value) -> Frame {
    live_in_epoch(EPOCH, seq, update)
}

fn live_in_epoch(epoch: &str, seq: u64, update: Value) -> Frame {
    wire::SessionUpdate {
        session_id: SID.into(),
        seq,
        epoch: Some(epoch.into()),
        update: serde_json::from_value(update).unwrap(),
    }
    .into_frame()
    .unwrap()
}

fn answer_command(session: &str, answer: wire::PermissionParams) -> Input {
    Input::Command(Command::Answer {
        session: session.into(),
        answer,
    })
}

fn chunk(kind: &str, text: &str) -> Value {
    json!({"sessionUpdate":kind, "content":{"type":"text","text":text}})
}

fn has_event(outputs: &[Output], check: impl Fn(&Event) -> bool) -> bool {
    outputs
        .iter()
        .any(|output| matches!(output, Output::Event(event) if check(event)))
}

fn last_assistant(view: &ThreadView) -> &str {
    view.items
        .iter()
        .rev()
        .find_map(|item| match item {
            Item::Assistant(text) => Some(text.as_str()),
            _ => None,
        })
        .unwrap()
}

#[test]
fn initialize_negotiates_v1_and_reports_v2_only() {
    let mut h = Harness::new();
    h.online();
    assert_eq!(h.client.hello().unwrap().protocol_version, 1);

    let mut h = Harness::new();
    h.server.supported = [2, 2];
    h.step(Input::Command(Command::Foreground));
    let outputs = h.connect();
    assert_eq!(h.client.connection(), Connection::Incompatible);
    assert!(has_event(
        &outputs,
        |event| matches!(event, Event::RpcError { error, .. }
            if error.reason() == Some("unsupported_version") && error.data.as_ref().unwrap()["supported"] == json!([2,2]))
    ));
    assert!(!h.tick(60_000).contains(&Output::Connect));
}

#[test]
fn list_and_attach_fold_a_reset_snapshot() {
    let mut h = Harness::new();
    h.online();
    assert_eq!(h.client.rows()[SID].title, "fix the flaky login test");
    h.open();
    let view = h.view();
    assert_eq!(
        view.cursor,
        Some(wire::Cursor {
            epoch: EPOCH.into(),
            seq: 4180
        })
    );
    assert_eq!(view.older_cursor.as_deref(), Some("m:120"));
    assert!(
        matches!(&view.items[0], Item::User { text, .. } if text == "the login test fails 1 in 5 runs")
    );
    assert!(
        matches!(&view.items[1], Item::Tool(tool) if tool.status.as_deref() == Some("completed"))
    );
    assert!(view.running);
    assert_eq!(view.pending.as_ref().unwrap().question_id, QUESTION);

    h.server.expect_fixture(method::HISTORY, 0);
    let outputs = h.step(Input::Command(Command::Older(SID.into())));
    h.exchange(outputs);
    assert!(
        matches!(&h.view().items[0], Item::User { text, .. } if text == "check the login tests")
    );
    assert_eq!(h.view().older_cursor, None);
}

#[test]
fn live_updates_fold_and_text_notifications_are_coalesced() {
    let mut h = Harness::new();
    h.online();
    h.open();
    let first = h.live(4181, chunk("agent_message_chunk", "It races "));
    let second = h.live(4182, chunk("agent_message_chunk", "the cookie."));
    let changed = |event: &Event| matches!(event, Event::ThreadChanged { .. });
    assert!(!has_event(&first, changed));
    assert!(!has_event(&second, changed));
    assert!(!has_event(&h.tick(33), changed));
    assert!(has_event(&h.tick(34), changed));
    assert_eq!(last_assistant(h.view()), "It races the cookie.");

    for frame in fake::session_notifications().into_iter().take(9) {
        h.step(Input::Frame(frame));
    }
    assert!(
        h.view()
            .items
            .iter()
            .any(|i| matches!(i, Item::Thinking(s) if s == "Checking the test."))
    );
    assert!(
        h.view()
            .items
            .iter()
            .any(|i| matches!(i, Item::Tool(t) if t.tool_call_id == "toolu_01"))
    );
    assert!(
        h.view().items.iter().any(
            |i| matches!(i, Item::Plan(entries) if entries[0].content == "Check the login test")
        )
    );
    assert_eq!(h.view().usage.as_ref().unwrap().used, 81234);
    assert!(!h.view().running);
    assert!(h.view().pending.is_none());
    assert_eq!(h.view().token_usage.as_ref().unwrap().total_tokens, 111);
}

#[test]
fn reconnect_resumes_missed_events_once() {
    let mut h = Harness::new();
    h.online();
    h.open();
    h.step(Input::TransportDown("offline".into()));
    assert!(h.tick(1000).contains(&Output::Connect));
    h.server.expect_fixture(method::LIST, 0);
    h.server.expect_fixture(method::ATTACH, 1);
    h.connect();
    h.live(4182, chunk("agent_message_chunk", "session cookie."));
    assert_eq!(last_assistant(h.view()), "It races the session cookie.");
    assert_eq!(h.view().cursor.as_ref().unwrap().seq, 4182);
}

#[test]
fn new_epoch_replaces_the_view() {
    let mut h = Harness::new();
    h.online();
    h.open();
    let outputs = h.step(Input::Frame(live_in_epoch(
        "new",
        1,
        chunk("agent_message_chunk", "stale"),
    )));
    let mut result = fake::fixture_result(method::ATTACH, 0);
    result["epoch"] = json!("new");
    result["seq"] = json!(2);
    result["updates"] = json!([chunk("agent_message_chunk", "replacement")]);
    h.server.expect(
        method::ATTACH,
        Some(json!({"sessionId":SID,"limit":40})),
        Ok(result),
    );
    h.exchange(outputs);
    assert_eq!(h.view().cursor.as_ref().unwrap().epoch, "new");
    assert_eq!(h.view().items, vec![Item::Assistant("replacement".into())]);
}

#[test]
fn live_gap_reattaches_without_applying_the_out_of_order_frame() {
    let mut h = Harness::new();
    h.online();
    h.open();
    h.server.expect_fixture(method::ATTACH, 1);
    let outputs = h.live(4182, chunk("agent_message_chunk", "out of order"));
    assert_eq!(h.view().cursor.as_ref().unwrap().seq, 4180);
    h.exchange(outputs);
    assert_eq!(last_assistant(h.view()), "It races the session cookie.");
}

#[test]
fn unacknowledged_prompt_retries_with_the_same_id() {
    let mut h = Harness::new();
    h.online();
    let outputs = h.step(Input::Command(Command::Send {
        session: SID.into(),
        id: "stable-id".into(),
        text: "hello".into(),
        input: InputKind::Dictation,
    }));
    let frame = outputs
        .into_iter()
        .find_map(|output| match output {
            Output::Send(frame) => Some(frame),
            _ => None,
        })
        .unwrap();
    h.server.expect(
        method::PROMPT,
        Some(json!({
            "sessionId":SID,"clientMessageId":"stable-id","prompt":[{"type":"text","text":"hello"}],
            "_meta":{"axio":{"input":"dictation"}}
        })),
        Ok(json!({"turnId":"t-8"})),
    );
    h.server.receive(frame).unwrap(); // The server accepted it but its response was lost.
    h.step(Input::TransportDown("offline".into()));
    h.tick(1000);
    h.server.expect_fixture(method::LIST, 0);
    let outputs = h.connect();
    assert!(has_event(
        &outputs,
        |event| matches!(event, Event::PromptAccepted { id, turn, .. } if id == "stable-id" && turn == "t-8")
    ));
    assert_eq!(h.server.started_turns(), 1);
    assert_eq!(h.client.outbox_len(), 0);
}

#[test]
fn permission_resolved_elsewhere_withdraws_and_late_answer_is_handled() {
    let mut h = Harness::new();
    h.online();
    h.open();
    let answer = wire::PermissionParams {
        session_id: SID.into(),
        question_id: QUESTION.into(),
        tool_call_id: TOOL_CALL.into(),
        option_id: "0".into(),
    };
    let outputs = h.step(answer_command(SID, answer.clone()));
    let answer_id = outputs
        .iter()
        .find_map(|output| match output {
            Output::Send(Frame::Request { id, .. }) => Some(*id),
            _ => None,
        })
        .unwrap();
    let resolved = h.live(
        4181,
        json!({"sessionUpdate":"_axio/permission_resolved",
        "questionId":QUESTION,"outcome":{"outcome":"selected","optionId":"3"},
        "by":{"kind":"terminal","name":"Terminal"}}),
    );
    assert!(has_event(
        &resolved,
        |event| matches!(event,Event::QuestionResolved { resolution, .. } if resolution.by.name == "Terminal")
    ));
    assert!(h.view().pending.is_none());
    let error = wire::RpcError::new(
        wire::ErrorReason::AlreadyAnswered,
        "Answered",
        wire::Extras::new(),
    );
    let late = h.step(Input::Frame(Frame::error(Some(answer_id), error)));
    assert!(has_event(
        &late,
        |event| matches!(event, Event::RpcError { error, .. } if error.reason() == Some("already_answered"))
    ));
    assert!(
        !h.step(answer_command(SID, answer))
            .iter()
            .any(|out| matches!(out, Output::Send(_)))
    );
}

#[test]
fn fake_clock_drives_backoff_to_30_seconds_and_foreground_resets_it() {
    let mut h = Harness::new();
    assert!(
        h.step(Input::Command(Command::Foreground))
            .contains(&Output::Connect)
    );
    let mut time = 0;
    for delay in [1000, 2000, 4000, 8000, 16000, 30000, 30000] {
        h.step(Input::TransportDown("offline".into()));
        assert_eq!(
            h.client.connection(),
            Connection::Offline {
                retry_at: time + delay
            }
        );
        assert!(!h.tick(time + delay - 1).contains(&Output::Connect));
        time += delay;
        assert!(h.tick(time).contains(&Output::Connect));
    }
    h.step(Input::TransportDown("offline".into()));
    assert!(
        h.step(Input::Command(Command::Foreground))
            .contains(&Output::Connect)
    );
    h.step(Input::TransportDown("offline".into()));
    assert_eq!(
        h.client.connection(),
        Connection::Offline {
            retry_at: time + 1000
        }
    );
}

struct OneConnection(Mutex<Option<memory::Pipe>>);
impl Transport for OneConnection {
    fn connect(&self, _: &Endpoint) -> Result<Box<dyn Conn>, String> {
        self.0
            .lock()
            .unwrap()
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Conn>)
            .ok_or_else(|| "offline".into())
    }
}
#[test]
fn oversized_frame_surfaces_as_a_driver_connection_error() {
    use std::io::Write;
    let (local, mut server) = memory::pipe();
    let driver = Driver::spawn(
        client(),
        endpoint(),
        OneConnection(Mutex::new(Some(local))),
        None,
    );
    driver.command(Command::Foreground).unwrap();
    server.write_all(&vec![b'x'; wire::MAX_FRAME + 1]).unwrap();
    loop {
        let event = driver.recv_timeout(Duration::from_secs(2)).unwrap();
        if let Event::Disconnected(reason) = event {
            assert!(reason.contains("frame exceeds"));
            break;
        }
    }
}

fn endpoint() -> Endpoint {
    Endpoint {
        computer: "host".into(),
        address: "memory".into(),
    }
}

#[test]
fn store_round_trips_and_ignores_corrupt_cache() {
    let mut h = Harness::new();
    h.online();
    h.open();
    let dir = std::env::temp_dir().join(format!("axio-remote-store-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let _cleanup = TestDir(&dir);
    let store = Store::new(&dir);
    let computer = Computer {
        id: "host".into(),
        name: "Mac".into(),
        address: "memory".into(),
        pin: "public-pin".into(),
        device_id: "phone".into(),
    };
    store
        .write_computers(std::slice::from_ref(&computer))
        .unwrap();
    assert_eq!(store.computers(), vec![computer]);
    let mut drafts = Drafts::new();
    drafts
        .entry("host".into())
        .or_default()
        .insert(SID.into(), "in progress".into());
    store.write_drafts(&drafts).unwrap();
    assert_eq!(store.drafts(), drafts);
    store.write_thread("host", SID, h.view()).unwrap();
    store.write_thread("host", SID, h.view()).unwrap();
    assert_eq!(store.thread("host", SID).as_ref(), Some(h.view()));
    std::fs::write(dir.join("computers.json"), "{").unwrap();
    assert!(store.computers().is_empty());
    let thread = std::fs::read_dir(dir.join("threads"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    let cache = std::fs::read_dir(thread.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    std::fs::write(cache.path(), "not JSON").unwrap();
    assert!(store.thread("host", SID).is_none());
    assert_eq!(store.drafts(), drafts);
}

struct TestDir<'a>(&'a std::path::Path);

impl Drop for TestDir<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0);
    }
}

#[test]
fn heartbeat_disconnects_without_a_reply() {
    let mut h = Harness::new();
    h.online();
    assert!(
        h.tick(14_999)
            .iter()
            .all(|out| !matches!(out, Output::Send(_)))
    );
    assert!(h.tick(15_000).iter().any(|out| matches!(out, Output::Send(Frame::Request { method, .. }) if method == wire::method::PING)));
    assert!(h.tick(25_000).contains(&Output::Disconnect));
}

#[test]
fn explicit_dismiss_sends_no_but_phone_timeout_is_local_only() {
    for cause in [wire::Unanswered::Dismissed, wire::Unanswered::TimedOut] {
        let mut h = Harness::new();
        h.online();
        h.open();
        let outputs = h.step(Input::Command(Command::EndQuestion {
            session: SID.into(),
            id: QUESTION.into(),
            tool_call_id: TOOL_CALL.into(),
            cause,
        }));
        assert!(has_event(
            &outputs,
            |event| matches!(event, Event::QuestionResolved { resolution, .. }
            if resolution.by.kind == "device")
        ));
        let sends_no = cause == wire::Unanswered::Dismissed;
        assert_eq!(outputs.iter().any(is_permission_send), sends_no);
        if sends_no {
            assert!(outputs.iter().any(
                |out| matches!(out, Output::Send(Frame::Request { method, params, .. })
                if method == wire::method::PERMISSION && params == &json!({
                    "sessionId":SID,"questionId":QUESTION,"toolCallId":TOOL_CALL,"optionId":"3"}))
            ));
        }
        h.exchange(outputs);
        assert_eq!(h.server.resolution(SID, QUESTION).is_some(), sends_no);
        assert_eq!(h.server.open_question(SID).is_some(), !sends_no);
        assert!(h.view().pending.is_none());
    }
}

#[test]
fn disconnect_and_close_leave_the_host_question_open_without_clients() {
    for disconnect in [true, false] {
        let mut h = Harness::new();
        h.online();
        h.open();
        let outputs = if disconnect {
            let outputs = h.step(Input::TransportDown("offline".into()));
            h.server.disconnected();
            outputs
        } else {
            h.server.expect_fixture(method::DETACH, 0);
            let close = h.step(Input::Command(Command::Close(SID.into())));
            h.exchange(close)
        };
        assert!(!outputs.iter().any(is_permission_send));
        assert!(has_event(&outputs, |event| {
            matches!(event, Event::QuestionResolved { resolution, .. }
                if resolution.outcome == (wire::PermissionOutcome::Selected { option_id: "3".into() }))
        }));
        assert!(h.view().pending.is_none());
        assert!(h.server.resolution(SID, QUESTION).is_none());
        assert_eq!(h.server.open_question(SID).unwrap().question_id, QUESTION);
    }
}

#[test]
fn a_resume_reply_to_a_reset_request_closes_the_connection() {
    let mut h = Harness::new();
    h.online();
    h.open();
    let outputs = h.step(Input::Frame(live_in_epoch(
        "new",
        1,
        chunk("agent_message_chunk", "stale"),
    )));
    h.server.expect(
        method::ATTACH,
        Some(json!({"sessionId":SID,"limit":40})),
        Ok(fake::fixture_result(method::ATTACH, 1)),
    );
    let outputs = h.exchange(outputs);
    assert!(outputs.contains(&Output::Disconnect));
    assert_eq!(h.view().cursor.as_ref().unwrap().seq, 4180);
}

#[test]
fn a_delayed_ping_reply_does_not_shift_the_heartbeat() {
    let mut h = Harness::new();
    h.online();
    let ping = h.tick(15_000);
    h.tick(20_000);
    h.exchange(ping);
    assert!(h.tick(30_000).iter().any(|out| matches!(out,
        Output::Send(Frame::Request { method, .. }) if method == wire::method::PING)));
}

#[test]
fn creating_a_task_rejects_non_text_prompt_blocks() {
    let mut h = Harness::new();
    h.online();
    let outputs = h.step(Input::Command(Command::New(wire::NewParams {
        project_id: "p_1".into(),
        prompt: Some(vec![
            serde_json::from_value(json!({"type":"image","data":"example-only"})).unwrap(),
        ]),
        client_message_id: None,
    })));
    assert!(has_event(&outputs, |event| matches!(
        event,
        Event::Error(_)
    )));
    assert!(!outputs.iter().any(|out| matches!(out, Output::Send(_))));
}

#[test]
fn stale_permission_tap_after_a_new_epoch_sends_nothing() {
    let mut h = Harness::new();
    h.online();
    h.open();
    let old = h.view().pending.clone().unwrap();
    assert_eq!(
        old.tool_call.raw_input.as_ref().unwrap()["command"],
        "npm test -- login --repeat 20"
    );
    h.step(Input::TransportDown("offline".into()));
    h.tick(1000);
    h.server.expect_fixture(method::LIST, 0);
    let mut reset = fake::fixture_result(method::ATTACH, 0);
    reset["epoch"] = json!("new-epoch");
    let new = &mut reset["_meta"]["axio"]["state"]["_meta"]["axio"]["pending"];
    let new_id = h.server.mint_question_id();
    new["questionId"] = json!(&new_id);
    new["toolCall"]["toolCallId"] = json!("new-call");
    new["toolCall"]["rawInput"]["command"] = json!("npm run deploy");
    h.server.expect(method::ATTACH, None, Ok(reset));
    h.connect();

    for question_id in [old.question_id, new_id] {
        let outputs = h.step(answer_command(
            SID,
            wire::PermissionParams {
                session_id: SID.into(),
                question_id,
                tool_call_id: old.tool_call.tool_call_id.clone(),
                option_id: "0".into(),
            },
        ));
        assert!(has_event(&outputs, |e| matches!(e, Event::Error(_))));
        assert!(!outputs.iter().any(|out| matches!(out, Output::Send(_))));
    }
}

#[test]
fn offline_dismiss_sends_once_only_if_the_original_tool_is_still_open() {
    for same in [true, false] {
        let mut h = Harness::new();
        h.online();
        h.open();
        let old = h.view().pending.clone().unwrap();
        h.step(Input::TransportDown("offline".into()));
        let offline = h.step(Input::Command(Command::EndQuestion {
            session: SID.into(),
            id: old.question_id.clone(),
            tool_call_id: old.tool_call.tool_call_id.clone(),
            cause: wire::Unanswered::Dismissed,
        }));
        assert!(!offline.iter().any(is_permission_send));
        h.tick(1000);
        h.server.expect_fixture(method::LIST, 0);
        let mut reset = fake::fixture_result(method::ATTACH, 0);
        if !same {
            reset["_meta"]["axio"]["state"]["_meta"]["axio"]["pending"]["toolCall"]["toolCallId"] =
                json!("replacement");
        }
        h.server.expect(method::ATTACH, None, Ok(reset));
        let online = h.connect();
        assert_eq!(
            online.iter().filter(|o| is_permission_send(o)).count(),
            usize::from(same)
        );
        assert_eq!(h.server.resolution(SID, &old.question_id).is_some(), same);
        h.step(Input::TransportDown("offline".into()));
        h.tick(2000);
        h.server.expect_fixture(method::LIST, 0);
        h.server.expect(
            method::ATTACH,
            None,
            Ok(fake::fixture_result(method::ATTACH, 0)),
        );
        assert!(!h.connect().iter().any(is_permission_send));
    }
}

fn is_permission_send(out: &Output) -> bool {
    matches!(out, Output::Send(Frame::Request { method: name, .. }) if name == method::PERMISSION)
}

#[test]
fn lost_steer_ack_is_retried_with_the_same_id_after_busy_or_direct_send() {
    for busy in [false, true] {
        let mut h = Harness::new();
        h.online();
        if !busy {
            h.open();
        }
        let text = "include the tests";
        let outputs = h.step(Input::Command(Command::Send {
            session: SID.into(),
            id: "same-id".into(),
            text: text.into(),
            input: InputKind::Keyboard,
        }));
        let steer_outputs = if busy {
            let prompt = outputs
                .into_iter()
                .find_map(|out| match out {
                    Output::Send(frame) => Some(frame),
                    _ => None,
                })
                .unwrap();
            h.server.expect(
                method::PROMPT,
                None,
                Err(wire::RpcError::new(
                    wire::ErrorReason::Busy,
                    "busy",
                    wire::Extras::new(),
                )),
            );
            let busy = h.server.receive(prompt).unwrap().pop().unwrap();
            h.step(Input::Frame(busy))
        } else {
            outputs
        };
        let frame = steer_outputs
            .into_iter()
            .find_map(|out| match out {
                Output::Send(frame) => Some(frame),
                _ => None,
            })
            .unwrap();
        h.server.expect(
            method::STEER,
            Some(json!({"sessionId":SID,"clientMessageId":"same-id","text":text})),
            Ok(json!({"queued":true})),
        );
        h.server.receive(frame).unwrap();
        assert_eq!(h.client.outbox_len(), 1);
        h.step(Input::TransportDown("offline".into()));
        h.tick(1000);
        h.server.expect_fixture(method::LIST, 0);
        if !busy {
            h.server.expect_fixture(method::ATTACH, 1);
        }
        let output = h.connect();
        assert!(has_event(
            &output,
            |event| matches!(event, Event::Steered { id, .. } if id == "same-id")
        ));
        assert_eq!(h.server.queued_steers(), 1);
        assert_eq!(h.client.outbox_len(), 0);
    }
}

#[test]
fn reset_withdraws_replaced_question_and_reports_unsteered_messages() {
    let mut h = Harness::new();
    h.online();
    h.open();
    let old = h.view().pending.as_ref().unwrap().question_id.clone();
    let output = h.step(Input::Frame(live_in_epoch(
        "new",
        1,
        chunk("agent_message_chunk", "stale"),
    )));
    let mut reset = fake::fixture_result(method::ATTACH, 0);
    reset["epoch"] = json!("new");
    let replacement = h.server.mint_question_id();
    reset["_meta"]["axio"]["state"]["_meta"]["axio"]["pending"]["questionId"] = json!(&replacement);
    reset["updates"] = json!([{"sessionUpdate":"_axio/turn_end","turnId":"old-turn","stopReason":"end_turn",
        "usage":{"totalTokens":1,"inputTokens":1,"outputTokens":0,"cachedReadTokens":0,"cachedWriteTokens":0},"unsteered":["lost-id"]}]);
    h.server.expect(method::ATTACH, None, Ok(reset));
    let output = h.exchange(output);
    assert!(has_event(
        &output,
        |e| matches!(e, Event::QuestionResolved { resolution, .. }
        if resolution.question_id == old && resolution.meta.as_ref().unwrap().axio.cause == wire::Unanswered::Withdrawn)
    ));
    assert!(has_event(
        &output,
        |e| matches!(e, Event::TurnEnded { unsent, .. } if unsent == &["lost-id"])
    ));
    assert_eq!(h.view().pending.as_ref().unwrap().question_id, replacement);
}

#[test]
fn seeded_retries_use_full_jitter_without_piling_up_at_the_cap() {
    let mut client = Client::new(
        wire::Info {
            name: "test".into(),
            version: "1".into(),
            title: None,
        },
        7,
    );
    client.handle(Input::Command(Command::Foreground));
    let mut now = 0;
    let mut capped = std::collections::BTreeSet::new();
    for upper in [1000, 2000, 4000, 8000, 16000]
        .into_iter()
        .chain([30_000; 12])
    {
        client.handle(Input::TransportDown("offline".into()));
        let Connection::Offline { retry_at } = client.connection() else {
            panic!("expected retry")
        };
        let delay = retry_at - now;
        assert!(
            (upper / 2..=upper).contains(&delay),
            "{delay} outside the jitter window for {upper}"
        );
        if upper == 30_000 {
            capped.insert(delay);
        }
        now = retry_at;
        client.handle(Input::Tick(now));
    }
    assert!(capped.len() > 8);
}

#[test]
fn incompatible_version_frame_stops_reconnects() {
    let mut h = Harness::new();
    h.online();
    let out = h.step(Input::UnsupportedVersion(2));
    assert!(out.contains(&Output::Disconnect));
    assert_eq!(h.client.connection(), Connection::Incompatible);
    assert!(!h.tick(60_000).contains(&Output::Connect));
    assert!(
        !h.step(Input::Command(Command::Foreground))
            .contains(&Output::Connect)
    );
}

#[test]
fn unsupported_version_error_without_a_request_id_stops_reconnects() {
    let mut h = Harness::new();
    h.online();
    let error = wire::RpcError::new(
        wire::ErrorReason::UnsupportedVersion,
        "version",
        wire::Extras::from([("supported".into(), json!([2, 2]))]),
    );
    let out = h.step(Input::Frame(Frame::error(None, error)));
    assert!(has_event(
        &out,
        |e| matches!(e, Event::RpcError { error, .. } if error.reason() == Some("unsupported_version"))
    ));
    assert_eq!(h.client.connection(), Connection::Incompatible);
}

#[test]
fn fake_host_reports_its_range_for_an_incompatible_wire_version() {
    let mut server = fake::Script::default();
    let frames = server
        .receive_line(
            br#"{"jsonrpc":"2.0","protocolVersion":3,"id":1,"method":"initialize","params":{}}"#,
        )
        .unwrap();
    assert!(matches!(&frames[..], [Frame::Error { error, .. }]
        if error.reason() == Some("unsupported_version") && error.data.as_ref().unwrap()["supported"] == json!([1, 1])));
}

#[test]
fn rejects_an_answer_delivered_to_a_different_session_on_the_same_host() {
    let mut h = Harness::new();
    h.online();
    h.open();
    let sid_b = "session-b";
    let mut reset = fake::fixture_result(method::ATTACH, 0);
    reset["sessionId"] = json!(sid_b);
    let qid_b = h.server.mint_question_id();
    reset["_meta"]["axio"]["state"]["_meta"]["axio"]["pending"]["questionId"] = json!(&qid_b);
    h.server.expect(method::ATTACH, None, Ok(reset));
    let open = h.step(Input::Command(Command::Open(sid_b.into())));
    h.exchange(open);
    let outputs = h.step(answer_command(
        sid_b,
        wire::PermissionParams {
            session_id: SID.into(),
            question_id: QUESTION.into(),
            tool_call_id: TOOL_CALL.into(),
            option_id: "0".into(),
        },
    ));
    assert!(has_event(&outputs, |event| matches!(
        event,
        Event::Error(_)
    )));
    assert!(
        !outputs
            .iter()
            .any(|output| matches!(output, Output::Send(_)))
    );
    assert_eq!(h.server.open_question(sid_b).unwrap().question_id, qid_b);
}

#[test]
fn reconnect_shows_the_same_unanswered_question_and_qualifies_an_old_tap() {
    let mut h = Harness::new();
    h.online();
    h.open();
    let original = h.view().pending.clone().unwrap();
    let tap = wire::PermissionParams {
        session_id: SID.into(),
        question_id: original.question_id.clone(),
        tool_call_id: original.tool_call.tool_call_id.clone(),
        option_id: "0".into(),
    };
    h.step(Input::TransportDown("offline".into()));
    h.server.disconnected();
    assert_eq!(h.server.open_question(SID), Some(&original));
    assert!(h.server.resolution(SID, QUESTION).is_none());
    h.tick(1000);
    h.server.expect_fixture(method::LIST, 0);
    h.server.expect_fixture(method::ATTACH, 1);
    let outputs = h.connect();
    assert!(has_event(
        &outputs,
        |e| matches!(e, Event::Question { session, question }
        if session == SID && question.as_ref() == &original)
    ));
    assert_eq!(h.server.open_question(SID), Some(&original));
    let wrong = wire::PermissionParams {
        question_id: h.server.mint_question_id(),
        ..tap.clone()
    };
    let stale = h.step(answer_command(SID, wrong));
    assert!(has_event(&stale, |e| matches!(e, Event::Error(_))));
    assert!(!stale.iter().any(is_permission_send));
    let matching = h.step(answer_command(SID, tap));
    assert_eq!(matching.iter().filter(|o| is_permission_send(o)).count(), 1);
    h.exchange(matching);
    assert!(h.server.resolution(SID, QUESTION).is_some());
}

#[test]
fn driver_routes_an_incompatible_wire_frame_to_the_client() {
    use std::io::Write;
    let (local, mut server) = memory::pipe();
    let driver = Driver::spawn(
        client(),
        endpoint(),
        OneConnection(Mutex::new(Some(local))),
        None,
    );
    driver.command(Command::Foreground).unwrap();
    server
        .write_all(b"{\"jsonrpc\":\"2.0\",\"protocolVersion\":2,\"id\":1,\"result\":{}}\n")
        .unwrap();
    loop {
        let event = driver.recv_timeout(Duration::from_secs(2)).unwrap();
        if let Event::Connection(Connection::Incompatible) = event {
            break;
        }
        assert!(!matches!(event, Event::Disconnected(_)));
    }
    assert_eq!(driver.inspect(Client::connection), Connection::Incompatible);
}
