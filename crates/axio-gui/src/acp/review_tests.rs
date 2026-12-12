use super::*;

fn with_clock(handlers: impl ClientHandlers + 'static) -> (ScriptedAgent, Client, ManualClock) {
    let (agent, reader, writer) = ScriptedAgent::pipes();
    let clock = ManualClock::new();
    let client = Client::connect(reader, writer, handlers, clock.clone(), TIMEOUT).unwrap();
    (agent, client, clock)
}

#[test]
fn prompt_idle_deadline_renews_on_updates_for_its_session() {
    let workspace = Workspace::new();
    let (agent, mut client, clock) = with_clock(DenyAll);
    agent.initialize(&mut client, json!({}));
    agent.new_session(&mut client, &workspace.cwd(), "s");
    agent.new_session(&mut client, &workspace.cwd(), "other");
    let prompt = agent.prompt(&mut client, "s");
    let chunk =
        json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"chunk"}});
    for _ in 0..3 {
        clock.advance(TIMEOUT - Duration::from_secs(1));
        agent.update("s", chunk.clone());
        assert!(matches!(event(&mut client), Event::Update(_)));
    }
    clock.advance(TIMEOUT - Duration::from_secs(1));
    agent.update("other", chunk);
    assert!(matches!(event(&mut client), Event::Update(_)));
    clock.advance(Duration::from_secs(1));
    assert!(matches!(client.next_event(Duration::ZERO), Err(Error::Timeout(id)) if id == prompt));
}

#[test]
fn setup_deadlines_stay_hard_even_during_load_replay() {
    let workspace = Workspace::new();
    for method in ["initialize", "session/new", "session/load"] {
        let (agent, mut client, clock) = with_clock(DenyAll);
        let request = if method == "initialize" {
            client.initialize().unwrap()
        } else {
            agent.initialize(&mut client, json!({"loadSession":true}));
            if method == "session/new" {
                client.new_session(&workspace.cwd(), &[]).unwrap()
            } else {
                client.load_session("s", &workspace.cwd(), &[]).unwrap()
            }
        };
        assert_eq!(agent.recv()["method"], method);
        if method == "session/load" {
            clock.advance(TIMEOUT - Duration::from_secs(1));
            agent.update(
                "s",
                json!({"sessionUpdate":"user_message_chunk",
                "content":{"type":"text","text":"history"}}),
            );
            assert!(matches!(event(&mut client), Event::Update(_)));
            clock.advance(Duration::from_secs(1));
        } else {
            clock.advance(TIMEOUT);
        }
        assert!(
            matches!(client.next_event(Duration::ZERO), Err(Error::Timeout(id)) if id == request)
        );
    }
}

#[test]
fn deferred_permission_pauses_idle_timeout_until_reply() {
    let workspace = Workspace::new();
    let (agent, mut client, clock) = with_clock(RecordingHandlers::default());
    agent.initialize(&mut client, json!({}));
    agent.new_session(&mut client, &workspace.cwd(), "s");
    let prompt = agent.prompt(&mut client, "s");
    clock.advance(TIMEOUT - Duration::from_secs(2));
    agent.request(
        json!("permission"),
        "session/request_permission",
        permission(),
    );
    let Event::PermissionRequested(request) = event(&mut client) else {
        panic!("expected permission request");
    };

    clock.advance(2 * TIMEOUT);
    assert!(client.next_event(Duration::ZERO).unwrap().is_none());
    client
        .resolve_permission(request.id(), PermissionDecision::Select("yes".into()))
        .unwrap();
    assert_eq!(agent.recv()["result"]["outcome"]["optionId"], "yes");
    clock.advance(Duration::from_secs(1));
    assert!(client.next_event(Duration::ZERO).unwrap().is_none());
    clock.advance(Duration::from_secs(1));
    assert!(matches!(client.next_event(Duration::ZERO), Err(Error::Timeout(id)) if id == prompt));
}

#[test]
fn load_accepts_null_response() {
    let workspace = Workspace::new();
    let (agent, mut client) = ScriptedAgent::connect(DenyAll);
    agent.initialize(&mut client, json!({"loadSession":true}));
    let load = client.load_session("s", &workspace.cwd(), &[]).unwrap();
    assert_eq!(agent.recv()["method"], "session/load");
    agent.reply(load, Value::Null);
    assert!(
        matches!(event(&mut client), Event::SessionReady { request, session_id }
        if request == load && session_id == "s")
    );
    assert_eq!(client.session("s").unwrap().metadata, json!({}));
}

