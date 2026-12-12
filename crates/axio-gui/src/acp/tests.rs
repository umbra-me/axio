use super::handlers::DenyAll;
use super::wire::{AgentProcess, MAX_LINE_BYTES, SpawnedAgent};
use super::*;
use serde_json::json;
use std::fs;
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(60);
const WAIT: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct ManualClock(Arc<Mutex<Instant>>);

impl ManualClock {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Instant::now())))
    }

    fn advance(&self, delta: Duration) {
        *self.0.lock().unwrap() += delta;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        *self.0.lock().unwrap()
    }
}

struct PipeReader(Receiver<Vec<u8>>, Cursor<Vec<u8>>);

impl Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.1.position() == self.1.get_ref().len() as u64 {
            let Ok(bytes) = self.0.recv() else {
                return Ok(0);
            };
            self.1 = Cursor::new(bytes);
        }
        self.1.read(buf)
    }
}

#[derive(Default)]
struct RecordingHandlers {
    files: Arc<Mutex<Vec<PathBuf>>>,
}

impl ClientHandlers for RecordingHandlers {
    fn capabilities(&self) -> ClientCapabilities {
        ClientCapabilities {
            read_text_file: true,
            write_text_file: true,
            terminal: true,
        }
    }

    fn request_permission(&mut self, _: &PermissionRequest) -> Option<PermissionDecision> {
        None
    }

    fn read_text_file(&mut self, request: ReadFile<'_>) -> Result<String, RpcError> {
        self.files.lock().unwrap().push(request.path.to_path_buf());
        assert_eq!(request.line, Some(2));
        assert_eq!(request.limit, Some(1));
        Ok("draft".into())
    }

    fn write_text_file(&mut self, mut request: WriteFile<'_>) -> Result<(), RpcError> {
        self.files.lock().unwrap().push(request.path.to_path_buf());
        assert_eq!(request.content, "updated");
        assert_eq!(request.create, request.file.metadata().unwrap().len() == 0);
        request.file.set_len(0).unwrap();
        request.file.write_all(request.content.as_bytes()).unwrap();
        Ok(())
    }

    fn terminal(&mut self, request: &TerminalRequest) -> Option<Result<Value, RpcError>> {
        Some(Ok(match request.method {
            TerminalMethod::Create => json!({"terminalId":"term"}),
            TerminalMethod::Output => json!({"output":"hello","truncated":false}),
            TerminalMethod::WaitForExit => json!({"exitCode":0}),
            TerminalMethod::Kill | TerminalMethod::Release => json!({}),
        }))
    }
}

struct PipeWriter(Sender<Vec<u8>>, Vec<u8>);

impl Write for PipeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.1.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0
            .send(std::mem::take(&mut self.1))
            .map_err(|_| io::ErrorKind::BrokenPipe.into())
    }
}

struct ScriptedAgent {
    to_client: Sender<Vec<u8>>,
    from_client: Receiver<Vec<u8>>,
}

impl ScriptedAgent {
    fn pipes() -> (Self, PipeReader, PipeWriter) {
        let (to_client, input) = mpsc::channel();
        let (output, from_client) = mpsc::channel();
        (
            Self {
                to_client,
                from_client,
            },
            PipeReader(input, Cursor::default()),
            PipeWriter(output, Vec::new()),
        )
    }

    fn connect(handlers: impl ClientHandlers + 'static) -> (Self, Client) {
        let (agent, reader, writer) = Self::pipes();
        let client =
            Client::connect(reader, writer, handlers, ManualClock::new(), TIMEOUT).unwrap();
        (agent, client)
    }

    fn recv(&self) -> Value {
        let frame = self.from_client.recv_timeout(WAIT).unwrap();
        assert_eq!(frame.last(), Some(&b'\n'));
        assert!(!frame[..frame.len() - 1].contains(&b'\n'));
        serde_json::from_slice(&frame).unwrap()
    }

    fn send(&self, value: Value) {
        self.raw(format!("{value}\n").into_bytes());
    }

    fn raw(&self, bytes: Vec<u8>) {
        self.to_client.send(bytes).unwrap();
    }

    fn reply(&self, id: RequestId, result: Value) {
        self.send(json!({"jsonrpc":"2.0", "id":id.get(), "result":result}));
    }

