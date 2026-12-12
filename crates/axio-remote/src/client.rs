use crate::ThreadView;
use axio_protocol::{self as wire, Frame, method};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const FIRST_RETRY: u64 = 1000;
const MAX_RETRY: u64 = 30_000;
const PING_INTERVAL: u64 = 15_000;
const REPLY_DEADLINE: u64 = 10_000;
const TEXT_INTERVAL: u64 = 34;
const PAGE: u32 = 40;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Connection {
    Paused,
    Connecting,
    Online,
    Offline { retry_at: u64 },
    Incompatible,
}

#[derive(Debug)]
pub enum Input {
    Frame(Frame),
    /// Monotonic milliseconds from the driver or a fake clock.
    Tick(u64),
    Command(Command),
    TransportUp,
    TransportDown(String),
    UnsupportedVersion(u32),
    Cached {
        session: String,
        view: Box<ThreadView>,
    },
}

#[derive(Clone, Debug)]
pub enum Command {
    Foreground,
    Background,
    List,
    MoreThreads,
    Open(String),
    Close(String),
    Older(String),
    Send {
        session: String,
        id: String,
        text: String,
        input: wire::InputKind,
    },
    Cancel(String),
    Answer {
        session: String,
        answer: wire::PermissionParams,
    },
    EndQuestion {
        session: String,
        id: String,
        tool_call_id: String,
        cause: wire::Unanswered,
    },
    Projects,
    New(wire::NewParams),
    Forget,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Connection(Connection),
    Disconnected(String),
    Error(String),
    RpcError {
        method: &'static str,
        error: wire::RpcError,
    },
    ThreadsChanged,
    ThreadChanged {
        session: String,
        from_item: usize,
    },
    Question {
        session: String,
        question: Box<wire::Question>,
    },
    QuestionResolved {
        session: String,
        resolution: wire::PermissionResolved,
    },
    TurnEnded {
        session: String,
        stop: String,
        unsent: Vec<String>,
    },
    PromptAccepted {
        session: String,
        id: String,
        turn: String,
    },
    Steered {
        session: String,
        id: String,
    },
    Projects(Vec<wire::Project>),
    NewSession(wire::NewResult),
    Forgotten,
}

#[derive(Debug, PartialEq)]
pub enum Output {
    Connect,
    Disconnect,
    Send(Frame),
    Event(Event),
    WakeAt(Option<u64>),
    SaveThread {
        session: String,
        view: Box<ThreadView>,
    },
}

#[derive(Clone)]
enum Pending {
    Hello,
    Ping,
    List {
        more: bool,
    },
    Attach(wire::AttachParams),
    History {
        params: wire::HistoryParams,
        epoch: String,
    },
    Prompt {
        session: String,
        id: String,
    },
    Steer {
        session: String,
        id: String,
    },
    Permission(wire::PermissionParams),
    Plain(&'static str),
}

impl Pending {
    fn method(&self) -> &'static str {
        match self {
            Self::Hello => method::INITIALIZE,
            Self::Ping => method::PING,
            Self::List { .. } => method::LIST,
            Self::Attach(_) => method::ATTACH,
            Self::History { .. } => method::HISTORY,
            Self::Prompt { .. } => method::PROMPT,
            Self::Steer { .. } => method::STEER,
            Self::Permission(_) => method::PERMISSION,
            Self::Plain(method) => method,
        }
    }
}

enum Outbox {
    Prompt(wire::PromptParams),
    Steer(wire::SteerParams),
}

impl Outbox {
    fn matches(&self, session: &str, id: &str) -> bool {
        match self {
            Self::Prompt(p) => p.session_id == session && p.client_message_id == id,
            Self::Steer(p) => p.session_id == session && p.client_message_id == id,
        }
    }
}

pub struct Client {
    info: wire::Info,
    hello: Option<wire::InitializeResult>,
    connection: Connection,
    now: u64,
    next_id: u64,
    next_retry: u64,
    jitter: u64,
    timer: Option<u64>,
    deadline: Option<u64>,
    next_ping: Option<u64>,
    pending: BTreeMap<u64, Pending>,
    outbox: Vec<Outbox>,
    hidden_questions: BTreeMap<String, wire::Question>,
    dismissals: BTreeMap<String, wire::PermissionParams>,
    rows: BTreeMap<String, wire::SessionRow>,
    next_row: Option<String>,
    threads: BTreeMap<String, ThreadView>,
    wanted: BTreeSet<String>,
    attached: BTreeSet<String>,
    dirty: BTreeMap<String, usize>,
    flush_at: Option<u64>,
}

