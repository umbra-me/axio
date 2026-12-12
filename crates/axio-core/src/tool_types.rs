//! The tool types the harness and its modules share.

use serde_json::Value;

/// A tool the model can call.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

impl ToolSpec {
    // Share the parser and allocation code across the built-in tool definitions.
    #[inline(never)]
    pub(crate) fn with_schema(name: &str, description: &str, schema: &str) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            schema: serde_json::from_str(schema).expect("invalid built-in tool schema"),
        }
    }
}

/// Built-in modules a profile can switch on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modules {
    pub search: bool,
    pub plan: bool,
    pub background: bool,
    pub web: bool,
    pub sandbox: bool,
    pub multi_edit: bool,
    /// The Agent tool: sub-agents.
    pub agents: bool,
    /// The provider's own web search (Anthropic's), which runs inside a
    /// reply: no tool of axio's, so nothing here asks before a search.
    pub websearch: bool,
}

/// The name rules, roles and the interface know the provider's web search
/// by.
pub const WEB_SEARCH: &str = "WebSearch";

pub use crate::tool_status::STOPPED;

impl Modules {
    /// The modules named in a profile or on the command line.
    pub fn from_names(names: &[&str]) -> Result<Modules, String> {
        let mut m = Modules::default();
        for n in names {
            match *n {
                "search" => m.search = true,
                "plan" => m.plan = true,
                "background" => m.background = true,
                "multi-edit" => m.multi_edit = true,
                "agents" => m.agents = true,
                "websearch" => m.websearch = true,
                other => {
                    return Err(format!(
                        "unknown module {other}: known are search, plan, background, multi-edit, agents, websearch"
                    ));
                }
            }
        }
        Ok(m)
    }

    /// The names of the modules that are on.
    pub fn names(&self) -> Vec<&'static str> {
        [
            ("search", self.search),
            ("plan", self.plan),
            ("background", self.background),
            ("multi-edit", self.multi_edit),
            ("agents", self.agents),
            ("websearch", self.websearch),
        ]
        .into_iter()
        .filter_map(|(n, on)| on.then_some(n))
        .collect()
    }
}
