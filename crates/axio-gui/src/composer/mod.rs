//! The composer's model, without GPUI: drafts per thread and window, the
//! stash and saved prompts, prompts queued behind a running turn, typed
//! attachments and `@` mentions. The screen reads and drives it; the turn
//! worker reports its events into [`queue::Queue`].
//!
//! Shared queue events across attached clients belong to the core and are
//! not here: this queue lives in one app process.

pub mod attach;
pub mod draft;
pub mod mention;
pub mod queue;
pub mod store;

pub use attach::Attachment;

/// What one send carries to the turn: the text as typed (quote included,
/// mentions still as written) and the attachments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outgoing {
    pub text: String,
    pub attachments: Vec<Attachment>,
}

impl Outgoing {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            attachments: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.attachments.is_empty()
    }
}
