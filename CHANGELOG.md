# Changelog

Notable changes to axio. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); numbers are pull
requests in `axio-sh/axio` (formerly `umbra-me/axio`). Versions follow
[Semantic Versioning](https://semver.org); see `docs/releasing.md`.

## Unreleased

### Added

- `/undo <path>` puts back one file the last turn wrote or edited (#284).
- Sessions record each Write and Edit call: its call id, the file's
  SHA-256 before and after, and what the file held before the turn, up to
  1 MiB a file and 32 MiB a session. `/undo` and `/rewind` work after a
  resume, and `Agent::turn_changes`, `turn_file` and `put_file` let a front
  end review a turn's files and keep or put back parts of them (#284).

### Changed

- `/undo` and `/rewind` no longer write over a file that changed since the
  turn: they refuse it and name it, and a rewind then changes nothing.
  Before, they wrote the old contents over whatever the file held. They
  write only the paths the session's change records list, and refuse one
  that another file replaced since, even with the same bytes. They write
  through a temporary file and a rename, keeping the file's permissions
  but not its owner or group, and refuse symbolic links, hard-linked and
  read-only files (#284).

- Axio opens before its MCP servers have connected. A server that takes
  more than 30 seconds in total to connect is left out of the first turn
  with a visible line, and its tools join from the next turn. Before,
  Axio waited up to 60 seconds at start (#229).

## [0.14.0] - 2026-12-11

### Added

- Ollama Cloud and OpenCode Go as providers; their live model lists fill
  the model picker (#183).
- A build without the terminal UI: `cargo build --release --locked
  --no-default-features` makes an `axio` for `-p`, piped prompts, JSON
  output, ACP and sub-agents (#191).

### Changed

- axio is split into crates: `axio-core` (the agent without a front end),
  `axio-tui` (the terminal UI) and the `axio` binary. The release is
  still one `axio` binary, and it runs as before (#170, #171, #174, #175,
  #179, #182, #187).
- Esc and a queued message during a reply take effect without waiting for
  the next input poll (#184).
- **Breaking:** the development tool `ax-dev` is renamed `axd` (#199).

### Fixed

- Signing in with ChatGPT no longer fails when a token refresh reply has
  no scope, and a failed sign-in is logged (#173).
- `--help` on any subcommand prints its help instead of running the
  command (#189).
- Installing from source names the `axio` package, in the README's
  `cargo install --git … --locked axio` and in the installer's build for
  a platform with no release binary; both failed once the repository
  held a second binary (#214).

## [0.13.1] - 2026-12-11

### Fixed

- Saving an "always in this project" rule no longer overwrites a
  `permissions.json` that doesn't parse: it says which file to fix, and
  the rule still applies for the session (#166).


## [0.13.0] - 2026-12-10

### Added

- `axio acp` takes messages into a running turn: `_axio/steer` gives
  the model the text at its next step, and the ids of messages it never
  got come back with the turn (#158).

### Fixed

- `serde_json` moved past RUSTSEC-2026-0650.

## [0.12.0] - 2026-12-05

### Added

- Each tool call's line starts with a mark of its kind in place of the
  same dot for all: `$` for a command, `≡` a read, `+` a new file, `✎`
  an edit, `⌕` a search, `↗` a fetch, `◆` a sub-agent, `☰` the plan and
  `◇` an MCP tool (#150).
- Shell mode. A line that starts with `!` runs the rest in your shell, in
  the session's folder, without the model: no turn, no permission
  question and no tokens. The output prints as it arrives, Esc stops the
  command, and a failing one shows its exit code. The command and its
  output go to the model with your next message, so it sees what you saw.
  A hint under the input says when a line is in shell mode (#148).
- Uninstalling. `curl -fsSL https://axio.sh/install | sh -s -- --uninstall`
  removes axio and its short names from the install folder, and on Windows
  `$env:AXIO_UNINSTALL = '1'` before the PowerShell line does the same. It
  removes only what the installer put there, downloads nothing, names
  another `axio` still on your `PATH`, and says where your keys, settings
  and sessions stay (#147).
- Web search, on by default. With a model on Anthropic's own API, the model
  can search the web from inside a reply, up to five times a turn. A search
  shows as a `WebSearch` call with the pages it found, and what an answer
  cites goes back to the API with the conversation. Anthropic runs the
  search and bills a cent for each on top of the tokens its results are
  read as. Both are in the session's cost, which now counts a prompt as
  often as the provider read it. It is the new `websearch` module, in the
  `standard` and `full` profiles, and the `research` role has it. No tool
  of axio's runs, so nothing asks before a search and hooks do not see it:
  `"deny": ["WebSearch"]` turns it off. A provider that refuses the tool is
  asked again without it (#146).

### Fixed

- The ChatGPT sign-in could end on its own when two axio sessions ran at
  once, as the desktop app runs them: a session saving its MCP sign-ins,
  or `/login`, could write back a refresh token another session had just
  spent, or catch the file half-written and drop the ChatGPT sign-in
  altogether; OpenAI then refuses the next refresh (`invalid_grant`).
  Every change to `auth.json` is now made under the store's lock from
  what the file holds at that moment, and written whole by renaming a
  finished file into place. MCP sign-ins now refresh under the same lock
  (#152).
- A ChatGPT model's thinking summary comes in parts, each from its own
  heading, and they ran together as one line ("**Comparing****Deciding**"
  in the desktop app). Each part now starts on a line of its own (#151).
- `axio update` no longer replaces a copy that Homebrew keeps, or the one
  inside the desktop app, where it would have broken the app's signature.
  It says what to run instead, and `--check` still looks (#147).

## [0.11.0] - 2026-12-03

### Changed

- `axio acp` says what each mode does on the values of its `mode` session
  option, as it already did in `modes`, so a client that draws the option
  can show it (#142).

## [0.10.0] - 2026-12-02

### Changed

- Ultra is a switch and no longer the top effort level. On a model whose
  list offers ultra, `/effort` and the model browser show the ordinary
  levels, `/ultra` turns ultra on or off for the session, and `--ultra`
  starts with it on. While it is on, a request carries ultra in the
  level's place, and the level comes back when it goes off. `axio acp`
  offers it as its own session option, `ultra`, with `off` and `on`. An
  effort of `ultra` that was saved, passed or sent by a client still
  turns it on (#139).

## [0.9.0] - 2026-12-01

### Changed

- A first run with no one signed in offers every way to sign in: a ChatGPT
  subscription, an Anthropic, OpenAI or OpenRouter key, or another
  endpoint, and then that provider's models. Before, it asked for an
  Anthropic key and ended when none was given, so there was no way to
  reach `/login chatgpt`. Leaving the list still gets a prompt (#136).

### Added

- `axio acp`: the answer to `_axio/options` lists the providers that have
  a credential in `_meta.axio.signedIn`, so a client can tell that no one
  is signed in before a first prompt fails (#136).
- `examples/workflows/review.yml`, a GitHub Actions workflow that reviews a
  pull request with `axio -p --output-format json` and posts the answer as
  a comment (#135).
- A session on OpenRouter shows what it cost, on any model: OpenRouter
  says what each reply cost, and axio adds those up. Before, only Claude
  models through Anthropic had a price, and the rest showed tokens (#134).
- `examples/plugins/review`, a second plugin to copy from: a `/review`
  command, a `commit-message` skill and a `tester` sub-agent role (#133).
- `axio export` prints a saved session as Markdown, to read or to pass on:
  what was said, and each tool call as one line. A call's input and output
  are added only with `--full`, because they hold whatever the tool saw
  (#132).
- `axio -p --output-format json` prints the turn as one JSON object for a
  script: the answer, the model, the session, token counts, what it cost
  and the calls refused for want of a permission. `stream-json` prints a
  line for each step first. A failed turn ends with an `error` object (#131).

## [0.8.0] - 2026-11-29

### Changed

- The terminal shows what a change to a file would do before it asks: an
  edit as its numbered diff, a write by its size and whether it replaces a
  file. Before, the question came first and the diff after a yes. The
  question names the file from the working directory when it is in it
  (#127).
- Installing: `scripts/get.sh` says which `axio` your `PATH` starts when it
  is not the copy just installed, ends with what to run next, and builds
  from source with cargo where no release binary is published. In a Windows
  shell it points at the PowerShell installer (#126).
- ACP: a permission question comes with the call it is about: its kind,
  its input, the files it works on and, for Write and Edit, the change as a
  diff. Before, a client learned these only once the call had been allowed,
  so it could show the question's words but not what a yes would do (#125).

### Added

- `axio app` opens the desktop app on a Mac, and says where the app stands
  when it is not installed (#128).
- `scripts/get.ps1` installs the Windows release binary from PowerShell
  (`irm … | iex`), checked against `SHA256SUMS` like `get.sh` (#126).
- `axio acp` answers `_axio/rewind`: the conversation goes back to before
  the last few of your messages, so a client that undoes a turn's files can
  take the agent's memory of it back too; advertised as
  `agentCapabilities._meta.axio.rewind` (#124).
- `--session` takes a session's id as well as its file, so a session a
  client started can be opened in the terminal by the id the client holds
  (#124).

### Fixed

- A permission question wider than the terminal wraps, with its hint under
  it. Before, answering one left its wrapped lines on the screen (#127).

## [0.7.0] - 2026-11-27

### Added

- `axio acp` answers `_axio/options`: the model, effort and mode a new
  session in a folder would start with, without starting one, so a client
  can offer them before the first prompt; advertised as
  `agentCapabilities._meta.axio.options` (#120).

## [0.6.0] - 2026-11-23

### Added

- `axio acp` shows sub-agents at work: each Agent call reports the tools its
  sub-agent runs and ends with the sub-agent's answer, and
  `_meta.axio.subagent` carries the same for clients that draw it. Before,
  the call stayed in progress after the sub-agent finished (#116).
- Each `axio acp` turn ends with what fills the context, part by part, and
  the MCP tools the session has loaded, in `_meta.axio.context` (#117).

### Changed

- MCP tool definitions are held back: the system prompt lists the tools, and
  the model loads the ones it needs with `LoadTools`, so a large server no
  longer rides along on every request (#114). Every server's tools wait,
  whatever their size, and a server's instructions come with its first
  loaded tool instead of in every request (#117).

## [0.5.0] - 2026-11-23

### Added

- ACP: `usage_update` carries what the session has cost so far, priced as
  the terminal prices it, when every token in it has a known price (#112).

### Fixed

- A permission question about a command that starts by changing into the
  working directory leaves that out, so a client shows the command itself
  rather than a long path cut short (#111).

## [0.4.0] - 2026-11-23

### Added

- ACP: `session/fork` copies a session's history into a new session for
  another folder, so a client can ask about a conversation on the side while
  the original goes on untouched; advertised as `sessionCapabilities.fork`
  (#107).
- ACP: after each request a `usage_update` says how full the context is
  (tokens in use and the model's window), and each turn's reply carries the
  session's running token totals, so a client can show both (#109).

## [0.3.0] - 2026-11-16

### Added

- ACP: `session/list` lists saved sessions, and when the client offers file
  access Read, Write and Edit go through it, so they see unsaved buffers and
  edit diffs start from them (#100).

### Changed

- Windows is supported, no longer experimental: build, tests, `e2e/acp.py`
  and the interactive terminal through ConPTY are verified on Windows 11.
  Still true: no `sandbox` module, and Git for Windows is needed for `Bash`
  and hooks (#102).

### Fixed

- ACP: replayed tool calls keep their file locations (#100).
- In a folder under your home folder that is not a git repository, the
  home folder's own `~/.axio` made the whole home folder the project: a
  trust question about it on Windows, and with the sandbox module, writes
  allowed across the home folder rather than the project (#101).
- With no one to ask (`-p`, sub-agents), a refused call no longer suggests
  `--permission-mode acceptEdits` when that would not allow it, for example
  a command in that mode; it names a matching allow rule instead (#103).
- `/status` says "1 turn", not "1 turns" (#103).

## [0.2.0] - 2026-11-16

### Added

- `axio acp` serves the Agent Client Protocol (version 1), so Zed, Axio
  Atrium and other ACP clients can run axio: sessions with load, permission
  questions, diffs, plans, slash commands, and model, effort and mode
  options (#93). Replies either side of a tool call stay separate
  paragraphs (#96).
- Install a release with `scripts/get.sh` (`curl … | sh`, checked against
  `SHA256SUMS`) or with Homebrew from the formula in this repository (#94).

## [0.1.1] - 2026-11-13

### Fixed

- On Linux without a working bubblewrap (not installed, or blocked from
  making namespaces as on Ubuntu 24.04), the read-only sub-agent roles
  (`explore`, `review`, `research`) ran no work and ended at once. They now
  fall back to permission rules, as on Windows: file changes are refused and
  every command asks (#90).

## [0.1.0] - 2026-11-13

The first public beta. Everything below was built before the first release.

### Added

**Core** (started 2026-11-11)
- One Rust binary with Read, Write, Edit and Bash; Anthropic and
  OpenAI-compatible providers; JSONL sessions in `~/.axio/agent/sessions`;
  AGENTS.md (or CLAUDE.md) discovery.
- Prompt editor, Esc or Ctrl-C to stop a turn, and compaction near the end of
  the context window (#1). Codex-style compaction (recent requests plus a
  summary), head-and-tail Bash output with a log file, SIGTERM then SIGKILL,
  `replace_all` for Edit (#2).
- Retries on overload, rate limits and dropped connections (#23).
- `/undo` puts back the files the last turn wrote or edited (#26).
- `@path` attaches files and folders, with Tab completion (#31); images by
  `@path` or by dropping them on the terminal (#33); Read shows images to the
  model and refuses binary files (#34).
- `axio -r` picks a recent session (#35); `/output` shows the last tool call's
  full result (#36); typing during a turn steers it at the next step (#37).

**Configuration and extensions**
- Claude Code tool names, `settings.json` and project trust (#4).
- Hooks in the Claude Code format: SessionStart, UserPromptSubmit,
  PreToolUse, PostToolUse, Stop, PreCompact and SessionEnd (#5).
- MCP: stdio servers (#6), streamable HTTP with headers and `${VAR}` (#13),
  OAuth sign-in with `axio mcp login | list | logout` (#14), the older
  HTTP+SSE transport (#61), images and resources passed to the model (#60), and
  each server's own instructions in the prompt (#63).
- Skills and slash commands in the Claude Code layout (#7).
- Profiles (`minimal`, `standard`, `full`) and the `search`, `plan` and
  `background` modules (#8); `web` and `sandbox` modules (#12); `axio-<profile>`
  and `ax` command names and `axio profile <name>` (#16).
- `axio plugin install | list | update | remove` (#9).
- `axio import` offers hooks, plugins, MCP servers and skills from Claude Code,
  Codex, Grok Build and Pi (#10), opt-in only (#17).
- `~/.axio/agent/auth.json` for provider keys and MCP tokens, with
  `axio auth` (#15).

**Terminal**
- Streamed markdown, a spinner with elapsed time, compact tool display and a
  first-run key prompt (#18); tool-call progress (#19); thinking summaries in
  the spinner and Tab completion of commands (#21); numbered edit diffs, Ctrl-R
  history search and an exit summary (#22); a running command's newest output
  line (#24); line diffs and calmer failed commands (#25); a recap of where a
  resumed session left off (#27); markdown tables (#30); a line saying what
  compaction did (#32).
- A command menu while typing `/`, and pickers for model, provider and login
  (#44); Sign in with ChatGPT (#45, #46); effort in the model picker and an
  effort slider (#49); browsing models by provider in `/model` (#50). Enter in
  a picker sets the default; Ctrl-S applies to this session only.

**Sub-agents** ([original plan](https://github.com/umbra-me/axio/blob/v0.12.0/plans/subagents.md))
- `axio agent`: a sub-agent's own process, with a JSON task spec in and JSON
  lines out (#53).
- The `Agent` tool and role files in Claude Code's agent format, with four
  built-in roles (`explore`, `research`, `review`, `code`); several sub-agents
  run at once and Esc stops them all; `subagents` settings; `axio agents`
  lists the roles (#55).
- Sub-agents use the main agent's MCP servers (#56).
- `SubagentStart` and `SubagentStop` hooks; `axio import` offers Claude Code's
  `~/.claude/agents` (#57).
- `compactModel`, and an optional `prompt` for WebFetch answered by the fast
  model (#58).

**Terminal panels**
- `/mcp`, `/skills`, `/agents`, `/hooks`, `/plugins` and `/status`, and
  `/help` grouped into sections (#68).

- A status line under the prompt with the model, context use and an
  estimated session cost; Ctrl-O shows the last tool result in full; long
  edit diffs are cut to their start (#70).

- `/context`, `/settings` and `/init` (#71).

- Rewind with Esc twice or `/rewind`, optionally putting back files changed
  since, and `/history` to pick a past prompt (#72).

- Output speed (tok/s) and time to first token after each turn and in
  `/status` (#73).

- Each status line item can be switched on or off in `/settings` or
  `statusLine` (#74).

- Permission modes as in Claude Code: `default` asks before commands, file
  changes, fetches and MCP tools; `acceptEdits`, `plan` and
  `bypassPermissions`; Shift+Tab cycles them; `permissions.allow`/`deny`
  rules in Claude Code's syntax; answers saved per project in the user's own
  folder; sub-agents ask through the main terminal (#76).

**Models**
- Fast mode as an opt-in toggle on models that have it: `/fast`,
  `"fastMode"` in settings, the price shown when it turns on, standard speed
  when the provider refuses it (#66).

**Updates**
- `axio update` installs the latest GitHub release for this platform after
  checking its SHA-256 against the release's `SHA256SUMS`; `--check` only
  reports whether one is available.

**Project**
- Licensed under Apache-2.0 (#67).
- Windows (experimental): builds with the MSVC toolchain and runs in Windows
  Terminal or the console; Bash and hooks run in Git Bash, and a stopped
  command's whole process tree ends. Without a sandbox, read-only sub-agent roles are
  kept read-only by permission rules: file changes are refused and commands
  ask first.

**Testing**
- Terminal checks in `e2e/` (`sh e2e/all.sh target/release/axio`) and a Linux
  container run (`sh e2e/linux.sh`) (#59).
- GitHub Actions: fmt, clippy and tests on Linux, macOS and Windows, and the
  terminal checks on Linux and macOS, for every pull request.

**Releases**
- README status (public beta), a security and privacy section, and
  `SECURITY.md` for private vulnerability reports.
- Pushing a `vX.Y.Z` tag publishes static binaries for macOS, Linux and
  Windows with `SHA256SUMS` and the changelog section; `docs/releasing.md`
  describes versions and the steps.

### Changed
- **Breaking:** tools renamed to Claude Code's names, and configuration moved
  to `settings.json` with project trust (#4).
- **Breaking:** axio now asks before running commands and changing files;
  `--permission-mode bypassPermissions` (or `defaultMode`) restores the old
  behaviour (#76).
- `/provider` removed now that `/model` browses providers (#51).
- Built-in sub-agent roles run on the main agent's model and effort by
  default; a smaller model is opt-in per role (#64).

### Removed
- Fast mode, added in #19, was removed in #20 (back as an opt-in toggle in
  #66).

### Fixed
- Resumed sessions compact correctly, and refused tool calls are shown (#11).
- The spinner follows terminal resizes (#28).
- Crashes, wrong diff anchors and stalls found in review (#29); stray keys no
  longer stop turns, and other review fixes (#39).
- Queued lines after a command's output (#38).
- The newest prompt is shown after compaction, and the system prompt counts in
  the estimate (#40); "1 message", not "1 messages" (#41).
- Problems found testing every feature live (#42); quieter imported items and
  a clear message when a server refuses sign-in (#43).
- The ChatGPT sign-in refreshes once across sessions (#47).
- Sub-agents read keys saved in `auth.json` (#54).
- A read-only sub-agent cannot change a project that lives in a temporary
  folder (#62).
- Session transcripts, prompt history and tool output logs are private to
  the user: `~/.axio/agent` is kept at 0700, new files are 0600, and output
  logs moved from a shared `/tmp/axio` to `~/.axio/agent/logs` (#75).
- Up and Down keep walking history past `/command` entries instead of
  stopping in the command menu (#69).

### Security

Found by a pre-release review.

- A prefix allow rule such as `Bash(cat:*)` no longer approves commands with
  process substitution, `${…}`, input redirection or here-documents; they ask.
  Deny rules also see commands nested in `$(…)`, `<(…)`, backticks,
  brackets, quotes and after `NAME=value`.
- Path rules for Read, Edit and Write judge where a symlink really leads: an
  allow rule must hold for both the written and the real path, and a deny
  rule refuses either.
- The sandbox no longer lets Write or Edit escape through a missing folder
  followed by `..`.
- Read-only sub-agents without a sandbox (Windows) ask before every command,
  even ones the main agent's rules allow.
- Requests to model providers, MCP servers and sign-in endpoints no longer
  follow redirects, which carried headers such as `x-api-key` to the server a
  redirect named.
- WebFetch follows redirects only on the same site (or from http to https);
  a redirect elsewhere comes back as a new address for the model to fetch,
  which needs its own permission.
- Hooks leave `${CLAUDE_PLUGIN_ROOT}`, `${AXIO_PROJECT_DIR}` and the like to
  the shell instead of pasting the path into the command, so shell syntax in
  a folder name cannot run; installed plugin names are limited to letters,
  digits, `-`, `_` and `.`.
- Text from the model, commands, MCP servers, resumed sessions and error
  bodies is cleaned of terminal sequences before it is shown, so it cannot
  write the clipboard (OSC 52), add hidden links, clear the screen or move
  the cursor.
- Bash deny rules split a command line into words and simple commands:
  quoted words stay whole, redirections and their targets are set aside,
  `NAME=value` assignments and wrappers (`command`, `env`, `sudo`, `exec`,
  `nohup`, `time`, `nice`) are skipped, `/bin/rm` counts as `rm`, and commands
  inside `"$(…)"` are seen. While a Bash deny rule is set, bypass mode runs
  only plain shell without asking (words, quotes, `$NAME`, `;`, `&&`, `||`,
  `|`, simple redirections); anything else, a program named by an expansion,
  a wrapper with options, or a command that runs others (`bash -c`, `eval`,
  `xargs`, `find -exec`, `trap`, `declare`) asks first, as does an unquoted
  expansion that bash could split into more words or options (`env FOO=$X`,
  `printf $OP`). A randomized test runs thousands of allowed lines through
  the real bash with a stand-in `rm` and fails if one runs it. They remain a
  guard against mistakes rather than a boundary; `SECURITY.md` lists the
  limits.
- Path deny rules also refuse a symlink whose target has a denied name, even
  outside the project, a symlink to nothing yet, and any file with more than
  one hard link.
- WebFetch compares a redirect's port with the scheme's default, and resolves
  query-only and fragment-only redirects against the current page.
