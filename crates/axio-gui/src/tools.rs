//! Tool requests, results and disclosures for the transcript.

mod model;
mod view;

pub use model::{FileChange, ToolCard, ToolKind, ToolOutput, ToolRow, ToolStatus, tool_rows};
pub use view::{ToolCardView, ToolRowView};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod view_tests;