    fn request(&self, id: Value, method: &str, params: Value) {
        self.send(json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}));
    }

    fn update(&self, session: &str, update: Value) {
        self.send(json!({"jsonrpc":"2.0", "method":"session/update",
            "params":{"sessionId":session, "update":update}}));
    }

    fn initialize(&self, client: &mut Client, agent_capabilities: Value) -> Value {
        let id = client.initialize().unwrap();
        let call = self.recv();
        assert_eq!(call["method"], "initialize");
        assert_eq!(call["id"], id.get());
        assert_eq!(call["params"]["protocolVersion"], 1);
        self.reply(
            id,
            json!({
                "protocolVersion":1, "agentCapabilities":agent_capabilities,
                "agentInfo":{"name":"scripted","version":"0"}, "authMethods":[]
            }),
        );
        assert!(matches!(event(client), Event::Initialized(reply) if reply == id));
        call["params"]["clientCapabilities"].clone()
    }

    fn new_session(&self, client: &mut Client, cwd: &Path, session: &str) {
        let id = client.new_session(cwd, &[]).unwrap();
        let call = self.recv();
        assert_eq!(call["id"], id.get());
        assert_eq!(call["method"], "session/new");
        assert_eq!(
            call["params"]["cwd"].as_str().unwrap(),
            cwd.to_str().unwrap()
        );
        assert_eq!(call["params"]["mcpServers"], json!([]));
        self.reply(id, json!({"sessionId": session, "configOptions":[]}));
        assert!(
            matches!(event(client), Event::SessionReady { request, session_id }
            if request == id && session_id == session)
        );
    }

    fn prompt(&self, client: &mut Client, session: &str) -> RequestId {
        let prompt = [json!({"type":"text","text":"a\nb"})];
        let id = client.prompt(session, &prompt).unwrap();
        let call = self.recv();
        assert_eq!(call["id"], id.get());
        assert_eq!(call["method"], "session/prompt");
        assert_eq!(call["params"]["sessionId"], session);
        assert_eq!(call["params"]["prompt"], json!(prompt));
        id
    }
}

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "axio-acp-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        fs::create_dir(path.join("cwd")).unwrap();
        fs::write(path.join("outside.txt"), "outside").unwrap();
        fs::write(path.join("cwd/inside.txt"), "fixture").unwrap();
        Self(path)
    }

    fn cwd(&self) -> PathBuf {
        self.0.join("cwd")
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn event(client: &mut Client) -> Event {
    client.next_event(WAIT).unwrap().expect("agent event")
}

fn permission() -> Value {
    json!({"sessionId":"s", "toolCall":{"toolCallId":"t","title":"Review"},
        "options":[{"optionId":"yes","name":"Allow once","kind":"allow_once"},
                   {"optionId":"no","name":"Reject once","kind":"reject_once"}]})
}

#[test]
fn initialize_new_and_stream_prompt_with_permission() {
    let workspace = Workspace::new();
    let (agent, mut client) = ScriptedAgent::connect(RecordingHandlers::default());
    let advertised = agent.initialize(
        &mut client,
        json!({
            "loadSession": true, "promptCapabilities":{"image":true},
            "sessionCapabilities":{"list":{}}, "_meta":{"test":true}
        }),
    );
    assert_eq!(advertised["fs"]["readTextFile"], true);
    assert_eq!(advertised["terminal"], true);
    let initialized = client.initialized().unwrap();
    assert!(initialized.supports(Capability::LoadSession));
    assert!(initialized.supports(Capability::Image));
    assert!(!initialized.supports(Capability::Audio));
    assert_eq!(
        initialized.capabilities()["sessionCapabilities"]["list"],
        json!({})
    );
    assert_eq!(initialized.metadata()["agentInfo"]["name"], "scripted");

    agent.new_session(&mut client, &workspace.cwd(), "s");
    let prompt = agent.prompt(&mut client, "s");
    let updates = [
        (
            UpdateKind::Plan,
            json!({"sessionUpdate":"plan","entries":[]}),
        ),
        (
            UpdateKind::AgentMessage,
            json!({"sessionUpdate":"agent_message_chunk",
            "content":{"type":"text","text":"one"}}),
        ),
        (
            UpdateKind::ToolCall,
            json!({"sessionUpdate":"tool_call","toolCallId":"t","title":"Review"}),
        ),
    ];
    for (_, update) in &updates {
        agent.update("s", update.clone());
    }
    // The same numerical ID can be in flight in both directions.
    let permission_id = json!(prompt.get());
    agent.request(
        permission_id.clone(),
        "session/request_permission",
        permission(),
    );
    for (kind, raw) in updates {
        assert!(matches!(event(&mut client), Event::Update(update)
            if update.session_id == "s" && update.kind == kind && update.payload == raw));
    }
    let Event::PermissionRequested(request) = event(&mut client) else {
        panic!("expected permission request");
    };
    client
        .resolve_permission(request.id(), PermissionDecision::Select("yes".into()))
        .unwrap();
    assert_eq!(
        agent.recv(),
        json!({"jsonrpc":"2.0","id":permission_id,"result":{
            "outcome":{"outcome":"selected","optionId":"yes"}
        }})
    );
    agent.update(
        "s",
        json!({"sessionUpdate":"tool_call_update","toolCallId":"t","status":"completed"}),
    );
    agent.reply(prompt, json!({"stopReason":"end_turn"}));
    assert!(
        matches!(event(&mut client), Event::Update(update) if update.kind == UpdateKind::ToolCallUpdate)
    );
    assert!(
        matches!(event(&mut client), Event::PromptFinished { request, reason: StopReason::EndTurn, .. }
        if request == prompt)
    );
}

#[test]
fn cancel_replies_to_pending_and_late_permissions_and_keeps_updates() {
    let workspace = Workspace::new();
    let (agent, mut client) = ScriptedAgent::connect(RecordingHandlers::default());
    agent.initialize(&mut client, json!({}));
    agent.new_session(&mut client, &workspace.cwd(), "s");
    let prompt = agent.prompt(&mut client, "s");
    agent.request(json!("asking"), "session/request_permission", permission());
    let Event::PermissionRequested(request) = event(&mut client) else {
        panic!("expected permission request");
    };

    client.cancel("s").unwrap();
    assert_eq!(
        agent.recv(),
        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"s"}})
    );
    assert_eq!(
        agent.recv()["result"]["outcome"],
        json!({"outcome":"cancelled"})
    );
    assert!(matches!(
        client.resolve_permission(request.id(), PermissionDecision::Select("yes".into())),
        Err(Error::UnknownPermission)
    ));

    agent.request(json!("late"), "session/request_permission", permission());
    agent.update(
        "s",
        json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"stopped"}}),
    );
    agent.reply(prompt, json!({"stopReason":"cancelled"}));
    assert!(
        matches!(event(&mut client), Event::Update(update) if update.kind == UpdateKind::AgentThought)
    );
    assert_eq!(agent.recv()["id"], "late");
    assert!(
        matches!(event(&mut client), Event::PromptFinished { request, reason: StopReason::Cancelled, .. }
        if request == prompt)
    );
}