impl Client {
    /// A nonzero seed enables reconnect jitter. Use zero for exact replay.
    pub fn new(info: wire::Info, jitter_seed: u64) -> Self {
        Self {
            info,
            hello: None,
            connection: Connection::Paused,
            now: 0,
            next_id: 1,
            next_retry: FIRST_RETRY,
            jitter: jitter_seed,
            timer: None,
            deadline: None,
            next_ping: None,
            pending: BTreeMap::new(),
            outbox: Vec::new(),
            hidden_questions: BTreeMap::new(),
            dismissals: BTreeMap::new(),
            rows: BTreeMap::new(),
            next_row: None,
            threads: BTreeMap::new(),
            wanted: BTreeSet::new(),
            attached: BTreeSet::new(),
            dirty: BTreeMap::new(),
            flush_at: None,
        }
    }

    pub fn connection(&self) -> Connection {
        self.connection
    }

    pub fn hello(&self) -> Option<&wire::InitializeResult> {
        self.hello.as_ref()
    }

    pub fn rows(&self) -> &BTreeMap<String, wire::SessionRow> {
        &self.rows
    }

    pub fn thread(&self, session: &str) -> Option<&ThreadView> {
        self.threads.get(session)
    }

    pub fn outbox_len(&self) -> usize {
        self.outbox.len()
    }

    pub fn handle(&mut self, input: Input) -> Vec<Output> {
        let mut out = Vec::new();
        match input {
            Input::Tick(now) => {
                self.now = self.now.max(now);
                self.tick(&mut out);
            }
            Input::TransportUp
                if self.connection == Connection::Connecting && self.deadline.is_none() =>
            {
                let init = wire::InitializeParams {
                    protocol_version: wire::VERSION,
                    client_info: self.info.clone(),
                    purpose: wire::Purpose::Remote,
                };
                self.request(Pending::Hello, init, &mut out);
                self.deadline = Some(self.now.saturating_add(REPLY_DEADLINE));
            }
            Input::TransportDown(reason)
                if matches!(self.connection, Connection::Connecting | Connection::Online) =>
            {
                self.down(reason, &mut out);
            }
            Input::UnsupportedVersion(version)
                if matches!(self.connection, Connection::Connecting | Connection::Online) =>
            {
                self.incompatible(&mut out);
                error(&format!("unsupported protocol version {version}"), &mut out);
            }
            Input::Frame(frame)
                if matches!(self.connection, Connection::Connecting | Connection::Online) =>
            {
                if let Err(reason) = self.frame(frame, &mut out) {
                    self.down(reason, &mut out);
                }
            }
            Input::Command(command) => self.command(command, &mut out),
            Input::Cached { session, mut view } => {
                // A cached question cannot be offered until attach confirms it.
                view.pending = None;
                self.threads.entry(session).or_insert(*view);
            }
            _ => {}
        }
        let retry = match self.connection {
            Connection::Offline { retry_at } => Some(retry_at),
            _ => None,
        };
        let timer = [retry, self.deadline, self.next_ping, self.flush_at]
            .into_iter()
            .flatten()
            .min();
        if timer != self.timer {
            self.timer = timer;
            out.push(Output::WakeAt(timer));
        }
        out
    }

    fn set_connection(&mut self, state: Connection, out: &mut Vec<Output>) {
        if state != self.connection {
            self.connection = state;
            out.push(Output::Event(Event::Connection(state)));
        }
    }

    fn connect(&mut self, out: &mut Vec<Output>) {
        self.set_connection(Connection::Connecting, out);
        out.push(Output::Connect);
    }

    fn stop_link(&mut self, out: &mut Vec<Output>) {
        self.pending.clear();
        self.attached.clear();
        self.hello = None;
        self.deadline = None;
        self.next_ping = None;
        for (session, view) in &mut self.threads {
            if let Some(question) = view.pending.take() {
                out.push(resolved(
                    session,
                    phone_resolution(&self.info, &question, wire::Unanswered::Disconnected),
                ));
                self.hidden_questions.insert(session.clone(), question);
                self.dirty
                    .entry(session.clone())
                    .or_insert(view.items.len());
            }
        }
        self.flush_at = None;
        self.flush(out);
        out.push(Output::Disconnect);
    }

    fn incompatible(&mut self, out: &mut Vec<Output>) {
        self.stop_link(out);
        self.set_connection(Connection::Incompatible, out);
    }

