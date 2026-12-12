//! The remote screen client, its thread views, and the blocking transport adapter.

mod client;
mod driver;
pub mod memory;
mod model;
mod store;

#[cfg(any(test, feature = "fake"))]
pub mod fake;

pub use client::*;
pub use driver::*;
pub use model::*;
pub use store::*;

#[cfg(test)]
mod tests;