#[test]
fn maps_every_stop_reason() {
    let workspace = Workspace::new();
    let (agent, mut client) = ScriptedAgent::connect(DenyAll);
    agent.initialize(&mut client, json!({}));
    agent.new_session(&mut client, &workspace.cwd(), "s");
    for (wire, expected) in [
        ("end_turn", StopReason::EndTurn),
        ("max_tokens", StopReason::MaxTokens),
        ("max_turn_requests", StopReason::MaxTurnRequests),
        ("refusal", StopReason::Refusal),
        ("cancelled", StopReason::Cancelled),
    ] {
        let prompt = agent.prompt(&mut client, "s");
        agent.reply(prompt, json!({"stopReason":wire}));
        assert!(
            matches!(event(&mut client), Event::PromptFinished { request, reason, .. }
            if request == prompt && reason == expected)
        );
    }
}

#[test]
fn load_is_gated_by_the_agent_and_replays_before_session_ready() {
    let workspace = Workspace::new();
    let (agent, mut client) = ScriptedAgent::connect(DenyAll);
    agent.initialize(&mut client, json!({}));
    assert!(matches!(
        client.load_session("old", &workspace.cwd(), &[]),
        Err(Error::UnsupportedLoad)
    ));
    assert!(agent.from_client.try_recv().is_err());

    let (agent, mut client) = ScriptedAgent::connect(DenyAll);
    agent.initialize(&mut client, json!({"loadSession":true}));
    let load = client.load_session("old", &workspace.cwd(), &[]).unwrap();
    let call = agent.recv();
    assert_eq!(call["method"], "session/load");
    assert_eq!(call["params"]["sessionId"], "old");
    agent.update(
        "old",
        json!({"sessionUpdate":"user_message_chunk",
        "content":{"type":"text","text":"earlier"}}),
    );
    agent.reply(
        load,
        json!({"modes":{"currentModeId":"code","availableModes":[]}}),
    );
    assert!(matches!(event(&mut client), Event::Update(update)
        if update.session_id == "old" && update.kind == UpdateKind::UserMessage));
    assert!(
        matches!(event(&mut client), Event::SessionReady { request, session_id }
        if request == load && session_id == "old")
    );
    assert_eq!(
        client.session("old").unwrap().metadata["modes"]["currentModeId"],
        "code"
    );
}