    fn down(&mut self, reason: String, out: &mut Vec<Output>) {
        self.stop_link(out);
        let base = self.next_retry;
        self.next_retry = (base * 2).min(MAX_RETRY);
        let delay = if self.jitter == 0 {
            base
        } else {
            self.jitter = self
                .jitter
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1);
            let floor = base / 2;
            floor + (self.jitter >> 32) % (base - floor + 1)
        };
        self.set_connection(
            Connection::Offline {
                retry_at: self.now.saturating_add(delay),
            },
            out,
        );
        out.push(Output::Event(Event::Disconnected(reason)));
    }

    fn tick(&mut self, out: &mut Vec<Output>) {
        if self.deadline.is_some_and(|deadline| deadline <= self.now) {
            self.down("host did not reply".into(), out);
            return;
        }
        if matches!(self.connection, Connection::Offline { retry_at } if retry_at <= self.now) {
            self.connect(out);
        }
        if self.next_ping.is_some_and(|deadline| deadline <= self.now) {
            self.next_ping = Some(self.now.saturating_add(PING_INTERVAL));
            self.request(Pending::Ping, wire::Empty {}, out);
            self.deadline = Some(self.now.saturating_add(REPLY_DEADLINE));
        }
        if self.flush_at.is_some_and(|deadline| deadline <= self.now) {
            self.flush_at = None;
            self.flush(out);
        }
    }

    fn command(&mut self, command: Command, out: &mut Vec<Output>) {
        let online = self.connection == Connection::Online;
        match command {
            Command::Foreground => {
                self.next_retry = FIRST_RETRY;
                if matches!(
                    self.connection,
                    Connection::Paused | Connection::Offline { .. }
                ) {
                    self.connect(out);
                }
            }
            Command::Background => {
                if self.connection != Connection::Incompatible {
                    self.stop_link(out);
                    self.set_connection(Connection::Paused, out);
                }
            }
            Command::Open(session) => {
                self.wanted.insert(session.clone());
                if online && !self.attached.contains(&session) {
                    self.attach(session, false, out);
                }
            }
            Command::Close(session) => {
                self.wanted.remove(&session);
                self.attached.remove(&session);
                if let Some(question) = self
                    .threads
                    .get(&session)
                    .and_then(|view| view.pending.as_ref())
                {
                    self.end_question(
                        session.clone(),
                        question.question_id.clone(),
                        question.tool_call.tool_call_id.clone(),
                        wire::Unanswered::Withdrawn,
                        out,
                    );
                }
                self.pending.retain(|_, pending| !matches!(pending, Pending::Attach(params) if params.session_id == session)
                    && !matches!(pending, Pending::History { params, .. } if params.session_id == session));
                if online {
                    self.request(
                        Pending::Plain(method::DETACH),
                        wire::SessionId {
                            session_id: session,
                        },
                        out,
                    );
                }
            }
            Command::Send {
                session,
                id,
                text,
                input,
            } => self.send_text(session, id, text, input, out),
            Command::EndQuestion {
                session,
                id,
                tool_call_id,
                cause,
            } => self.end_question(session, id, tool_call_id, cause, out),
            _ if !online => error("host is offline", out),
            Command::List => self.list(None, out),
            Command::MoreThreads => {
                if let Some(cursor) = &self.next_row {
                    self.list(Some(cursor.clone()), out);
                }
            }
            Command::Older(session) => self.older(session, out),
            Command::Answer { session, answer } => self.answer(&session, answer, out),
            Command::Cancel(session_id) => {
                if self.read_only(&session_id) {
                    error("session is held by another process", out);
                    return;
                }
                self.request(
                    Pending::Plain(method::CANCEL),
                    wire::SessionId { session_id },
                    out,
                );
            }
            Command::Projects => {
                self.request(Pending::Plain(method::PROJECTS), wire::Empty {}, out)
            }
            Command::New(params) => self.new_task(params, out),
            Command::Forget => self.request(Pending::Plain(method::FORGET), wire::Empty {}, out),
        }
    }

    fn list(&mut self, cursor: Option<String>, out: &mut Vec<Output>) {
        if !self
            .pending
            .values()
            .any(|p| matches!(p, Pending::List { .. }))
        {
            self.request(
                Pending::List {
                    more: cursor.is_some(),
                },
                wire::ListParams { cwd: None, cursor },
                out,
            );
        }
    }

    fn attach(&mut self, session_id: String, reset: bool, out: &mut Vec<Output>) {
        if self
            .pending
            .values()
            .any(|p| matches!(p, Pending::Attach(params) if params.session_id == session_id))
        {
            return;
        }
        self.attached.remove(&session_id);
        let since = if reset {
            None
        } else {
            self.threads
                .get(&session_id)
                .and_then(|view| view.cursor.clone())
        };
        let params = wire::AttachParams {
            session_id,
            since,
            limit: Some(PAGE),
        };
        self.request(Pending::Attach(params.clone()), params, out);
    }

    fn older(&mut self, session: String, out: &mut Vec<Output>) {
        if !self.attached.contains(&session)
            || self.pending.values().any(
                |p| matches!(p, Pending::History { params, .. } if params.session_id == session),
            )
        {
            return;
        }
        if let Some(view) = self.threads.get(&session)
            && let (Some(cursor), Some(before)) = (&view.cursor, &view.older_cursor)
        {
            let epoch = cursor.epoch.clone();
            let params = wire::HistoryParams {
                session_id: session,
                before: before.clone(),
                limit: Some(PAGE),
            };
            self.request(
                Pending::History {
                    params: params.clone(),
                    epoch,
                },
                params,
                out,
            );
        }
    }

    fn read_only(&self, session: &str) -> bool {
        if self.attached.contains(session) {
            return self.threads[session].elsewhere.is_some();
        }
        self.rows
            .get(session)
            .and_then(|row| row.meta.as_ref())
            .is_some_and(|meta| meta.axio.state == wire::SessionStatus::Elsewhere)
            || self
                .threads
                .get(session)
                .is_some_and(|view| view.elsewhere.is_some())
    }

    fn prompt_limit(&self) -> usize {
        self.hello
            .as_ref()
            .map_or(65536, |hello| hello.meta.axio.limits.prompt_text)
    }

    fn new_task(&mut self, params: wire::NewParams, out: &mut Vec<Output>) {
        let limit = self.prompt_limit();
        let valid_text = params.prompt.as_ref().is_none_or(|blocks| {
            blocks
                .iter()
                .try_fold(0_usize, |length, block| {
                    length
                        .checked_add(block.as_text()?.len())
                        .filter(|&length| length <= limit)
                })
                .is_some()
        });
        if params.project_id.is_empty()
            || !valid_text
            || params
                .client_message_id
                .as_deref()
                .is_some_and(|id| !wire::valid_client_message_id(id))
        {
            error("cannot send this new task", out);
            return;
        }
        self.request(Pending::Plain(method::NEW), params, out);
    }

    fn send_text(
        &mut self,
        session: String,
        id: String,
        text: String,
        input: wire::InputKind,
        out: &mut Vec<Output>,
    ) {
        let limit = self.prompt_limit();
        if self.read_only(&session)
            || text.is_empty()
            || text.len() > limit
            || !wire::valid_client_message_id(&id)
        {
            error("cannot send this prompt", out);
            return;
        }
        if self
            .outbox
            .iter()
            .any(|message| message.matches(&session, &id))
        {
            return;
        }
        let online = self.connection == Connection::Online;
        let active = self.threads.get(&session).is_some_and(|view| view.running);
        let message = if online && active && self.supports_steer() {
            Outbox::Steer(wire::SteerParams {
                session_id: session,
                client_message_id: id,
                text,
            })
        } else {
            Outbox::Prompt(wire::PromptParams {
                session_id: session,
                prompt: vec![wire::ContentBlock::text(text)],
                client_message_id: id,
                meta: Some(wire::AxioMeta::new(wire::PromptMeta { input })),
            })
        };
        if online {
            self.send_outbox(&message, out);
        }
        self.outbox.push(message);
    }

    fn supports_steer(&self) -> bool {
        self.hello
            .as_ref()
            .is_some_and(|hello| hello.agent_capabilities.meta.axio.steer)
    }

    fn send_outbox(&mut self, message: &Outbox, out: &mut Vec<Output>) {
        match message {
            Outbox::Prompt(params) => self.request(
                Pending::Prompt {
                    session: params.session_id.clone(),
                    id: params.client_message_id.clone(),
                },
                params,
                out,
            ),
            Outbox::Steer(params) => self.request(
                Pending::Steer {
                    session: params.session_id.clone(),
                    id: params.client_message_id.clone(),
                },
                params,
                out,
            ),
        }
    }

    fn answer(&mut self, session: &str, answer: wire::PermissionParams, out: &mut Vec<Output>) {
        let current = answer.session_id == session
            && self.attached.contains(session)
            && self
                .threads
                .get(session)
                .and_then(|view| view.pending.as_ref())
                .is_some_and(|q| {
                    same_question(q, &answer.question_id, &answer.tool_call_id)
                        && q.can_select(&answer.option_id)
                });
        if !current || self.read_only(session) {
            error("permission option is no longer available", out);
            return;
        }
        if !self.pending.values().any(|pending| {
            matches!(pending, Pending::Permission(params)
                if params.session_id == answer.session_id && params.question_id == answer.question_id
                    && params.tool_call_id == answer.tool_call_id)
        }) {
            self.request(Pending::Permission(answer.clone()), answer, out);
        }
    }

    fn end_question(
        &mut self,
        session: String,
        id: String,
        tool_call_id: String,
        cause: wire::Unanswered,
        out: &mut Vec<Output>,
    ) {
        let shown = self
            .threads
            .get(&session)
            .and_then(|view| view.pending.as_ref())
            .filter(|q| same_question(q, &id, &tool_call_id));
        let verified = self.attached.contains(&session);
        let hidden = self.hidden_questions.get(&session).filter(|q| {
            !verified && self.wanted.contains(&session) && same_question(q, &id, &tool_call_id)
        });
        let Some(question) = shown.or(hidden) else {
            return;
        };
        let reply = permission_reply_after_local_close(&session, question, cause);
        if shown.is_some() {
            let view = self.threads.get_mut(&session).unwrap();
            let question = view.pending.take().unwrap();
            let index = view.items.len();
            out.push(resolved(
                &session,
                phone_resolution(&self.info, &question, cause),
            ));
            self.publish(session.clone(), index, out);
        }
        if let Some(reply) = reply
            && !self.read_only(&session)
        {
            if verified {
                self.request(Pending::Permission(reply.clone()), reply, out);
            } else if self.wanted.contains(&session) {
                self.dismissals.insert(session, reply);
            }
        }
    }

    fn request(&mut self, pending: Pending, params: impl Serialize, out: &mut Vec<Output>) {
        let id = self.next_id;
        match Frame::request(id, pending.method(), params) {
            Ok(frame) => {
                self.next_id += 1;
                self.pending.insert(id, pending);
                out.push(Output::Send(frame));
            }
            Err(err) => error(&err.to_string(), out),
        }
    }

    fn frame(&mut self, frame: Frame, out: &mut Vec<Output>) -> Result<(), String> {
        match frame {
            Frame::Response { id, result, .. } => {
                if let Some(pending) = self.pending.remove(&id) {
                    self.reply(pending, result, out)?;
                }
            }
            Frame::Error { id, error, .. } if error.reason() == Some("unsupported_version") => {
                let method = id
                    .and_then(|id| self.pending.remove(&id))
                    .map_or(method::INITIALIZE, |pending| pending.method());
                self.incompatible(out);
                out.push(Output::Event(Event::RpcError { method, error }));
            }
            Frame::Error { id, error, .. } => {
                if let Some(pending) = id.and_then(|id| self.pending.remove(&id)) {
                    self.rpc_error(pending, error, out)?;
                } else if id.is_none() {
                    return Err(error.message);
                }
            }
            Frame::Notification {
                method,
                params,
                extra,
            } if self.connection == Connection::Online => match method.as_str() {
                method::UPDATE => self.live(
                    wire::SessionUpdate::from_parts(params, extra)
                        .map_err(|err| format!("invalid host payload: {err}"))?,
                    out,
                ),
                method::SESSIONS_CHANGED => self.row_changed(payload(params)?, out),
                _ => {}
            },
            Frame::Request { .. } => return Err("server sent a request".into()),
            Frame::Notification { .. } => return Err("notification before initialize".into()),
        }
        Ok(())
    }

    fn reply(
        &mut self,
        pending: Pending,
        result: Value,
        out: &mut Vec<Output>,
    ) -> Result<(), String> {
        match pending {
            Pending::Hello => {
                let hello: wire::InitializeResult = payload(result)?;
                if hello.protocol_version != wire::VERSION
                    || hello.meta.axio.device.is_none()
                    || hello.pairing.is_some()
                {
                    self.incompatible(out);
                    return Ok(());
                }
                self.hello = Some(hello);
                self.deadline = None;
                self.next_ping = Some(self.now.saturating_add(PING_INTERVAL));
                self.next_retry = FIRST_RETRY;
                self.set_connection(Connection::Online, out);
                self.list(None, out);
                let mut sessions = self.wanted.clone();
                sessions.extend(self.dismissals.keys().cloned());
                for session in sessions {
                    self.attach(session, false, out);
                }
                for message in std::mem::take(&mut self.outbox) {
                    self.send_outbox(&message, out);
                    self.outbox.push(message);
                }
            }
            Pending::Ping => {
                let _: wire::PingResult = payload(result)?;
                self.deadline = None;
            }
            Pending::List { more } => {
                let result: wire::ListResult = payload(result)?;
                if !more {
                    self.rows.clear();
                }
                for row in result.sessions {
                    self.rows.insert(row.session_id.clone(), row);
                }
                self.next_row = result.next_cursor;
                out.push(Output::Event(Event::ThreadsChanged));
            }
            Pending::Attach(params) => self.attached(params, payload(result)?, out)?,
            Pending::History { params, epoch } => {
                self.history(params, &epoch, payload(result)?, out)
            }
            Pending::Prompt { session, id } => {
                let accepted: wire::PromptResult = payload(result)?;
                self.acknowledge(&session, &id);
                out.push(Output::Event(Event::PromptAccepted {
                    session,
                    id,
                    turn: accepted.turn_id,
                }));
            }
            Pending::Steer { session, id } => {
                let steer: wire::SteerResult = payload(result)?;
                if steer.queued {
                    self.acknowledge(&session, &id);
                    out.push(Output::Event(Event::Steered { session, id }));
                } else {
                    error("host did not queue the message", out);
                }
            }
            Pending::Plain(method::PROJECTS) => {
                let result: wire::ProjectListResult = payload(result)?;
                out.push(Output::Event(Event::Projects(result.projects)));
            }
            Pending::Plain(method::NEW) => {
                out.push(Output::Event(Event::NewSession(payload(result)?)))
            }
            Pending::Plain(method::FORGET) => {
                let _: wire::ForgetResult = payload(result)?;
                self.stop_link(out);
                self.set_connection(Connection::Paused, out);
                self.wanted.clear();
                self.outbox.clear();
                self.hidden_questions.clear();
                self.dismissals.clear();
                out.push(Output::Event(Event::Forgotten));
            }
            Pending::Permission(_) | Pending::Plain(_) => {
                let _: wire::Empty = payload(result)?;
            }
        }
        Ok(())
    }

    fn rpc_error(
        &mut self,
        pending: Pending,
        rpc: wire::RpcError,
        out: &mut Vec<Output>,
    ) -> Result<(), String> {
        let name = pending.method();
        match pending {
            Pending::Hello | Pending::Ping => return Err(rpc.message),
            Pending::Prompt { session, id } => {
                if rpc.reason() == Some("busy")
                    && self.supports_steer()
                    && let Some(index) = self
                        .outbox
                        .iter()
                        .position(|message| message.matches(&session, &id))
                    && let Outbox::Prompt(prompt) = &self.outbox[index]
                    && let Some(text) = prompt.prompt.first().and_then(wire::ContentBlock::as_text)
                {
                    let message = Outbox::Steer(wire::SteerParams {
                        session_id: session,
                        client_message_id: id,
                        text: text.into(),
                    });
                    self.send_outbox(&message, out);
                    self.outbox[index] = message;
                    return Ok(());
                }
                self.acknowledge(&session, &id);
            }
            Pending::Permission(params)
                if matches!(rpc.reason(), Some("already_answered" | "unknown_question")) =>
            {
                let session = params.session_id;
                if let Some(view) = self.threads.get_mut(&session)
                    && view.pending.as_ref().is_some_and(|q| {
                        same_question(q, &params.question_id, &params.tool_call_id)
                    })
                {
                    view.pending = None;
                    let index = view.items.len();
                    if let Some(data) = &rpc.data
                        && let (Ok(outcome), Ok(by)) = (
                            serde_json::from_value(data["outcome"].clone()),
                            serde_json::from_value(data["by"].clone()),
                        )
                    {
                        out.push(resolved(
                            &session,
                            wire::PermissionResolved {
                                question_id: params.question_id,
                                outcome,
                                by,
                                meta: None,
                                extra: wire::Extras::new(),
                            },
                        ));
                    }
                    self.publish(session, index, out);
                }
            }
            _ => {}
        }
        out.push(Output::Event(Event::RpcError {
            method: name,
            error: rpc,
        }));
        Ok(())
    }

    fn acknowledge(&mut self, session: &str, id: &str) {
        self.outbox.retain(|message| !message.matches(session, id));
    }

    fn attached(
        &mut self,
        request: wire::AttachParams,
        result: wire::AttachResult,
        out: &mut Vec<Output>,
    ) -> Result<(), String> {
        let session = request.session_id;
        if result.session_id != session {
            return Err("attach reply names a different session".into());
        }
        let wanted = self.wanted.contains(&session);
        if !wanted && !self.dismissals.contains_key(&session) {
            return Ok(());
        }
        let previous = self.threads.get(&session);
        let previous_question = previous.and_then(|view| view.pending.clone());
        let is_reset = !result.resumed;
        let mut view = if result.resumed {
            if request.since.is_none() {
                return Err("host resumed a thread after a reset request".into());
            }
            let Some(mut view) = previous.cloned() else {
                return Err("host resumed a thread without a cached view".into());
            };
            let Some(events) = result.events else {
                return Err("resume has no events".into());
            };
            if request.since.as_ref() != view.cursor.as_ref()
                || !contiguous(request.since.as_ref(), &result.cursor, &events)
                || result.updates.is_some()
            {
                self.attach(session, true, out);
                return Ok(());
            }
            for event in events {
                if !matches!(event.update, wire::Update::PermissionRequest(_)) {
                    notify_update(&session, &view, &event.update, out);
                }
                view.apply(event.update);
            }
            view
        } else {
            if result.events.is_some() {
                return Err("reset includes sequenced events".into());
            }
            let mut view = ThreadView::default();
            for update in result.updates.ok_or("reset has no updates")? {
                if let wire::Update::TurnEnd(done) = &update
                    && !done.unsteered.is_empty()
                {
                    out.push(turn_ended(&session, done));
                }
                view.apply(update);
            }
            view.older_cursor = result.older_cursor;
            view
        };
        let hidden = self.hidden_questions.remove(&session);
        view.set_state(result.meta.axio.state);
        view.cursor = Some(result.cursor);
        if is_reset
            && let Some(old) = previous_question.as_ref().or(hidden.as_ref())
            && !view
                .pending
                .as_ref()
                .is_some_and(|q| same_question(q, &old.question_id, &old.tool_call.tool_call_id))
        {
            out.push(resolved(
                &session,
                old.unanswered(wire::Unanswered::Withdrawn),
            ));
        }
        if let Some(dismissal) = self.dismissals.remove(&session)
            && view.elsewhere.is_none()
            && view.pending.as_ref().is_some_and(|q| {
                same_question(q, &dismissal.question_id, &dismissal.tool_call_id)
                    && q.reject_option()
                        .is_some_and(|option| option.option_id == dismissal.option_id)
            })
        {
            self.request(Pending::Permission(dismissal.clone()), dismissal, out);
            view.pending = None;
        }
        if !wanted {
            self.request(
                Pending::Plain(method::DETACH),
                wire::SessionId {
                    session_id: session,
                },
                out,
            );
            return Ok(());
        }
        if let Some(question) = &view.pending
            && !previous_question.as_ref().is_some_and(|q| {
                same_question(q, &question.question_id, &question.tool_call.tool_call_id)
            })
        {
            out.push(question_event(&session, question.clone()));
        }
        self.attached.insert(session.clone());
        self.threads.insert(session.clone(), view);
        self.publish(session, 0, out);
        Ok(())
    }

    fn history(
        &mut self,
        request: wire::HistoryParams,
        epoch: &str,
        result: wire::HistoryResult,
        out: &mut Vec<Output>,
    ) {
        let Some(view) = self.threads.get_mut(&request.session_id) else {
            return;
        };
        if view
            .cursor
            .as_ref()
            .is_none_or(|cursor| cursor.epoch != epoch)
            || view.older_cursor.as_deref() != Some(&request.before)
        {
            return;
        }
        let mut older = ThreadView::default();
        for update in result.updates {
            older.apply(update);
        }
        older.items.append(&mut view.items);
        view.items = older.items;
        view.older_cursor = result
            .older_cursor
            .filter(|cursor| cursor != &request.before);
        self.publish(request.session_id, 0, out);
    }

    fn live(&mut self, event: wire::SessionUpdate, out: &mut Vec<Output>) {
        let session = event.session_id;
        if !self.attached.contains(&session) {
            return;
        }
        let view = self.threads.get_mut(&session).unwrap();
        let cursor = view.cursor.as_mut().unwrap();
        let new_epoch = event
            .epoch
            .as_ref()
            .is_some_and(|epoch| *epoch != cursor.epoch);
        if !new_epoch && event.seq <= cursor.seq {
            return;
        }
        if new_epoch || cursor.seq.checked_add(1) != Some(event.seq) {
            self.attach(session, new_epoch, out);
            return;
        }
        cursor.seq = event.seq;
        notify_update(&session, view, &event.update, out);
        let batch = matches!(
            event.update,
            wire::Update::AgentMessageChunk(_)
                | wire::Update::AgentThoughtChunk(_)
                | wire::Update::Unknown(_)
        );
        let changed = view.apply(event.update);
        if batch {
            let index = changed.unwrap_or(view.items.len());
            self.dirty
                .entry(session)
                .and_modify(|pending| *pending = (*pending).min(index))
                .or_insert(index);
            self.flush_at
                .get_or_insert(self.now.saturating_add(TEXT_INTERVAL));
        } else if let Some(index) = changed {
            self.publish(session, index, out);
        }
    }

    fn row_changed(&mut self, event: wire::SessionsChanged, out: &mut Vec<Output>) {
        let sid = event.session_id;
        if event.removed {
            self.rows.remove(&sid);
        } else {
            let project = self
                .rows
                .get(&sid)
                .and_then(|row| row.meta.as_ref())
                .map(|m| m.axio.project.clone())
                .unwrap_or_default();
            self.rows.insert(
                sid.clone(),
                wire::SessionRow {
                    session_id: sid,
                    title: event.title,
                    cwd: event.cwd,
                    updated_at: event.updated_at,
                    meta: Some(wire::AxioMeta::new(wire::RowState {
                        state: event.meta.axio.state,
                        pending: event.meta.axio.pending,
                        project,
                    })),
                },
            );
        }
        out.push(Output::Event(Event::ThreadsChanged));
    }

    fn flush(&mut self, out: &mut Vec<Output>) {
        for (session, index) in std::mem::take(&mut self.dirty) {
            self.publish(session, index, out);
        }
    }

    fn publish(&mut self, session: String, mut from_item: usize, out: &mut Vec<Output>) {
        if let Some(index) = self.dirty.remove(&session) {
            from_item = from_item.min(index);
        }
        if self.dirty.is_empty() {
            self.flush_at = None;
        }
        out.push(Output::Event(Event::ThreadChanged {
            session: session.clone(),
            from_item,
        }));
        out.push(Output::SaveThread {
            view: Box::new(self.threads[&session].clone()),
            session,
        });
    }
}