#[test]
fn rejects_oversized_file_before_callback() {
    let workspace = Workspace::new();
    let path = workspace.cwd().join("inside.txt");
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(MAX_LINE_BYTES as u64 + 1)
        .unwrap();
    let handlers = RecordingHandlers::default();
    let files = handlers.files.clone();
    let (agent, mut client) = ScriptedAgent::connect(handlers);
    agent.initialize(&mut client, json!({}));
    agent.new_session(&mut client, &workspace.cwd(), "s");
    let prompt = agent.prompt(&mut client, "s");
    agent.request(
        json!(2),
        "fs/read_text_file",
        json!({"sessionId":"s","path":path,"line":2,"limit":1}),
    );
    agent.reply(prompt, json!({"stopReason":"end_turn"}));
    assert!(matches!(event(&mut client), Event::PromptFinished { .. }));
    assert_eq!(agent.recv()["error"]["code"], -1);
    assert!(files.lock().unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn read_callback_keeps_the_open_file_when_the_directory_moves() {
    use std::os::unix::fs::symlink;

    struct MoveDirectory {
        parent: PathBuf,
        outside: PathBuf,
    }
    impl ClientHandlers for MoveDirectory {
        fn capabilities(&self) -> ClientCapabilities {
            ClientCapabilities {
                read_text_file: true,
                ..ClientCapabilities::default()
            }
        }

        fn read_text_file(&mut self, mut request: ReadFile<'_>) -> Result<String, RpcError> {
            fs::rename(&self.parent, self.parent.with_extension("old")).unwrap();
            symlink(&self.outside, &self.parent).unwrap();
            let mut content = String::new();
            request.file.read_to_string(&mut content).unwrap();
            Ok(content)
        }
    }

    let workspace = Workspace::new();
    let parent = workspace.cwd().join("dir");
    let outside = workspace.0.join("other");
    fs::create_dir(&parent).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(parent.join("note.txt"), "inside").unwrap();
    fs::write(outside.join("note.txt"), "outside").unwrap();
    let (agent, mut client) = ScriptedAgent::connect(MoveDirectory {
        parent: parent.clone(),
        outside,
    });
    agent.initialize(&mut client, json!({}));
    agent.new_session(&mut client, &workspace.cwd(), "s");
    let prompt = agent.prompt(&mut client, "s");
    agent.request(
        json!(3),
        "fs/read_text_file",
        json!({"sessionId":"s","path":parent.join("note.txt")}),
    );
    agent.reply(prompt, json!({"stopReason":"end_turn"}));
    assert!(matches!(event(&mut client), Event::PromptFinished { .. }));
    assert_eq!(agent.recv()["result"]["content"], "inside");
}

#[test]
fn cancel_request_replies_to_deferred_permission_and_terminal() {
    struct Deferred;
    impl ClientHandlers for Deferred {
        fn capabilities(&self) -> ClientCapabilities {
            ClientCapabilities {
                terminal: true,
                ..ClientCapabilities::default()
            }
        }
        fn request_permission(&mut self, _: &PermissionRequest) -> Option<PermissionDecision> {
            None
        }
        fn terminal(&mut self, _: &TerminalRequest) -> Option<Result<Value, RpcError>> {
            None
        }
    }

    let workspace = Workspace::new();
    let (agent, mut client) = ScriptedAgent::connect(Deferred);
    agent.initialize(&mut client, json!({}));
    agent.new_session(&mut client, &workspace.cwd(), "s");
    let prompt = agent.prompt(&mut client, "s");
    agent.request(
        json!(prompt.get()),
        "session/request_permission",
        permission(),
    );
    let Event::PermissionRequested(permission) = event(&mut client) else {
        panic!("expected deferred permission");
    };
    agent.request(
        json!("wait"),
        "terminal/wait_for_exit",
        json!({"sessionId":"s","terminalId":"t"}),
    );
    let Event::TerminalRequested(terminal) = event(&mut client) else {
        panic!("expected deferred terminal wait");
    };
    for (id, callback) in [
        (json!(prompt.get()), permission.id()),
        (json!("wait"), terminal.id()),
    ] {
        agent.send(json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":id}}));
        assert!(matches!(event(&mut client), Event::CallbackCancelled(id) if &id == callback));
        let reply = agent.recv();
        assert_eq!(reply["id"], id);
        assert_eq!(reply["error"]["code"], -32800);
    }
    assert!(matches!(
        client.resolve_permission(permission.id(), PermissionDecision::Deny),
        Err(Error::UnknownPermission)
    ));
    assert!(matches!(
        client.resolve_terminal(terminal.id(), Ok(json!({}))),
        Err(Error::UnknownTerminalRequest)
    ));
    agent.reply(prompt, json!({"stopReason":"end_turn"}));
    assert!(
        matches!(event(&mut client), Event::PromptFinished { request, .. } if request == prompt)
    );
}

#[test]
fn error_without_message_completes_the_request() {
    let (agent, mut client) = ScriptedAgent::connect(DenyAll);
    let init = client.initialize().unwrap();
    let _ = agent.recv();
    agent.send(
        json!({"jsonrpc":"2.0","id":init.get(),"error":{"code":-32000,"data":{"auth":true}}}),
    );
    assert!(
        matches!(client.next_event(Duration::from_millis(50)).unwrap(), Some(Event::RequestFailed { request, error })
        if request == init && error.code == -32000
            && error.message == "agent error without a message"
            && error.data == Some(json!({"auth":true})))
    );
    assert!(client.initialize().is_ok());
}

#[test]
fn zero_based_read_start_is_treated_as_first_line() {
    #[derive(Default)]
    struct ObserveLine(Arc<Mutex<Option<u32>>>);
    impl ClientHandlers for ObserveLine {
        fn capabilities(&self) -> ClientCapabilities {
            ClientCapabilities {
                read_text_file: true,
                ..ClientCapabilities::default()
            }
        }
        fn read_text_file(&mut self, request: ReadFile<'_>) -> Result<String, RpcError> {
            *self.0.lock().unwrap() = request.line;
            Ok("first".into())
        }
    }
    let workspace = Workspace::new();
    let handlers = ObserveLine::default();
    let line = handlers.0.clone();
    let (agent, mut client) = ScriptedAgent::connect(handlers);
    agent.initialize(&mut client, json!({}));
    agent.new_session(&mut client, &workspace.cwd(), "s");
    let prompt = agent.prompt(&mut client, "s");
    agent.request(
        json!(5),
        "fs/read_text_file",
        json!({"sessionId":"s",
        "path":workspace.cwd().join("inside.txt"),"line":0,"limit":1}),
    );
    agent.reply(prompt, json!({"stopReason":"end_turn"}));
    assert!(matches!(event(&mut client), Event::PromptFinished { .. }));
    assert_eq!(agent.recv()["result"]["content"], "first");
    assert_eq!(*line.lock().unwrap(), Some(1));
}

#[test]
fn gates_mcp_network_transports_for_new_and_load() {
    let workspace = Workspace::new();
    for (transport, capability) in [("http", Capability::McpHttp), ("sse", Capability::McpSse)] {
        let server =
            json!({"type":transport,"name":"fixture","url":"https://example.invalid","headers":[]});
        let (agent, mut client) = ScriptedAgent::connect(DenyAll);
        agent.initialize(&mut client, json!({"loadSession":true}));
        assert!(matches!(
            client.new_session(&workspace.cwd(), std::slice::from_ref(&server)),
            Err(Error::UnsupportedMcpTransport(refused)) if refused == capability
        ));
        assert!(matches!(
            client.load_session("s", &workspace.cwd(), std::slice::from_ref(&server)),
            Err(Error::UnsupportedMcpTransport(refused)) if refused == capability
        ));
        assert!(agent.from_client.try_recv().is_err());

        let (agent, mut client) = ScriptedAgent::connect(DenyAll);
        agent.initialize(
            &mut client,
            json!({"loadSession":true,"mcpCapabilities":{(transport):true}}),
        );
        client
            .new_session(&workspace.cwd(), std::slice::from_ref(&server))
            .unwrap();
        assert_eq!(
            agent.recv()["params"]["mcpServers"],
            json!([server.clone()])
        );
        client
            .load_session("s", &workspace.cwd(), std::slice::from_ref(&server))
            .unwrap();
        assert_eq!(agent.recv()["params"]["mcpServers"], json!([server]));
    }
}

#[test]
fn malformed_requests_reply_with_recovered_ids_and_keep_framing() {
    let (agent, mut client) = ScriptedAgent::connect(DenyAll);
    agent.initialize(&mut client, json!({}));
    agent
        .raw(b"{\"jsonrpc\":\"2.0\",\"id\":\"q\\u0031\",\"method\":\"bad\",\"params\":\n".to_vec());
    agent.send(json!({"jsonrpc":"1.0","id":7,"method":"bad"}));
    agent.send(json!({"jsonrpc":"2.0","id":8,"method":true}));
    let _ = client.next_event(Duration::from_millis(50)).unwrap();
    for (id, code) in [
        (json!("q1"), -32700),
        (json!(7), -32600),
        (json!(8), -32600),
    ] {
        let bytes = agent
            .from_client
            .recv_timeout(Duration::from_millis(100))
            .unwrap();
        let reply: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply["id"], id);
        assert_eq!(reply["error"]["code"], code);
    }
    assert_eq!(client.stats().malformed, 3);
}

#[test]
fn drains_a_frame_that_arrives_after_child_exit() {
    struct Exiting(Option<Sender<Vec<u8>>>);
    impl AgentProcess for Exiting {
        fn try_wait(&mut self) -> io::Result<Option<ProcessExit>> {
            if let Some(pipe) = self.0.take() {
                pipe.send(
                    b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1}}\n".to_vec(),
                )
                .unwrap();
            }
            Ok(Some(ProcessExit {
                success: false,
                code: Some(12),
            }))
        }
        fn terminate(&mut self) {}
    }
    let (agent, reader, writer) = ScriptedAgent::pipes();
    let mut spawner = FakeSpawner(Some(SpawnedAgent::new(
        reader,
        writer,
        Exiting(Some(agent.to_client)),
    )));
    let mut client = Client::spawn(&mut spawner, DenyAll, ManualClock::new(), TIMEOUT).unwrap();
    let init = client.initialize().unwrap();
    let _ = agent.from_client.recv_timeout(WAIT).unwrap();
    assert!(matches!(event(&mut client), Event::Initialized(request) if request == init));
    assert!(matches!(
        client.next_event(WAIT),
        Err(Error::ChildCrashed(ProcessExit { code: Some(12), .. }))
    ));
}