#[test]
fn refuses_an_unsupported_version_and_optional_prompt_content() {
    let workspace = Workspace::new();
    let (agent, mut client) = ScriptedAgent::connect(DenyAll);
    let init = client.initialize().unwrap();
    assert_eq!(agent.recv()["params"]["protocolVersion"], 1);
    agent.reply(init, json!({"protocolVersion":2}));
    assert!(matches!(
        client.next_event(WAIT),
        Err(Error::UnsupportedVersion(2))
    ));

    let (agent, mut client) = ScriptedAgent::connect(DenyAll);
    agent.initialize(&mut client, json!({}));
    agent.new_session(&mut client, &workspace.cwd(), "s");
    assert!(matches!(
        client.prompt(
            "s",
            &[json!({"type":"image","data":"Zg==","mimeType":"image/png"})]
        ),
        Err(Error::UnsupportedContent(Capability::Image))
    ));
    assert!(agent.from_client.try_recv().is_err());
}

#[test]
fn correlates_out_of_order_replies_and_counts_skipped_frames() {
    let workspace = Workspace::new();
    let (agent, mut client) = ScriptedAgent::connect(DenyAll);
    agent.initialize(&mut client, json!({}));
    let first = client.new_session(&workspace.cwd(), &[]).unwrap();
    let second = client.new_session(&workspace.cwd(), &[]).unwrap();
    assert_eq!(agent.recv()["id"], first.get());
    assert_eq!(agent.recv()["id"], second.get());
    agent.raw(b"not-json\r\n".to_vec());
    agent.send(json!({"jsonrpc":"2.0","id":9000,"result":{}}));
    agent.send(json!({"jsonrpc":"2.0","method":"unknown/notification"}));
    agent.request(json!("probe"), "unknown/request", json!({}));
    agent.reply(second, json!({"sessionId":"second"}));
    agent.send(
        json!({"jsonrpc":"2.0","id":first.get(),"error":{"code":-32000,
        "message":"authentication required","data":{"method":"fixture"}}}),
    );
    assert!(
        matches!(event(&mut client), Event::SessionReady { request, session_id }
        if request == second && session_id == "second")
    );
    assert!(
        matches!(event(&mut client), Event::RequestFailed { request, error }
        if request == first && error.code == -32000 && error.data == Some(json!({"method":"fixture"})))
    );
    assert_eq!(
        agent.recv(),
        json!({"jsonrpc":"2.0","id":"probe",
        "error":{"code":-32601,"message":"method not found"}})
    );
    assert_eq!(client.stats().malformed, 1);
    assert_eq!(client.stats().unknown_replies, 1);
    assert_eq!(client.stats().unknown_notifications, 1);
}

#[test]
fn bounds_pending_requests_and_reuses_completed_capacity() {
    let workspace = Workspace::new();
    let (agent, mut client) = ScriptedAgent::connect(DenyAll);
    agent.initialize(&mut client, json!({}));
    let mut last = None;
    for _ in 0..MAX_PENDING_REQUESTS {
        last = Some(client.new_session(&workspace.cwd(), &[]).unwrap());
        let _ = agent.recv();
    }
    assert!(matches!(
        client.new_session(&workspace.cwd(), &[]),
        Err(Error::PendingLimit)
    ));
    agent.reply(last.unwrap(), json!({"sessionId":"last"}));
    assert!(matches!(event(&mut client), Event::SessionReady { .. }));
    assert!(client.new_session(&workspace.cwd(), &[]).is_ok());
}