fn contiguous(
    start: Option<&wire::Cursor>,
    end: &wire::Cursor,
    events: &[wire::SequencedUpdate],
) -> bool {
    let Some(start) = start else { return false };
    if start.epoch != end.epoch {
        return false;
    }
    let mut seq = start.seq;
    for event in events {
        if seq.checked_add(1) != Some(event.seq) {
            return false;
        }
        seq = event.seq;
    }
    seq == end.seq
}

fn notify_update(session: &str, view: &ThreadView, update: &wire::Update, out: &mut Vec<Output>) {
    match update {
        wire::Update::PermissionRequest(question) => {
            out.push(question_event(session, *question.clone()))
        }
        wire::Update::PermissionResolved(resolution) => {
            out.push(resolved(session, resolution.clone()))
        }
        wire::Update::TurnEnd(done) => {
            if let Some(question) = &view.pending {
                out.push(resolved(
                    session,
                    question.unanswered(wire::Unanswered::Withdrawn),
                ));
            }
            out.push(turn_ended(session, done));
        }
        _ => {}
    }
}

fn turn_ended(session: &str, done: &wire::TurnEnd) -> Output {
    Output::Event(Event::TurnEnded {
        session: session.into(),
        stop: done.stop_reason.clone(),
        unsent: done.unsteered.clone(),
    })
}

