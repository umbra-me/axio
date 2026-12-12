//! The core of axio: everything that does not draw, read keys or talk to the
//! terminal. axio-tui holds the terminal front end and the binary its
//! commands; this crate holds the harness underneath them, so another front
//! end can reuse it.
//!
//! The binary and axio-tui still call these modules by their old paths: they
//! import them, so `crate::message` there is `axio_core::message` here. The
//! modules with a command-line half — `acp`, `auth`, `child`, `export`,
//! `oauth`, `print`, `update`, `workspace` — keep that half in the binary.

/// `axio acp`: the Agent Client Protocol over a reader and a writer the
/// host supplies. Reading stdin and writing stdout is the binary's.
pub mod acp;
/// The turn loop: the model, the tools and again, the tool lists and the
/// turn limit.
pub mod agent;
/// The credential store: `auth.json` keys and tokens, written under a lock.
/// The `axio auth` command, which reads secrets from the terminal, is the
/// binary's.
pub mod auth;
/// One line per ChatGPT sign-in failure: `logs/auth.log`, no token values.
pub mod authlog;
/// Background commands that outlive the call that started them.
pub mod background;
/// Per-call records of the files Write and Edit changed, the session lines
/// that keep them, and the one checked write that puts a file back.
pub mod changes;
/// Sign in with ChatGPT: the token, its refresh and the model list.
pub mod chatgpt;
/// A sub-agent's process: the task spec it reads, the agent it runs and the
/// JSON lines it writes. Reading stdin and writing stdout is the binary's.
pub mod child;
/// Compaction of a conversation into the user's recent requests and a summary.
pub mod compact;
/// The context axio gives the model: the project, its files and its rules,
/// and what fills the context window.
pub mod context;
/// What a session has cost: the provider's report, or published prices.
pub mod cost;
/// The SHA-256, base64url and random bytes OAuth's PKCE needs.
pub mod crypto;
/// A saved session as Markdown. The `axio export` command — argument parsing
/// and where the text goes — is the binary's.
pub mod export;
/// First run: whether anything is signed in, the setup questions and which
/// are answered on disk.
pub mod first_run;
/// Blocking adapter callbacks for turn events and questions.
pub mod front_end;
/// Branch, recent commits and a dirty count for the system prompt.
pub(crate) mod git;
/// Hooks: commands run at fixed points, in the wire format other harnesses share.
pub mod hooks;
/// Offers from other harnesses: hooks, plugins, MCP servers and skills.
pub mod import;
/// The MCP stdio client: `mcp__<server>__<tool>` tools from configured
/// servers, over a process's stdin and stdout.
pub mod mcp;
/// Private, reviewable local memory for suite pieces that opt in.
#[cfg(feature = "memory")]
pub mod memory;
/// The messages of a conversation, and the blocks they are made of.
pub mod message;
/// OAuth sign-in for remote MCP servers, and opening the user's browser for
/// it. Saying that the browser is opening is each front end's.
pub mod oauth;
/// Tool output too long to hand over whole.
pub mod output;
/// Paths the tools and the modules resolve.
pub mod path;
/// Permission modes and rules: what a tool call may do without asking.
pub mod permissions;
/// The plan tool: the short task list the model keeps.
pub mod plan;
/// Plugin management: installing, updating and removing plugins. The
/// `axio plugin` command is the binary's.
pub mod plugin_cli;
/// Plugin folders and the plugins in them.
pub mod plugins;
/// `axio -p --output-format json|stream-json`: a turn as JSON lines on a
/// writer the host supplies, with notices to a sink of its own.
pub mod print;
/// Files only this user can read: transcripts, history and tool output.
pub mod private;
/// Ending the processes the tools and the hooks start.
pub mod process;
/// Profiles: named starting points that pick modules, plugins and defaults.
pub mod profile;
/// Model names and lists, requests to the providers, and their streams.
pub mod provider;
/// Sub-agent roles: the markdown files that describe them.
pub mod roles;
/// The sandbox: where commands may write and which network they may reach.
pub mod sandbox;
/// What `axio work --read/--write` lets the file tools touch.
pub mod scope;
/// The search module: the Grep and Glob tools.
pub mod search;
pub mod secrets;
/// Sessions: the append-only JSONL transcripts of a conversation.
pub mod session;
/// Settings files, project trust and the profiles they point at.
pub mod settings;
/// Skills and slash commands, their expansion, and the small frontmatter
/// reader.
pub mod skills;
/// Reading server-sent events.
pub mod sse;
/// The Agent tool: sub-agents run as `axio agent --attached` processes of
/// the executable the host names.
pub mod subagent;
/// Text from outside axio, made safe to print.
pub mod text;
/// The TOML subset other harnesses' configs use.
pub mod toml_lite;
/// Tool result text shared by emitters and front ends.
pub mod tool_status;
/// The tool types the harness and its modules share.
pub mod tool_types;
/// Read, Write, Edit and Bash, and the modules' tools.
pub mod tools;
/// Replacing the running binary with the latest release, once its checksum
/// matches. Finding the binary, `--check`, the messages and the exit code
/// are the binary's.
pub mod update;
/// The `web` module's WebFetch tool.
pub mod web;
/// `axio work`: the minimal worker.
pub mod work;
/// Opening a workspace: configuration sources, project trust, imports and
/// the agent built from them, with the questions and notices left to a
/// host.
pub mod workspace;

/// A loopback HTTP server the tests serve recorded replies from.
#[cfg(test)]
mod testserve;

/// The tests' allocator, which counts what each thread holds.
#[cfg(test)]
mod testalloc;

#[cfg(feature = "ordered-json")]
fn sorted_json(value: &serde_json::Value) -> serde_json::Value {
    let mut value = value.clone();
    value.sort_all_objects();
    value
}