#[test]
fn deny_all_advertises_no_io_and_chooses_a_reject_option() {
    let workspace = Workspace::new();
    let (agent, mut client) = ScriptedAgent::connect(DenyAll);
    let capabilities = agent.initialize(&mut client, json!({}));
    assert_eq!(capabilities["fs"]["readTextFile"], false);
    assert_eq!(capabilities["fs"]["writeTextFile"], false);
    assert_eq!(capabilities["terminal"], false);
    agent.new_session(&mut client, &workspace.cwd(), "s");
    let prompt = agent.prompt(&mut client, "s");
    agent.request(json!(32), "session/request_permission", permission());
    agent.request(
        json!(33),
        "fs/read_text_file",
        json!({"sessionId":"s",
        "path":workspace.cwd().join("inside.txt")}),
    );
    agent.request(
        json!(34),
        "terminal/create",
        json!({"sessionId":"s","command":"fixture"}),
    );
    agent.reply(prompt, json!({"stopReason":"end_turn"}));
    assert!(matches!(event(&mut client), Event::PromptFinished { .. }));
    assert_eq!(agent.recv()["result"]["outcome"]["optionId"], "no");
    assert_eq!(agent.recv()["error"]["code"], -32601);
    assert_eq!(agent.recv()["error"]["code"], -32601);
}

#[test]
fn gates_file_callbacks_by_session_and_canonical_cwd() {
    let workspace = Workspace::new();
    let handlers = RecordingHandlers::default();
    let records = handlers.files.clone();
    let (agent, mut client) = ScriptedAgent::connect(handlers);
    agent.initialize(&mut client, json!({}));
    let cwd = workspace.cwd();
    agent.new_session(&mut client, &cwd, "s");
    let request = agent.prompt(&mut client, "s");

    for (id, path) in [
        (61, workspace.0.join("outside.txt")),
        (62, cwd.join("../outside.txt")),
    ] {
        agent.request(
            json!(id),
            "fs/read_text_file",
            json!({"sessionId":"s",
            "path":path, "line":2, "limit":1}),
        );
    }
    agent.request(
        json!(63),
        "fs/write_text_file",
        json!({"sessionId":"s",
        "path":cwd.join("../out-new.txt"), "content":"updated"}),
    );
    agent.request(
        json!(64),
        "fs/read_text_file",
        json!({"sessionId":"other",
        "path":cwd.join("inside.txt"), "line":2, "limit":1}),
    );
    agent.request(
        json!(65),
        "fs/read_text_file",
        json!({"sessionId":"s",
        "path":cwd.join("inside.txt"), "line":2, "limit":1}),
    );
    agent.request(
        json!(66),
        "fs/write_text_file",
        json!({"sessionId":"s",
        "path":cwd.join("new.txt"), "content":"updated"}),
    );
    agent.request(
        json!(67),
        "fs/write_text_file",
        json!({"sessionId":"s","path":cwd.join("inside.txt"),"content":"updated"}),
    );
    agent.reply(request, json!({"stopReason":"end_turn"}));
    assert!(matches!(event(&mut client), Event::PromptFinished { .. }));
    for (id, code) in [(61, -1), (62, -1), (63, -1), (64, -32002)] {
        let reply = agent.recv();
        assert_eq!(reply["id"], id);
        assert_eq!(reply["error"]["code"], code);
    }
    assert_eq!(agent.recv()["result"], json!({"content":"draft"}));
    assert_eq!(agent.recv()["result"], json!({}));
    assert_eq!(agent.recv()["result"], json!({}));
    assert_eq!(fs::read_to_string(cwd.join("new.txt")).unwrap(), "updated");
    assert_eq!(
        fs::read_to_string(cwd.join("inside.txt")).unwrap(),
        "updated"
    );
    assert_eq!(
        *records.lock().unwrap(),
        [
            cwd.join("inside.txt").canonicalize().unwrap(),
            cwd.canonicalize().unwrap().join("new.txt"),
            cwd.join("inside.txt").canonicalize().unwrap(),
        ]
    );
}

