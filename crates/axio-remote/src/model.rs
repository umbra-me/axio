use axio_protocol::{
    Cursor, MessageChunk, PlanEntry, Question, SessionState, Source, TokenUsage, ToolCall, Update,
    Usage,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Item {
    User {
        text: String,
        id: Option<String>,
        from: Option<Source>,
    },
    Assistant(String),
    Thinking(String),
    Tool(ToolCall),
    Plan(Vec<PlanEntry>),
    Notice(String),
    Compacted(String),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ThreadView {
    pub items: Vec<Item>,
    pub cursor: Option<Cursor>,
    pub older_cursor: Option<String>,
    pub title: String,
    pub cwd: String,
    pub project: String,
    pub mode: String,
    pub model: String,
    pub running: bool,
    pub turn: Option<String>,
    pub elsewhere: Option<String>,
    pub pending: Option<Question>,
    pub usage: Option<Usage>,
    pub token_usage: Option<TokenUsage>,
    pub status: Option<String>,
    streaming: bool,
}

impl ThreadView {
    pub(crate) fn set_state(&mut self, state: SessionState) {
        self.title = state.title;
        self.cwd = state.cwd;
        self.project = state.meta.axio.project;
        self.mode = state.mode;
        self.model = state.model;
        self.running = state.running;
        self.turn = state.turn_id;
        self.elsewhere = state.elsewhere;
        self.pending = state.meta.axio.pending;
        self.usage = state.usage;
        self.streaming &= self.running;
        if !self.running {
            self.status = None;
        }
    }

    /// Fold both transcript replay and live events. Returns the first item to redraw.
    pub(crate) fn apply(&mut self, update: Update) -> Option<usize> {
        let end = self.items.len();
        let changed = match update {
            Update::UserMessageChunk(chunk) => return self.user(chunk),
            Update::AgentMessageChunk(chunk) => {
                return self.stream(chunk, Item::Assistant, false);
            }
            Update::AgentThoughtChunk(chunk) => {
                return self.stream(chunk, Item::Thinking, true);
            }
            Update::ToolCall(call) | Update::ToolCallUpdate(call) => {
                self.streaming = false;
                if let Some((index, Item::Tool(existing))) = self.items.iter_mut().enumerate().rev().find(
                    |(_, item)| matches!(item, Item::Tool(t) if t.tool_call_id == call.tool_call_id),
                ) {
                    merge_call(existing, call);
                    return Some(index);
                }
                self.items.push(Item::Tool(call));
                end
            }
            Update::Plan(plan) => {
                self.items.push(Item::Plan(plan.entries));
                self.streaming = false;
                end
            }
            Update::Notice(notice) => {
                if notice.text.starts_with("compacted:") {
                    self.items.push(Item::Compacted(notice.text));
                } else {
                    self.items.push(Item::Notice(notice.text));
                }
                self.streaming = false;
                end
            }
            Update::TurnStart(start) => {
                self.running = true;
                self.turn = Some(start.turn_id);
                self.token_usage = None;
                self.status = None;
                self.streaming = false;
                end
            }
            Update::TurnEnd(done) => {
                self.running = false;
                self.turn = None;
                self.pending = None;
                self.status = None;
                self.token_usage = Some(done.usage);
                self.streaming = false;
                end
            }
            Update::PermissionRequest(question) => {
                self.pending = Some(*question);
                end
            }
            Update::PermissionResolved(resolution) => {
                if self
                    .pending
                    .as_ref()
                    .is_some_and(|q| q.question_id == resolution.question_id)
                {
                    self.pending = None;
                }
                end
            }
            Update::Status(status) => {
                self.status = Some(status.text.unwrap_or(status.meta.axio.state));
                end
            }
            Update::UsageUpdate(usage) => {
                self.usage = Some(usage);
                end
            }
            Update::CurrentModeUpdate(mode) => {
                self.mode = mode.current_mode_id;
                end
            }
            Update::Unknown(_) => return None,
        };
        Some(changed)
    }

    fn user(&mut self, chunk: MessageChunk) -> Option<usize> {
        let text = chunk.content.as_text()?.to_owned();
        let (id, from) = chunk
            .meta
            .map(|meta| (meta.axio.client_message_id, meta.axio.from))
            .unwrap_or_default();
        let end = self.items.len();
        if let Some(Item::User {
            text: prior,
            id: last_id,
            from: last_from,
        }) = self.items.last_mut()
            && id.is_some()
            && *last_id == id
            && *last_from == from
        {
            prior.push_str(&text);
            return Some(end - 1);
        }
        self.items.push(Item::User { text, id, from });
        self.streaming = false;
        Some(end)
    }

    fn stream(
        &mut self,
        chunk: MessageChunk,
        new: fn(String) -> Item,
        thinking: bool,
    ) -> Option<usize> {
        let text = chunk.content.as_text()?;
        let end = self.items.len();
        if self.streaming {
            match self.items.last_mut() {
                Some(Item::Assistant(prior)) if !thinking => {
                    prior.push_str(text);
                    return Some(end - 1);
                }
                Some(Item::Thinking(prior)) if thinking => {
                    prior.push_str(text);
                    return Some(end - 1);
                }
                _ => {}
            }
        }
        self.items.push(new(text.into()));
        self.streaming = true;
        Some(end)
    }
}

fn merge_call(call: &mut ToolCall, update: ToolCall) {
    call.title = update.title.or(call.title.take());
    call.tool = update.tool.or(call.tool.take());
    call.kind = update.kind.or(call.kind.take());
    call.status = update.status.or(call.status.take());
    call.raw_input = update.raw_input.or(call.raw_input.take());
    call.locations = update.locations.or(call.locations.take());
    call.content = update.content.or(call.content.take());
    if let Some(meta) = update.meta {
        match &mut call.meta {
            Some(saved) => merge_json(saved, meta),
            None => call.meta = Some(meta),
        }
    }
    call.extra.extend(update.extra);
}

fn merge_json(saved: &mut serde_json::Value, update: serde_json::Value) {
    match (saved, update) {
        (serde_json::Value::Object(saved), serde_json::Value::Object(update)) => {
            for (key, value) in update {
                if let Some(prior) = saved.get_mut(&key) {
                    merge_json(prior, value);
                } else {
                    saved.insert(key, value);
                }
            }
        }
        (saved, update) => *saved = update,
    }
}
