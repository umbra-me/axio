//! Version 1 of Axio's remote screen protocol.

mod frame;
mod pairing;
mod types;
mod update;

pub use frame::*;
pub use pairing::*;
pub use types::*;
pub use update::*;

pub const VERSION: u32 = 1;

pub mod method {
    pub const INITIALIZE: &str = "initialize";
    pub const LIST: &str = "session/list";
    pub const PROMPT: &str = "session/prompt";
    pub const CANCEL: &str = "session/cancel";
    pub const UPDATE: &str = "session/update";
    pub const PING: &str = "_axio/ping";
    pub const ATTACH: &str = "_axio/session/attach";
    pub const HISTORY: &str = "_axio/session/history";
    pub const DETACH: &str = "_axio/session/detach";
    pub const STEER: &str = "_axio/steer";
    pub const PERMISSION: &str = "_axio/session/permission";
    pub const PROJECTS: &str = "_axio/project/list";
    pub const NEW: &str = "_axio/session/new";
    pub const PAIR_CLAIM: &str = "_axio/pair/claim";
    pub const PAIR_CONFIRM: &str = "_axio/pair/confirm";
    pub const FORGET: &str = "_axio/device/forget";
    pub const SESSIONS_CHANGED: &str = "_axio/sessions/changed";
}