#[cfg(unix)]
#[test]
fn resolves_symlinks_before_access_including_parent_traversal_and_dangling_links() {
    use std::os::unix::fs::symlink;
    let workspace = Workspace::new();
    let cwd = workspace.cwd();
    fs::create_dir(workspace.0.join("outside")).unwrap();
    symlink(workspace.0.join("outside"), cwd.join("link")).unwrap();
    symlink(workspace.0.join("outside.txt"), cwd.join("direct")).unwrap();
    symlink(workspace.0.join("missing"), cwd.join("dangling")).unwrap();
    symlink(cwd.join("inside.txt"), cwd.join("inside-link")).unwrap();

    let handlers = RecordingHandlers::default();
    let records = handlers.files.clone();
    let (agent, mut client) = ScriptedAgent::connect(handlers);
    agent.initialize(&mut client, json!({}));
    agent.new_session(&mut client, &cwd, "s");
    let prompt = agent.prompt(&mut client, "s");

    for (id, path) in [
        (71, "link/../outside.txt"),
        (72, "link/out-new"),
        (73, "direct"),
        (74, "dangling"),
    ] {
        agent.request(
            json!(id),
            "fs/write_text_file",
            json!({"sessionId":"s",
            "path":cwd.join(path), "content":"updated"}),
        );
    }
    agent.request(
        json!(75),
        "fs/read_text_file",
        json!({"sessionId":"s",
        "path":cwd.join("inside-link"), "line":2, "limit":1}),
    );
    agent.reply(prompt, json!({"stopReason":"end_turn"}));
    assert!(matches!(event(&mut client), Event::PromptFinished { .. }));
    for (id, code) in [(71, -1), (72, -1), (73, -1), (74, -32002)] {
        let reply = agent.recv();
        assert_eq!(reply["id"], id);
        assert_eq!(reply["error"]["code"], code);
    }
    assert_eq!(agent.recv()["result"]["content"], "draft");
    assert_eq!(
        *records.lock().unwrap(),
        [cwd.join("inside.txt").canonicalize().unwrap()]
    );
}

#[test]
fn routes_all_terminal_requests_to_the_opted_in_handler() {
    let workspace = Workspace::new();
    let (agent, mut client) = ScriptedAgent::connect(RecordingHandlers::default());
    agent.initialize(&mut client, json!({}));
    agent.new_session(&mut client, &workspace.cwd(), "s");
    let prompt = agent.prompt(&mut client, "s");
    let methods = [
        (
            "terminal/create",
            json!({"sessionId":"s","command":"fixture"}),
            json!({"terminalId":"term"}),
        ),
        (
            "terminal/output",
            json!({"sessionId":"s","terminalId":"term"}),
            json!({"output":"hello","truncated":false}),
        ),
        (
            "terminal/wait_for_exit",
            json!({"sessionId":"s","terminalId":"term"}),
            json!({"exitCode":0}),
        ),
        (
            "terminal/kill",
            json!({"sessionId":"s","terminalId":"term"}),
            json!({}),
        ),
        (
            "terminal/release",
            json!({"sessionId":"s","terminalId":"term"}),
            json!({}),
        ),
    ];
    for (method, params, _) in &methods {
        agent.request(json!(method), method, params.clone());
    }
    agent.reply(prompt, json!({"stopReason":"end_turn"}));
    assert!(matches!(event(&mut client), Event::PromptFinished { .. }));
    for (method, _, result) in methods {
        assert_eq!(
            agent.recv(),
            json!({"jsonrpc":"2.0","id":method,"result":result})
        );
    }
}

#[test]
fn oversized_line_resyncs_and_counts_as_malformed() {
    let (agent, mut client) = ScriptedAgent::connect(DenyAll);
    let init = client.initialize().unwrap();
    let _ = agent.recv();
    agent.raw(vec![b'x'; MAX_LINE_BYTES + 1]);
    agent.raw(b"\n".to_vec());
    agent.reply(init, json!({"protocolVersion":1}));
    assert!(matches!(event(&mut client), Event::Initialized(id) if id == init));
    assert_eq!(client.stats().malformed, 1);
}