#[test]
fn assembles_split_frames_and_separates_coalesced_frames() {
    let workspace = Workspace::new();
    let (agent, mut client) = ScriptedAgent::connect(DenyAll);
    let init = client.initialize().unwrap();
    let _ = agent.recv();
    agent.raw(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"res".to_vec());
    agent.raw(b"ult\":{\"protocolVersion\":1}}\n".to_vec());
    assert!(matches!(event(&mut client), Event::Initialized(request) if request == init));
    agent.new_session(&mut client, &workspace.cwd(), "s");
    let prompt = agent.prompt(&mut client, "s");
    let update = json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s",
        "update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"chunk"}}}});
    let finish = json!({"jsonrpc":"2.0","id":prompt.get(),"result":{"stopReason":"end_turn"}});
    agent.raw(format!("{update}\n{finish}\n").into_bytes());
    assert!(matches!(event(&mut client), Event::Update(_)));
    assert!(
        matches!(event(&mut client), Event::PromptFinished { request, .. } if request == prompt)
    );
}

#[test]
fn full_writer_queue_waits_for_space() {
    struct Stall(Option<Sender<()>>, Receiver<()>);
    impl Write for Stall {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if let Some(started) = self.0.take() {
                let _ = started.send(());
                let _ = self.1.recv();
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let (started, writing) = mpsc::channel();
    let (release, paused) = mpsc::channel();
    let mut wire = Wire::connect(Cursor::new(Vec::new()), Stall(Some(started), paused)).unwrap();
    let msg = json!({"jsonrpc":"2.0","id":1,"result":{}});
    wire.send(&msg, WAIT).unwrap();
    writing.recv_timeout(WAIT).unwrap();
    for _ in 0..(2 * MAX_PENDING_REQUESTS + 1) {
        wire.send(&msg, WAIT).unwrap();
    }
    assert!(matches!(
        wire.send(&msg, Duration::from_millis(15)),
        Err(Error::Backpressure)
    ));
    let (done, completion) = mpsc::channel();
    let writer = std::thread::spawn(move || done.send(wire.send(&msg, WAIT)).unwrap());
    let early = completion.recv_timeout(Duration::from_millis(30));
    release.send(()).unwrap();
    assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
    completion.recv_timeout(WAIT).unwrap().unwrap();
    writer.join().unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn command_drop_terminates_the_grandchild() {
    use std::process::{Command, Stdio};
    let workspace = Workspace::new();
    let pidfile = workspace.cwd().join("grandchild.pid");
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(
            r#"read -r request; /bin/sh -c '
        printf "%s\n" "$$" > "$1"
        printf "%s\n" "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1}}"
        exec sleep 20
    ' fixture "$1" & wait"#,
        )
        .arg("fixture")
        .arg(&pidfile);
    let mut client = Client::spawn(&mut command, DenyAll, ManualClock::new(), TIMEOUT).unwrap();
    let init = client.initialize().unwrap();
    assert!(matches!(event(&mut client), Event::Initialized(id) if id == init));
    let pid = fs::read_to_string(pidfile).unwrap();
    let pid = pid.trim();
    assert!(pid.parse::<u32>().is_ok_and(|n| n > 1));
    drop(client);
    let start = Instant::now();
    let gone = loop {
        let output = Command::new("/bin/ps")
            .args(["-o", "stat=", "-p", pid])
            .output()
            .unwrap();
        // Containers may keep an exited child as a zombie until PID 1 reaps it.
        if !output.status.success()
            || String::from_utf8_lossy(&output.stdout)
                .trim_start()
                .starts_with('Z')
        {
            break true;
        }
        if start.elapsed() >= Duration::from_millis(500) {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", pid])
                .stderr(Stdio::null())
                .status();
            break false;
        }
    };
    assert!(gone, "the grandchild survived client drop");
}

#[cfg(unix)]
#[test]
fn create_does_not_follow_a_link_planted_after_path_resolution() {
    use std::os::unix::fs::symlink;
    let workspace = Workspace::new();
    let cwd = workspace.cwd().canonicalize().unwrap();
    let outside = workspace.0.join("outside.txt");
    let path = cwd.join("new.txt");
    let target = files::Target::resolve(&path, &cwd, true).unwrap();
    symlink(&outside, &path).unwrap();
    assert!(matches!(
        target.open(&cwd),
        Err(RpcError { code: -32002, .. })
    ));
    assert_eq!(fs::read_to_string(outside).unwrap(), "outside");
}

#[test]
fn malformed_cancellation_does_not_match_a_null_wire_id() {
    let workspace = Workspace::new();
    let (agent, mut client) = ScriptedAgent::connect(RecordingHandlers::default());
    agent.initialize(&mut client, json!({}));
    agent.new_session(&mut client, &workspace.cwd(), "s");
    let prompt = agent.prompt(&mut client, "s");
    agent.request(Value::Null, "session/request_permission", permission());
    let Event::PermissionRequested(permission) = event(&mut client) else {
        panic!("expected deferred permission");
    };
    agent.send(json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{}}));
    agent.update(
        "s",
        json!({"sessionUpdate":"agent_message_chunk",
        "content":{"type":"text","text":"still pending"}}),
    );
    assert!(matches!(event(&mut client), Event::Update(_)));
    assert_eq!(client.stats().malformed, 1);
    client
        .resolve_permission(permission.id(), PermissionDecision::Deny)
        .unwrap();
    assert_eq!(agent.recv()["result"]["outcome"]["optionId"], "no");
    agent.reply(prompt, json!({"stopReason":"end_turn"}));
    assert!(matches!(event(&mut client), Event::PromptFinished { .. }));
}

#[cfg(unix)]
#[test]
fn file_open_rechecks_a_swapped_ancestor_and_creates_nothing_outside() {
    use std::os::unix::fs::symlink;
    let workspace = Workspace::new();
    let cwd = workspace.cwd().canonicalize().unwrap();
    let inside = cwd.join("parent");
    let outside = workspace.0.join("outside");
    for directory in [&inside, &outside] {
        fs::create_dir_all(directory.join("dir")).unwrap();
        fs::write(directory.join("dir/file.txt"), "fixture").unwrap();
    }

    let existing = files::Target::resolve(&inside.join("dir/file.txt"), &cwd, true).unwrap();
    let new = files::Target::resolve(&inside.join("dir/new.txt"), &cwd, true).unwrap();
    fs::rename(&inside, cwd.join("renamed")).unwrap();
    symlink(&outside, &inside).unwrap();

    assert!(matches!(
        existing.open(&cwd),
        Err(RpcError { code: -1, .. })
    ));
    assert!(matches!(new.open(&cwd), Err(RpcError { code: -1, .. })));
    assert_eq!(
        fs::read_to_string(outside.join("dir/file.txt")).unwrap(),
        "fixture"
    );
    assert!(!outside.join("dir/new.txt").exists());
}

#[test]
fn read_handle_stays_bounded_if_the_file_grows_after_open() {
    struct GrownFile {
        budget: u64,
    }
    impl ClientHandlers for GrownFile {
        fn capabilities(&self) -> ClientCapabilities {
            ClientCapabilities {
                read_text_file: true,
                ..ClientCapabilities::default()
            }
        }

        fn read_text_file(&mut self, mut request: ReadFile<'_>) -> Result<String, RpcError> {
            assert_eq!(request.max_bytes, self.budget);
            OpenOptions::new()
                .write(true)
                .open(request.path)
                .unwrap()
                .set_len(request.max_bytes + 1)
                .unwrap();
            let bytes = io::copy(&mut request.file, &mut io::sink()).unwrap();
            assert_eq!(bytes, request.max_bytes);
            Ok("bounded".into())
        }
    }

    use std::fs::OpenOptions;
    let workspace = Workspace::new();
    let id = json!("read\nfixture");
    let envelope = json!({"jsonrpc":"2.0","id":id,"result":{"content":""}}).to_string();
    let (agent, mut client) = ScriptedAgent::connect(GrownFile {
        budget: (MAX_LINE_BYTES - envelope.len()) as u64,
    });
    agent.initialize(&mut client, json!({}));
    agent.new_session(&mut client, &workspace.cwd(), "s");
    let prompt = agent.prompt(&mut client, "s");
    agent.request(
        id,
        "fs/read_text_file",
        json!({"sessionId":"s","path":workspace.cwd().join("inside.txt")}),
    );
    agent.reply(prompt, json!({"stopReason":"end_turn"}));
    assert!(matches!(event(&mut client), Event::PromptFinished { .. }));
    assert_eq!(agent.recv()["result"]["content"], "bounded");
}

#[test]
fn terminal_handler_receives_session_context_and_owns_cwd_policy() {
    struct TerminalPolicy(PathBuf, PathBuf);
    impl ClientHandlers for TerminalPolicy {
        fn capabilities(&self) -> ClientCapabilities {
            ClientCapabilities {
                terminal: true,
                ..ClientCapabilities::default()
            }
        }
        fn terminal(&mut self, request: &TerminalRequest) -> Option<Result<Value, RpcError>> {
            assert_eq!(request.session_cwd, self.0);
            assert_eq!(request.params["cwd"], json!(self.1));
            Some(Err(RpcError::new(
                -1,
                "terminal policy refused the directory",
            )))
        }
    }

    let workspace = Workspace::new();
    let cwd = workspace.cwd();
    let outside = workspace.0.clone();
    let (agent, mut client) =
        ScriptedAgent::connect(TerminalPolicy(cwd.canonicalize().unwrap(), outside.clone()));
    agent.initialize(&mut client, json!({}));
    agent.new_session(&mut client, &cwd, "s");
    let prompt = agent.prompt(&mut client, "s");
    agent.request(
        json!("terminal"),
        "terminal/create",
        json!({"sessionId":"s","command":"fixture","cwd":outside}),
    );
    agent.reply(prompt, json!({"stopReason":"end_turn"}));
    assert!(matches!(event(&mut client), Event::PromptFinished { .. }));
    assert_eq!(
        agent.recv()["error"]["message"],
        "terminal policy refused the directory"
    );
}