fn same_question(question: &wire::Question, id: &str, tool_call_id: &str) -> bool {
    question.question_id == id && question.tool_call.tool_call_id == tool_call_id
}

fn phone_resolution(
    info: &wire::Info,
    question: &wire::Question,
    cause: wire::Unanswered,
) -> wire::PermissionResolved {
    let mut resolution = question.unanswered(cause);
    resolution.by.kind = "device".into();
    resolution.by.name = info.title.clone().unwrap_or_else(|| info.name.clone());
    resolution
}

// A close, disconnect, or local timeout never decides a host permission.
// An explicit dismiss may decline the specific question the user saw.
fn permission_reply_after_local_close(
    session: &str,
    question: &wire::Question,
    cause: wire::Unanswered,
) -> Option<wire::PermissionParams> {
    if cause != wire::Unanswered::Dismissed {
        return None;
    }
    Some(wire::PermissionParams {
        session_id: session.into(),
        question_id: question.question_id.clone(),
        tool_call_id: question.tool_call.tool_call_id.clone(),
        option_id: question.reject_option()?.option_id.clone(),
    })
}

fn payload<T: DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|err| format!("invalid host payload: {err}"))
}

fn error(message: &str, out: &mut Vec<Output>) {
    out.push(Output::Event(Event::Error(message.into())));
}

fn question_event(session: &str, question: wire::Question) -> Output {
    Output::Event(Event::Question {
        session: session.into(),
        question: Box::new(question),
    })
}

fn resolved(session: &str, resolution: wire::PermissionResolved) -> Output {
    Output::Event(Event::QuestionResolved {
        session: session.into(),
        resolution,
    })
}