#[test]
fn reports_partial_eof_after_a_stream_update() {
    let workspace = Workspace::new();
    let (agent, mut client) = ScriptedAgent::connect(DenyAll);
    agent.initialize(&mut client, json!({}));
    agent.new_session(&mut client, &workspace.cwd(), "s");
    agent.prompt(&mut client, "s");
    agent.update(
        "s",
        json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"half"}}),
    );
    agent.raw(b"{\"jsonrpc\"".to_vec());
    drop(agent.to_client);
    assert!(matches!(event(&mut client), Event::Update(_)));
    assert!(matches!(
        client.next_event(WAIT),
        Err(Error::UnexpectedEof { partial: true })
    ));
}

struct FakeProcess {
    crashed: Arc<AtomicBool>,
    killed: Arc<AtomicBool>,
}

impl AgentProcess for FakeProcess {
    fn try_wait(&mut self) -> io::Result<Option<ProcessExit>> {
        Ok(self.crashed.load(Ordering::Relaxed).then_some(ProcessExit {
            success: false,
            code: Some(23),
        }))
    }

    fn terminate(&mut self) {
        self.killed.store(true, Ordering::Relaxed);
    }
}

struct FakeSpawner(Option<SpawnedAgent>);

impl SpawnAgent for FakeSpawner {
    fn spawn(&mut self) -> io::Result<SpawnedAgent> {
        Ok(self.0.take().unwrap())
    }
}

#[test]
fn reports_child_crash_mid_prompt_and_terminates_owned_child() {
    let workspace = Workspace::new();
    let (agent, reader, writer) = ScriptedAgent::pipes();
    let crashed = Arc::new(AtomicBool::new(false));
    let killed = Arc::new(AtomicBool::new(false));
    let child = FakeProcess {
        crashed: crashed.clone(),
        killed: killed.clone(),
    };
    let mut spawner = FakeSpawner(Some(SpawnedAgent::new(reader, writer, child)));
    let mut client = Client::spawn(&mut spawner, DenyAll, ManualClock::new(), TIMEOUT).unwrap();
    agent.initialize(&mut client, json!({}));
    agent.new_session(&mut client, &workspace.cwd(), "s");
    agent.prompt(&mut client, "s");
    agent.update(
        "s",
        json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"half"}}),
    );
    assert!(matches!(event(&mut client), Event::Update(_)));
    crashed.store(true, Ordering::Relaxed);
    drop(agent.to_client);
    assert!(matches!(
        client.next_event(WAIT),
        Err(Error::ChildCrashed(ProcessExit { code: Some(23), .. }))
    ));
    assert!(killed.load(Ordering::Relaxed));
}

#[test]
fn timeout_uses_the_clock_and_kills_the_agent_without_sleeping() {
    let (agent, reader, writer) = ScriptedAgent::pipes();
    let killed = Arc::new(AtomicBool::new(false));
    let child = FakeProcess {
        crashed: Arc::default(),
        killed: killed.clone(),
    };
    let mut spawner = FakeSpawner(Some(SpawnedAgent::new(reader, writer, child)));
    let clock = ManualClock::new();
    let mut client = Client::spawn(&mut spawner, DenyAll, clock.clone(), TIMEOUT).unwrap();
    let request = client.initialize().unwrap();
    let _ = agent.recv();
    assert!(client.next_event(Duration::ZERO).unwrap().is_none());
    clock.advance(TIMEOUT);
    assert!(matches!(client.next_event(Duration::ZERO), Err(Error::Timeout(id)) if id == request));
    assert!(killed.load(Ordering::Relaxed));
}

#[test]
fn drop_terminates_a_running_child() {
    let (_agent, reader, writer) = ScriptedAgent::pipes();
    let killed = Arc::new(AtomicBool::new(false));
    let child = FakeProcess {
        crashed: Arc::default(),
        killed: killed.clone(),
    };
    let mut spawner = FakeSpawner(Some(SpawnedAgent::new(reader, writer, child)));
    let client = Client::spawn(&mut spawner, DenyAll, ManualClock::new(), TIMEOUT).unwrap();
    drop(client);
    assert!(killed.load(Ordering::Relaxed));
}

#[test]
fn late_permission_decision_cannot_select_for_a_reused_wire_id() {
    let workspace = Workspace::new();
    let (agent, mut client) = ScriptedAgent::connect(RecordingHandlers::default());
    agent.initialize(&mut client, json!({}));
    agent.new_session(&mut client, &workspace.cwd(), "s");
    agent.prompt(&mut client, "s");
    agent.request(json!(5), "session/request_permission", permission());
    let Event::PermissionRequested(first) = event(&mut client) else {
        panic!("expected permission request");
    };
    client
        .resolve_permission(first.id(), PermissionDecision::Deny)
        .unwrap();
    assert_eq!(agent.recv()["result"]["outcome"]["optionId"], "no");

    agent.request(json!(5), "session/request_permission", permission());
    let Event::PermissionRequested(next) = event(&mut client) else {
        panic!("expected permission request");
    };
    assert!(matches!(
        client.resolve_permission(first.id(), PermissionDecision::Select("yes".into())),
        Err(Error::UnknownPermission),
    ));
    client
        .resolve_permission(next.id(), PermissionDecision::Deny)
        .unwrap();
    assert_eq!(agent.recv()["result"]["outcome"]["optionId"], "no");
}

#[test]
fn detects_child_crash_when_stdout_remains_open() {
    let (agent, reader, writer) = ScriptedAgent::pipes();
    let crashed = Arc::new(AtomicBool::new(false));
    let child = FakeProcess {
        crashed: crashed.clone(),
        killed: Arc::default(),
    };
    let mut spawner = FakeSpawner(Some(SpawnedAgent::new(reader, writer, child)));
    let mut client = Client::spawn(&mut spawner, DenyAll, ManualClock::new(), TIMEOUT).unwrap();
    client.initialize().unwrap();
    let _ = agent.recv();
    crashed.store(true, Ordering::Relaxed);
    assert!(matches!(
        client.next_event(WAIT),
        Err(Error::ChildCrashed(ProcessExit { code: Some(23), .. }))
    ));
}

#[test]
fn deferred_terminal_wait_keeps_cancel_and_other_terminal_requests_live() {
    struct DeferredWait;
    impl ClientHandlers for DeferredWait {
        fn capabilities(&self) -> ClientCapabilities {
            ClientCapabilities {
                terminal: true,
                ..ClientCapabilities::default()
            }
        }

        fn terminal(&mut self, request: &TerminalRequest) -> Option<Result<Value, RpcError>> {
            match request.method {
                TerminalMethod::WaitForExit => None,
                TerminalMethod::Kill => Some(Ok(json!({}))),
                _ => panic!("unexpected terminal request"),
            }
        }
    }

    let workspace = Workspace::new();
    let (agent, mut client) = ScriptedAgent::connect(DeferredWait);
    agent.initialize(&mut client, json!({}));
    agent.new_session(&mut client, &workspace.cwd(), "s");
    let prompt = agent.prompt(&mut client, "s");
    let params = json!({"sessionId":"s","terminalId":"term"});
    agent.request(json!("wait"), "terminal/wait_for_exit", params.clone());
    let Event::TerminalRequested(wait) = event(&mut client) else {
        panic!("expected deferred terminal wait");
    };

    client.cancel("s").unwrap();
    assert_eq!(agent.recv()["method"], "session/cancel");
    agent.request(json!("kill"), "terminal/kill", params);
    agent.update(
        "s",
        json!({"sessionUpdate":"tool_call_update","toolCallId":"t","status":"failed"}),
    );
    assert!(matches!(event(&mut client), Event::Update(_)));
    assert_eq!(agent.recv()["id"], "kill");
    client
        .resolve_terminal(wait.id(), Ok(json!({"signal":"SIGTERM"})))
        .unwrap();
    assert_eq!(
        agent.recv(),
        json!({"jsonrpc":"2.0","id":"wait","result":{"signal":"SIGTERM"}})
    );
    agent.reply(prompt, json!({"stopReason":"cancelled"}));
    assert!(matches!(
        event(&mut client),
        Event::PromptFinished {
            reason: StopReason::Cancelled,
            ..
        }
    ));
}

#[path = "review_tests.rs"]
mod review_tests;
