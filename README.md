# axio

A minimal, fast coding agent. One small Rust binary, no runtime, no daemon.

**Status: public beta.** Versions are `0.x`: expect changes between minor
versions, each listed in [CHANGELOG.md](CHANGELOG.md) with breaking ones
called out. [docs/releasing.md](docs/releasing.md) explains the numbering.

Install a release (checked against the release's `SHA256SUMS`):

```sh
# macOS and Linux
curl -fsSL https://axio.sh/install | sh
# Windows, in PowerShell
irm https://axio.sh/install.ps1 | iex
# or with Homebrew (the formula lives in this repository):
brew tap axio-sh/axio https://github.com/axio-sh/axio && brew install axio-sh/axio/axio
```

Those are this repository's `scripts/get.sh` and `scripts/get.ps1`, served
by axio.sh. `get.sh` puts axio, ax, axio-full and axio-min in `~/.local/bin`,
and `get.ps1` puts `axio.exe` in `%LOCALAPPDATA%\Programs\axio`
(`AXIO_INSTALL_DIR` changes the folder, `AXIO_VERSION=X.Y.Z` picks a
version). Neither changes your `PATH`: each says so when another `axio`
comes first on it. Where no binary is published, `get.sh` builds from source
with cargo.

```sh
./install.sh               # from a checkout: axio, ax, axio-full, axio-min
cargo install --git https://github.com/axio-sh/axio --locked axio   # just axio
axio                      # interactive; the first run asks a few setup questions
axio setup                # ask them again (axio setup theme asks one)
axio auth set anthropic   # or set or change it here, or export ANTHROPIC_API_KEY
axio -p "explain src/"    # one answer, then exit
git diff | axio -p "review this"
axio -p --output-format json "list the TODOs"   # the answer as JSON, for a script
axio -c                   # continue the last session in this directory
axio -r                   # pick one of this directory's recent sessions
axio --name "parser bug"  # name the session you are starting
axio sessions --search parser
axio export -o session.md # the last session here as Markdown, to read or pass on
axio settings set effort high   # change a setting without starting a session
axio update               # install the latest release (--check only looks)
axio doctor               # check the install and local configuration
axio gui                  # the desktop app; axio app is the same command (see Pieces)
```

### Shell completions

The completion scripts come from the same command and flag table as the CLI,
including built-in model names and slash commands. Install one for your shell:

```sh
# bash (create the folder first when needed)
mkdir -p ~/.local/share/bash-completion/completions
axio completions bash > ~/.local/share/bash-completion/completions/axio

# zsh: put ~/.zfunc in fpath and run compinit from ~/.zshrc
mkdir -p ~/.zfunc
axio completions zsh > ~/.zfunc/_axio
# Add these before the first `compinit` in ~/.zshrc:
fpath=(~/.zfunc $fpath)
autoload -Uz compinit && compinit

# fish
mkdir -p ~/.config/fish/completions
axio completions fish > ~/.config/fish/completions/axio.fish
```

```powershell
# PowerShell: all new sessions (create $PROFILE first when needed)
axio completions powershell >> $PROFILE
# Or load it only in the current session:
axio completions powershell | Out-String | Invoke-Expression
```

Restart the shell after installation. The scripts cover `axio`, `ax`,
`axio-full` and `axio-min`.

Release binaries for macOS, Linux and Windows are on the
[releases page](https://github.com/axio-sh/axio/releases), each listed in
`SHA256SUMS`. `axio update` downloads the one for your platform, checks its
SHA-256 against that file and replaces the running binary; it only reads
from GitHub when you run it. A copy that something else keeps is left
alone, and `axio update` says what to run instead: `brew upgrade axio` for
Homebrew's, and the app's own update for the copy inside the desktop app.

To uninstall, run the installer again with one word more. It removes what
it installed from the same folder and nothing else:

```sh
# macOS and Linux
curl -fsSL https://axio.sh/install | sh -s -- --uninstall
# Windows, in PowerShell
$env:AXIO_UNINSTALL = '1'; irm https://axio.sh/install.ps1 | iex; $env:AXIO_UNINSTALL = $null
# Homebrew, or cargo
brew uninstall axio
cargo uninstall axio
```

Your keys, settings and sessions are not the installer's to remove: they
stay in `~/.axio/agent` (or `AXIO_HOME`), and the uninstaller says so.
Delete that folder to erase them. A project's own `.axio/` folder stays
with the project.

## Pieces

The desktop app and later optional programs are pieces: their own
executables, named `axio-<piece>`, installed beside `axio` or on `PATH`.
`axio gui` opens the desktop app, and `axio app` is the same command. A
build that includes the `gui` feature runs the app in this process.
A build without it hands the command to `axio-gui`.

A piece can add commands without a change to axio. `~/.axio/pieces.json`
lists them:

```json
{"pieces": [{"name": "dictation", "path": "/absolute/path/to/axio-dictation", "commands": [{"name": "dictate", "summary": "push-to-talk, on this computer"}]}]}
```

`axio dictate` then hands off to that program, or to `axio-dictation` beside
`axio` or in an absolute directory on `PATH` when `path` is absent. A
relative path, and a `PATH` entry that is `.`, empty or relative, is not
used. A command axio already knows stays axio's. If the file is missing,
a symlink, or not this manifest, nothing changes.

`ax pieces add <piece>` will install a piece. That command is not built
yet. Until it is, put `axio-<piece>` beside `axio` or on `PATH` yourself.
If it is not there, axio says it is not installed and names this section.

## Try work in progress

`axd` runs axio from source, or from a dev build published for main or
one pull request, without replacing the `axio` you have installed. Its
settings, sessions and sign-ins stay in their own folder.

```sh
# macOS and Linux, beside the release
curl -fsSL https://axio.sh/install | sh -s -- --dev
```

```powershell
# Windows
powershell -File scripts/get.ps1 -Dev
# or, the same shape as uninstall:
$env:AXIO_DEV = '1'; irm https://axio.sh/install.ps1 | iex; $env:AXIO_DEV = $null
```

`--dev` builds axd from the main branch with `cargo install --locked`.

```sh
axd --pick     # main, an open pull request, several combined, a previous build, or the release
axd --pick --allow-fork    # also list pull requests from forks, built locally
axd            # run the chosen build; arguments pass through (axd -p "hello")
axd --status   # the build that is running, and where its settings live
axd --update   # build the current head of the chosen source, and axd itself when main changed it
axd --help
```

Latest main is the newest `-dev` prerelease when that build's commit is
still main's head (a prerelease whose tag contains `-dev`, never GitHub's
"latest"). axd checks that file against the release's `SHA256SUMS`
before it runs it. When main has moved past that commit, axd says so and
builds main's head locally. One pull request is its Actions artifact from
`pr-build.yml`, and only when `gh` is installed and signed in and the pull
request built one: it builds only when a build input changed or it carries
the `ci:build` label (see `scripts/build-scope.sh`). Otherwise, and for
several pull requests combined, axd builds locally. A pull
request that changes no file under `crates/` or the Cargo files is listed
last as `no binary change` and is not built, since its build would be
main's binary. Picking a pull request approves that exact commit. On launch, at most once an hour,
axd checks whether the chosen source moved. Main may update in the
background (the checksummed `-dev` prerelease when it is still main's head,
or a local build when main has moved past it or none is published). A pull
request with new commits only prints a notice, for example `axd: #173 has new
commits (abc1234); run axd --update to build them`. `--update` is what
builds that new commit. A pull request that merged or closed falls back to
main once a main build is installed; until then the pull request build keeps
running, and `--status` says so. Offline, the current build runs.

A pull request from a fork, one whose head repository is not
`axio-sh/axio` (or no longer exists), runs its own copy of `pr-build.yml`,
so the fork controls its artifact. axd never downloads that artifact.
`--pick` leaves forks out of the menu and says how many it left out; naming
one in a combination is refused, and so is `--update` of one. With
`--allow-fork` (after `--pick` or `--update`) forks are listed as
`(fork: owner/repo)`, and axd prints a warning, then compiles the picked
commit from its trusted clone: that runs the fork's code, `build.rs`
included, on this machine. Before it downloads any pull request's
artifact, axd checks that the pull request still comes from `axio-sh/axio`
at the picked commit, and that the run is a successful `pull_request` run
of `.github/workflows/pr-build.yml` for `axio-sh/axio` at that commit (and
for that pull request, when GitHub names one). If a check fails, it does
not download, and handles the pull request as it would a fork.

axd records the commit it was built from. When main has changed
`crates/axio-dev`, a crate it uses by path such as `crates/axio-core`, or
the workspace's build files since, `--update` builds axd at main's head
from its trusted clone, as it builds axio, and renames
the new binary over the old one (on Windows the running one is moved aside
first). An axd built from local changes or from a commit that is not on
main is left alone, with a notice and the install command that replaces it.

A local build reports the version `scripts/dev-version.sh` gives its commit,
the same as a downloaded dev build: for main, the next patch version after the
last release, `-dev` and the commits since it, such as `0.13.2-dev.32+28e98fe`;
for one pull request, `<version>-pr.<number>+<sha>`. Several pull requests
combined use the main form for their merged commit. axd keeps the binary
of the last three builds, so `--pick` can switch back to an earlier one, and
the source tree of the running build and of the build before it, its
rollback. A tree is a whole cargo target folder (about 100 MB); every other
tree, including one left by a build that failed, is removed once a build is
installed.

The first run can copy API keys from the release: `apiKey` and `baseUrl`
only. Refresh tokens, access tokens, and ChatGPT and MCP sign-ins are not
copied, so sign in once inside the dev build for those. Dev settings live in `~/.local/share/axio-dev/home` (on
Windows, `%LOCALAPPDATA%\axio-dev\home`).

A binary axd downloads is not quarantined by the download itself: only
browsers and some other apps set `com.apple.quarantine`. axd does not
strip attributes. It checks the SHA-256 of a dev prerelease (or, for a pull
request, that the Actions run's full commit is the one that was picked),
marks the file executable, and if
`com.apple.quarantine` is set anyway it stops. Clear it yourself, then run
axd again:

```sh
xattr -d com.apple.quarantine ~/.local/share/axio-dev/bin/<id>/axio
```

To remove axd and leave the release:

```sh
curl -fsSL https://axio.sh/install | sh -s -- --dev --uninstall
```

```powershell
$env:AXIO_DEV = '1'; $env:AXIO_UNINSTALL = '1'; irm https://axio.sh/install.ps1 | iex
```

That removes the `axd` binary only. Delete the cache folder to erase dev
builds and settings.

Runs on macOS, Linux and Windows 11. On Windows it needs
[Git for Windows](https://gitforwindows.org) for `Bash` and hooks
(`AXIO_BASH` points at another bash). Windows has no `sandbox` module;
read-only sub-agents are held to read-only by permission rules instead.

## What it does

- **Four tools**: `Read`, `Write`, `Edit`, `Bash`, with Claude Code's names and
  parameters, so hooks written for Claude Code, Codex or Grok match them.
- **Providers**: Anthropic Messages (`anthropic/claude-opus-5-5`, the default)
  and any OpenAI-compatible chat completions endpoint (`openai/<id>`,
  `openrouter/<vendor>/<id>`, or `<name>/<id>` with `<NAME>_BASE_URL`).
  Several can be signed in at once, and `/model` switches between them in the
  middle of a conversation, tool calls included.
- **OpenAI Responses endpoints**: use `responses/<id>` for a server that
  supports the OpenAI Responses API. Set `RESPONSES_BASE_URL` to the API base
  (for example, `https://gateway.example/v1`) and set `RESPONSES_API_KEY` to
  that server's key. Set both environment variables together. `/login responses`
  saves `baseUrl` and `apiKey` under
  `responses` in `~/.axio/agent/auth.json`. The model browser lists models
  from `/models` when the server offers it. You can also select a known ID
  directly with `/model responses/<id>` or `axio -m responses/<id>`.
  Requests stop at redirects. Use HTTPS for remote servers. Loopback addresses
  can use HTTP. To opt in to plain HTTP for a remote server, save the URL and
  key in `auth.json` and set `responses.allowInsecureHttp` to `true` there.
  Axio prints a startup warning naming the host. Plain HTTP bypasses proxies.
- **Subscriptions**: Ollama Cloud (`ollama-cloud/<model>`, key
  `OLLAMA_CLOUD_API_KEY`; a local Ollama's `OLLAMA_API_KEY` is not used) and OpenCode Go
  (`opencode-go/<model>`, key `OPENCODE_GO_API_KEY` or `OPENCODE_API_KEY`).
  `/login` saves either key, `/model` lists the models the account may use
  from the service, and `OLLAMA_CLOUD_BASE_URL` or `OPENCODE_GO_BASE_URL`
  points axio elsewhere. Both are paid by subscription, so axio has no
  per-token price for them; OpenCode Go's decision and embedding models cannot
  chat and are not listed.
- **Sign in with ChatGPT**: `/login chatgpt` uses a ChatGPT subscription
  instead of an API key, through OpenAI's sign-in for third-party agents (it
  lists axio by name on your account). Models are `chatgpt/<model>`, run
  through the Responses API; the token is kept in `auth.json` and refreshed
  before it expires. When the browser is on another machine, paste the address
  it ends on into axio.
- **Keys from a command**: in `~/.axio/agent/auth.json`, an `apiKey` or
  `authToken` can be a program that prints it, such as a password manager:
  `"openai": {"apiKey": {"type": "command", "command": ["op", "read",
  "op://Private/OpenAI/key"]}}`. The list is the program and its arguments,
  run without a shell (write `["sh", "-c", "…"]` to have one) in
  `~/.axio/agent`, with no terminal. Its stdout, less one trailing newline,
  is the key. It runs the first time the key is needed and again once after
  the provider answers 401; it fails when it exits non-zero, prints nothing
  or takes over 10 s, and the error shows only the first line of its stderr,
  with long words and anything it printed on stdout left out. An environment
  variable still wins. `axio auth list` shows `apiKey from a command`.
- **Context**: `~/.axio/agent/AGENTS.md`, then every `AGENTS.md` (or
  `CLAUDE.md`) from the filesystem root down to the working directory.
- **Sessions**: append-only JSONL under `~/.axio/agent/sessions/`, grouped by
  directory. `-c` continues the latest; `-s <file>` opens one.
  `/name <title>` (or `--name` when you start) stores a title on the session
  header, which older readers ignore. `-r`, `--resume` and `/resume` show
  that title, or the first prompt when a session has none. `/sessions <text>`
  and `axio sessions --search <text>` match the title and the first prompt,
  ignoring case. `/fork` copies the session so far into a new file titled
  `<title> (fork)` and continues there; `--fork <id>` does the same from a
  saved session. The original file is left as it was.
  `axio export` prints a session as Markdown: what you and the agent said,
  and each tool call as one line. What came before a compaction is kept,
  and what a rewind took back is left out. It is the latest session in the
  directory unless `-s` names one, and `-o <file>` writes it to a file.
  A call's input and output are left out, because they hold whatever the
  tool saw, secrets included; `--full` adds them.
  Each Write and Edit adds a `change` line: the file's SHA-256 before and
  after, and what it held before the turn, up to 1 MiB a file and 32 MiB a
  session (past that, only the hash), so `/undo` and `/rewind` work after
  `-c`. Export leaves these lines out.
- **Compaction**: at 85% of the model's context window, the conversation is
  replaced by your recent requests (about 20k tokens, verbatim) and a summary
  of everything else. `/compact` does it on demand, and `/compact focus on
  the parser` tells the summary what to keep (text only: over ACP, a
  `/compact` with a file or image attached is refused);
  `AXIO_CONTEXT_WINDOW` and `AXIO_COMPACT_AT` override the numbers.
- **System prompt**: `--system-prompt <text|@file>` replaces axio's base
  prompt, and `--append-system-prompt <text|@file>` adds to it, in `-p` and
  in the terminal. A replaced prompt still has the rules for how AGENTS.md
  files apply, the AGENTS.md files themselves, the skills list, the date and
  the working directory. The settings `systemPrompt` and
  `appendSystemPrompt` do the same, and a flag beats its setting. A flag's
  `@file` is read relative to the working directory; a setting's relative to
  its settings file's folder (`~/.axio/agent`, or a trusted project's root),
  so a checkout never supplies the prompt for your own settings.

## In scripts

`axio -p` prints the answer as text. `--output-format json` prints one
object when the turn ends instead, and `--output-format stream-json` prints
a line for each step first: `start`, then `text` as the answer streams,
`tool` and `tool_end` around each call, `notice`, and the same last object.

```json
{"type": "result", "text": "…", "model": "anthropic/claude-opus-5-5",
 "session": "/…/sessions/…jsonl", "refused": [],
 "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
 "spend": {"usd": 0.0, "unpricedTokens": 0, "onPlan": false}}
```

A turn that fails ends with `"type": "error"` and a `message` in place of
`text`, and axio exits with a failure. `refused` lists the calls that
needed a permission no one was there to give, each with its `name`, `input`
and `reason`, so a script can tell an answer from one that was held back.
`session` is null with `--no-session`. A mistake before the turn starts,
such as an unknown option, is still a message on stderr.

[`examples/workflows/review.yml`](examples/workflows/review.yml) is a GitHub
Actions workflow built on this: it installs axio, reviews a pull request's
diff and posts the answer as a comment.

### Build without the terminal UI

```sh
cargo build --release --locked --no-default-features
target/release/axio -p "explain src/"
```

Use `-p` or pipe a prompt for plain-text answers. JSON output, ACP,
sub-agents and command-line prompts such as `axio auth set`, `axio import`
and `-p -r` are available in this build. A plain `cargo build --release
--locked` includes the terminal UI. `axio update` installs the published
release, which includes the terminal UI.

## Profiles and modules

A profile picks built-in modules, which plugins load, and defaults.

| Profile | Tools |
|---|---|
| `minimal` | Read, Write, Edit, Bash: the Pi-sized core |
| `standard` (default) | the core plus the `search`, `plan`, `background`, `agents` and `websearch` modules |
| `full` | `standard` plus `web` and `sandbox` |

| Module | Adds |
|---|---|
| `search` | `Grep` and `Glob` (ripgrep when installed, a built-in walk otherwise) |
| `plan` | `TodoWrite`, a short task list shown as it changes |
| `background` | `Bash` with `run_in_background`: output goes to a log the model reads, `TaskStop` ends it, and the model hears when it exits. Tasks end when axio exits |
| `agents` | `Agent`: sub-agents, below |
| `web` | `WebFetch`: an http(s) GET, with HTML reduced to text and links kept. With a `prompt`, the fast model answers it from the page and only the answer enters the conversation |
| `websearch` | Web search, with a model on Anthropic's own API (`api.anthropic.com`): the model searches from inside a reply, up to five times a turn, and each search shows as a `WebSearch` call with the pages it found. Anthropic runs it, and bills a cent a search on top of the tokens the results are read as; both are in the session's cost. No tool of axio's runs, so nothing asks first: `"deny": ["WebSearch"]` turns it off |
| `sandbox` | Bash may write only in the project and temporary folders, and has no network unless `"sandboxNetwork": true`; Write and Edit follow the same limits. Seatbelt on macOS, bubblewrap on Linux; not available on Windows. Hooks and MCP servers are not sandboxed |

Choose one with `--profile`, `AXIO_PROFILE` or `"profile"` in settings;
`/profile` shows the current one. `axio profile full` (or `min`, `standard`,
or your own) makes it the default. The command name works too: `ax` is the
same as `axio`, and `axio-full`, `axio-min` or any `axio-<profile>` /
`ax-<profile>` start that profile, because `install.sh` links those names to
the one binary. Your own go in
`~/.axio/agent/profiles/<name>.json`:

```json
{"extends": "minimal", "modules": ["plan"], "plugins": ["guard"], "model": "anthropic/claude-sonnet-5-5", "compactAt": 0.7}
```

`plugins` lists the plugin names to load (`"*"` for all, the default).

## Permissions

axio asks before it runs a command, changes a file, fetches a page or uses an
MCP tool. Reading and searching never ask. A change to a file is shown above
its question: an edit as the lines it would change, a write by its size. The answer can be yes, yes and
don't ask again in this project (saved in `~/.axio/agent/permissions.json`,
never in the repository, so a cloned project cannot grant itself anything),
yes for the rest of the session, or no.

| Mode | What runs without asking |
|---|---|
| `default` | reading and searching |
| `acceptEdits` | reading, searching and file changes |
| `plan` | reading and searching; changes and commands are refused, and the model proposes a plan |
| `bypassPermissions` | everything |

Shift+Tab cycles default → accept edits → plan; the status line shows the
mode when it is not the default. Start in a mode with `--permission-mode`,
`AXIO_PERMISSION_MODE` or `"permissions": {"defaultMode": ...}` in settings
(also in `/settings`); `--dangerously-skip-permissions` is bypass.
`/permissions` shows the mode and rules. Rules use Claude Code's syntax:

```json
{"permissions": {
  "allow": ["Bash(cargo test:*)", "Bash(git status)", "Edit(src/**)", "WebFetch(domain:docs.rs)", "mcp__mobbin"],
  "deny": ["Bash(rm:*)", "Edit(.env)"]
}}
```

`Bash(git log:*)` allows `git log` and anything after it. A command joined
with `&&`, `;` or `|` runs only when every part is allowed, and commands with
`$(...)`, `${...}`, backticks, `<` or `>` never match an allow rule, so they
ask. Deny rules win, even over bypass. A Bash deny rule checks every command
in the line, nested ones included, past assignments and wrappers such as `env`
or `sudo`. While any Bash deny rule is set, bypass mode runs without asking
only commands written in plain shell: words, quotes, `$NAME`, `;`, `&&`,
`||`, `|` and simple redirections. Anything else (here-documents, `$(…)`,
`((…))`, `case`, functions, backslashes, `!`) asks first, as does a command
whose program is named by an expansion, a wrapper given options, or anything
that runs other commands (`bash -c`, `eval`, `xargs`, `find -exec`, `trap`).
Deny rules cannot see what a script or another program runs, so treat them as
a guard against mistakes, and use the `sandbox` module or a container for a
hard boundary.

For the dispatch store, Axio's Bash check covers recognized literal words
and redirect operands, including supported home prefixes. Variables other
than HOME, command substitutions, globs, and computed paths need the full
profile's OS sandbox. This includes changing into the dispatch directory
and then referring to its contents by a relative path.

Web search (the `websearch` module) is the one thing nothing asks about:
Anthropic runs each search inside a reply, so there is no call for axio to
hold, and hooks do not see it. The deny rule `WebSearch` turns it off, in
every mode.
Sub-agents follow the same mode and rules, and their questions come to your
terminal. Without a terminal (`-p`), a call that would ask is refused with a
note on how to allow it. PreToolUse hooks can still allow, deny or ask.


### Durable dispatch

The optional dispatch piece treats Axio's agent tools as the adversary.
Arbitrary code running as the same user is out of scope. The protected
dispatch path blocks Write and Edit. The Bash check covers recognized
literal words and redirect operands, including supported home prefixes.
Variables other than HOME, command substitutions, globs, relative paths
after changing into the dispatch directory, and other computed paths
need the full profile's OS sandbox. Dispatch binds approvals to a CLI
generation and the jobs file's identity and modification time. A detected
rewrite pauses jobs before they can fire. Real unattended firing stays
gated off until the owner approves it. See the [dispatch crate](crates/axio-dispatch/README.md).

## Sub-agents

The `Agent` tool hands a self-contained task to a sub-agent: another `axio`
process (about 4 MB) with only the tools, instructions, model and context its
role needs. It returns only its final answer, capped at 8,000 characters; its
full transcript is saved as its own session, under the directory's
`agents/` folder, which `-c` and `-r` do not list. Several `Agent` calls in
one reply run at once (up to four), one spinner line shows what they are
doing, and Esc stops them all.

Roles are markdown files in Claude Code's agent format, so Claude Code agents
work unchanged. `axio agents` lists them. Four are built in:

| Role | Tools | Model, effort | Sees | Sandbox |
|---|---|---|---|---|
| `explore` | Read, Grep, Glob | the main agent's | brief | read-only |
| `research` | WebSearch, WebFetch, Read | the main agent's | brief | read-only |
| `review` | Read, Grep, Glob, Bash | the main agent's, high | rules | read-only |
| `code` | Read, Write, Edit, Bash, Grep, Glob | the main agent's | rules | the main agent's |

A role may list MCP tools by name or as `mcp__server__*`. Sub-agents start no
MCP servers of their own: the main agent runs those calls on its servers and
passes the results back, and refuses tools the role was not given.

Add or replace roles in `~/.axio/agent/agents/<name>.md`, a plugin's
`agents/` folder or a trusted project's `.axio/agents/`; a later one replaces
a role of the same name.

```markdown
---
name: tester
description: Writes and runs tests for a change.
tools: Read, Write, Edit, Bash, Grep, Glob
model: fast          # fast | inherit | choose | provider/model (Claude Code's haiku, sonnet and opus work too)
effort: medium       # inherit | choose | a level
maxTurns: 30         # rounds of tools before it must answer (50 by default)
context: rules       # brief | rules (adds AGENTS.md) | fork (adds a transcript of the conversation)
sandbox: project     # read-only | project | inherit (default)
---
You write tests for the change described in the brief…
```

Built-in roles use the main agent's model and effort; a role runs on a
smaller model only when you set it, for example
`"subagents": {"roles": {"explore": {"model": "fast", "effort": "low"}}}`.
`fast` is `subagents.fastModel`, else Haiku 4.5 on Anthropic or
`gpt-6-luna` on a ChatGPT sign-in, else the main agent's model. A sub-agent's
sandbox is never looser than the main agent's. Settings, all optional:

```json
{"subagents": {
  "nesting": 0,
  "parallel": 4,
  "fastModel": "anthropic/claude-haiku-4-5",
  "choices": ["anthropic/claude-haiku-4-5", "chatgpt/gpt-6-luna"],
  "resultLimit": 8000,
  "fast": false,
  "roles": {"review": {"model": "inherit", "effort": "choose"}}
}}
```

`nesting` is how many levels below the main agent may start sub-agents of
their own (none by default). `choices` limits what the main agent may pick for
roles set to `choose`. `roles.<name>` overrides `model`, `effort`, `context`,
`maxTurns` or `sandbox` without editing the file.

## Using what other harnesses already have

`axio import` looks at Claude Code, Codex, Grok Build and Pi on this machine:
their hooks, installed plugins, MCP servers, skills and Claude Code's
sub-agents (`~/.claude/agents`), which become roles. It lists each item
with its version, the harness and its version, and whether it works as is,
partly (and what is missing) or not at all, then asks: import everything that
works, choose, later, or never ask. Accepted items are used where they are, so
updates in the other harness carry over; answers are kept in
`~/.axio/agent/imports.json`.

This is off by default. Accepting something sets
`"importFromOtherHarnesses": "ask"`, so accepted items load and new ones are
offered at start; set it to `"off"` (or pass `--no-import`) to stop. Codex and
Grok keep MCP servers in TOML, which axio reads with a small built-in reader.

## Settings and trust

Set `"hyperlinks": false` to turn off clickable links. Axio enables them
when stdout is a terminal. Replies link only to web pages. Tool output can
also link to non-executable text, source and image files inside the project.
HTML, SVG, scripts and installers are excluded.

`~/.axio/agent/settings.json` holds `model`, `effort` and `profile`, and
`compactModel` (`fast`, `inherit` or a model) for the model that writes
compaction summaries; it defaults to the main model. `systemPrompt` and
`appendSystemPrompt` replace or add to the system prompt, as the flags do.

Fast mode runs the same model up to 2.5x faster at a higher price, on the
models that have it: Claude Opus 5.5 ($8 / $40 per million tokens), Fable 5.2
and Mythos 5.2 ($16 / $80), and as a research preview Opus 5 and Opus 4.8
($10 / $50). It is off by default: `/fast` turns it on or off for the session
and says the price, `"fastMode": true` makes it the default, and the header
shows `fast` while it applies. Sub-agents and side jobs (compaction, WebFetch
prompts) never use it unless `"subagents": {"fast": true}`. If the provider
refuses fast mode with a rate limit (zero without preview access), axio
continues at standard speed for the rest of the session.
`/effort <level>` changes reasoning effort for the session, and `/ultra`
turns ultra on or off on a model whose list offers it (`--ultra` starts with
it on). A
project's `.axio/settings.json` overrides them, but project configuration
(`.axio/`, `.mcp.json`) can make axio run programs, so it loads only after you
trust the project: axio asks once, remembers the answer in
`~/.axio/agent/trust.json`, and `--trust` or `--no-project-config` decide it for
one run. Flags beat environment variables, which beat settings.

`axio settings` reads and changes these files without starting a session,
signing in or touching the network, so it works on a fresh machine or
offline. With no arguments at a terminal it opens the list `/settings` shows.
Like `/settings`, it saves each change as it is made rather than on Esc, so
a closed terminal or Ctrl-C never loses a change; Esc leaves. For scripts:

```sh
axio settings get effort
axio settings set statusLine.afterTurn '["context","speed"]'
axio settings set fastMode true      # the value is JSON when it parses, else text
axio settings set compactModel null  # null removes the key
axio settings set compactModel -- --project  # after --, a value can start with -
axio settings list --json            # every setting that is set
axio settings path                   # the files in effect, in the order they apply
```

`get` and `list` show the values in effect, merged as a session merges them:
the project file over yours, a `null` leaving your value, and hooks from both
files. Keys are dotted; an unknown one is refused with the closest known key
named (hook events too). A value a session would refuse at start, such as an
unknown `permissions.defaultMode` or a rule that does not parse, is refused,
and so is a value of the wrong kind. Writes keep the file's other keys and
nesting, hold a lock beside the file (`.settings.json.lock`) so two writers
never lose each other's change, and replace the file whole through a
temporary file at `0600`, as `auth.json` is written. A file that does not
parse, is not a JSON object or is not a regular file is never written over.

`--project` reads and writes this project's `.axio/settings.json` instead.
It says whether the project is trusted before writing, writes an untrusted
project only with `--force` (its settings apply once you trust it), and
refuses a `.axio` folder or settings file that is a link, or a settings file
that is not a regular file, so a project cannot point the write elsewhere.
Options come before the command; the list itself always changes your own
settings, so `--project` works with `get`, `set` and `list`.

`"gitContext": true`, or `--git-context` for one run, adds a short git
summary after the working directory in the system prompt. Axio collects it
when you send the first prompt. It reads the branch or detached commit ID
directly from Git metadata, including linked worktrees. In a trusted
project, it also runs bounded Git commands for the number of modified and
untracked files and the last three commit subjects. For an untrusted
project, it includes recent commit subjects when available in the local
reflog. The section is at most 300 bytes and stays off by default.

## First run and `axio setup`

The first time axio starts at a terminal and the model it would use has no
sign-in, it asks a few questions before the session opens, so the answers
(model, profile, imports) build the first session. They come in this order,
each with a default and skippable with Esc:

1. **Sign in to**: Anthropic, a ChatGPT subscription, OpenAI, OpenRouter,
   Ollama Cloud, OpenCode Go or another OpenAI-compatible endpoint. The
   default is the first provider with a key already in the environment.
2. **Default model**: that provider's models, on axio's default where the
   list has it. With no list, nothing is typed in (it would be saved and
   sent as the model): `axio settings set model <provider>/<model>` sets it.
3. **Import from other tools?**: only when `axio import` would find
   something. Default: no. Yes takes skills and roles only: hooks, plugins
   and MCP servers start programs, so they wait for `axio import`, which
   lists each with what it runs.
4. **Profile**: minimal, standard or full (see "Profiles and modules").
   Default: standard. The installer's `preset` in `pieces.json` does not
   answer it; only a profile in settings does.
5. **Theme**: dark, light or none (no colour). Default: dark, or none when
   `NO_COLOR` is set. Dark and light look the same today: both use the
   terminal's own palette, and `light` is kept for when they differ.
   `axio settings set theme` takes only these three.
6. **Pieces to add**: the desktop app, dictation, both or none, noted in
   `~/.axio/pieces.json` for when pieces can be installed. Default: none.

Each answer is saved as it is given (`pieces.json` and `imports.json`
under the same lock and whole-file replace as settings, created at 0600), and a question whose answer is already on
disk (in settings, or in `~/.axio/pieces.json` from the installer) is not
asked. The sign-in check is for the model axio would use: an `auth.json`
with only MCP sign-ins, or another provider's key or `<NAME>_BASE_URL`, is
not one. Setup is marked begun (`~/.axio/agent/setup.started`) before its
first question and finished (`setup.done`) after its last, so a run cut
short, even right after signing in, picks up at the next question. Once
`setup.done` is there, a start looks at that one file and nothing more; an
older install whose model already works gets it on its first start.
`axio setup` asks every question again with the current answers as
defaults, and `axio setup <step>` (`sign-in`, `model`, `import`, `profile`,
`theme` or `pieces`) asks one.

Only a terminal a person can answer asks: stdin and stdout both terminals,
and `CI` unset. Anything else never asks about signing in, `axio -p -r`
included, which stops before it lists sessions. `-p`, a piped prompt, a
redirected stdout, `axio work` and `CI` print one line naming what to run,
such as `axio: not signed in; run ax setup or set ANTHROPIC_API_KEY`, and
exit non-zero; with `--output-format json` or `stream-json` that line is
the `message` of the format's closing `error` object on stdout. `axio acp`
is the exception: its handshake, `session/new`, `session/list` and
`session/load` need no sign-in, so a client can show sessions, and a
`session/prompt` that needs one is answered with ACP's "authentication
required" error (`-32000`) carrying the same line.

## Hooks and plugins

Hooks are commands axio runs at fixed points, in the format Claude Code, Codex
and Grok Build use: the event arrives as JSON on stdin, and the hook answers
with its exit code (2 blocks, with stderr as the reason) or JSON on stdout
(`decision`, `continue`, `systemMessage`, and `hookSpecificOutput` with
`permissionDecision`, `updatedInput` or `additionalContext`).

| Event | When | A hook can |
|---|---|---|
| `SessionStart` | session opens or resumes | add context |
| `UserPromptSubmit` | before a prompt is sent | block it, add context |
| `PreToolUse` | before a tool runs | allow, deny, ask you, rewrite the input |
| `PostToolUse` | after a tool returns | add context, flag the result |
| `Stop` | the model is about to finish | send it back to work (up to 8 times) |
| `PreCompact` | before compaction | add summary instructions, skip it |
| `SessionEnd` | axio exits | observe |
| `SubagentStart` | before a sub-agent starts (matcher: its role) | add context to its brief |
| `SubagentStop` | a sub-agent has answered (matcher: its role) | send it back to work in its own session (up to 8 times) |

Declare hooks under `"hooks"` in a settings file, or ship them in a plugin:
a folder in `~/.axio/agent/plugins/` (or a trusted project's
`.axio/plugins/`) with `hooks/hooks.json`, in the Claude Code plugin layout.
[`examples/plugins/guard`](examples/plugins/guard) blocks destructive commands
and asks before `git push`.
[`examples/plugins/review`](examples/plugins/review) shows the other parts
of a plugin: a command, a skill and a sub-agent role.

```sh
axio plugin install ./examples/plugins/guard     # a folder
axio plugin install owner/repo                   # GitHub
axio plugin install git:host/owner/repo@v1.2     # any git host, pinned
axio plugin list | update [name] | remove <name> # --project for .axio/plugins
```

Installing runs nothing: it copies or clones the plugin, records where it
came from, and lists the hooks and MCP servers it will run from the next
session. `update` refuses a git plugin with local edits.
Matchers support `*`, exact names, `A|B` and prefixes like `mcp__github__.*`.

## Skills and commands

- **Skills** are `skills/<name>/SKILL.md` files with `name` and `description`
  frontmatter. The system prompt lists each one in a line, and the model reads
  the file when a task matches. A skill with `user-invocable: true` can also
  be run as `/name`.
- **Commands** are `commands/<name>.md` files. `/name args` sends the body as
  your prompt, with `$ARGUMENTS` (or `$1` to `$9`) filled in; plugin commands
  also answer to `/plugin:name`. `/help` lists them.

Both are read from a trusted project's `.axio/`, then `~/.axio/agent/`, then
plugins; the first definition of a name wins.

## MCP servers

axio starts MCP servers listed in `~/.axio/agent/mcp.json`, in plugins'
`.mcp.json`, and in a trusted project's `.mcp.json`, in the usual format:

```json
{"mcpServers": {"github": {"command": "github-mcp", "args": ["stdio"], "env": {"TOKEN": "…"}}}}
```

Use `axio mcp add <name> --env TOKEN -- <command> [args...]` to store the
command and arguments as separate values. Repeat `--env NAME` to save environment
variable references. `axio mcp remove|enable|disable <name>` edits the same user
file. Add `--project` to edit the project's `.mcp.json` or use
`axio mcp list --project` to inspect that file.

Remote servers use streamable HTTP (`"type": "http"`, or just a `url`) or the
older HTTP+SSE transport (`"type": "sse"`), with `headers` and sign-ins
(`axio mcp login <name>`) working the same for both.

Their tools appear as `mcp__<server>__<tool>`, so hooks can match them with
`mcp__github__.*`. Local servers run over stdio for the session; a server that
exits is restarted on its next call, and Esc cancels a running call. `timeout`
(milliseconds, default ten minutes) bounds each call. Results keep their text
and text resources; images (PNG, JPEG, GIF or WebP up to 3.75 MB, including
image resources) go to the model after the result; other content such as audio,
binary resources and resource links is named so the model knows it is there.

axio holds MCP tools back: the system prompt lists each tool with a short
line, and the model loads the ones it needs with `LoadTools` (or calls one by
name). A server's own instructions come with the first of its tools the model
loads, not in every request. A loaded tool is offered for the rest of the
session, including after a resume or fork; a compaction drops them until they
are loaded again. `/context` shows the list as "MCP tool list". Sub-agents get
the tools and instructions their role grants from the start.

Remote servers use streamable HTTP:

```json
{"mcpServers": {"tracker": {"type": "http", "url": "https://mcp.example.com/mcp",
                            "headers": {"Authorization": "Bearer ${TRACKER_TOKEN}"}}}}
```

`${VAR}` in `url` and `headers` comes from the environment. A server that
needs an OAuth sign-in says so at start; sign in once with

```sh
axio mcp login tracker     # opens the browser; tokens refresh on their own
axio mcp list              # servers, and which are signed in
axio mcp logout tracker
```

Sign-in follows the MCP authorization spec (protected-resource discovery,
dynamic client registration, PKCE, resource indicators). Tokens are kept in
the `mcp` section of `~/.axio/agent/auth.json`.

## Keys

| Key | Does |
|---|---|
| Enter | send |
| Alt-Enter, Shift-Enter, or `\` then Enter | new line (Shift-Enter where the terminal tells it from Enter) |
| Up / Down | move between lines, then through history |
| Esc or Ctrl-C | stop the running turn (a running command is killed) |
| Enter while a turn runs | send what you typed to the model at its next step, or as the next prompt if the turn ends first |
| Alt-Enter while a turn runs | queue what you typed as a follow-up: it starts as a turn of its own when this one ends (Shift-Enter still adds a line) |
| Up while a turn runs, nothing typed | take the last follow-up back to edit |
| Ctrl-C twice, or Ctrl-D, on an empty line | exit |
| Ctrl-A / Ctrl-E, Alt-B / Alt-F, Ctrl-W, Ctrl-U, Ctrl-K | usual line editing |
| `/` | open the command menu: type to filter, Up/Down to move, Enter runs, Tab completes, Esc closes |
| `!` at the start of a line | shell mode: Enter runs the rest in your shell without the model, Esc stops it (see the commands below) |
| Tab | complete a `/command`, or a path after `@` |
| Ctrl-R | search prompt history (Enter takes the match, Esc cancels) |
| Ctrl-V | paste an image from the clipboard as an `@` mention (`/paste` does the same) |

`@path` in a prompt attaches that file (up to 256 KB), an image (PNG, JPEG,
GIF or WebP, up to 3.7 MB) or a directory listing, so the model does not have
to read it first. Dropping an image file on the terminal pastes its path as an
`@` mention. `/paste`, or Ctrl-V, does the same with an image on the clipboard.

Commands:

- `/model` opens a model browser: providers on the left (`all` searches every
  provider; ones not set up offer sign-in), the highlighted provider's models
  on the right with their context size. It opens on the model in use. Tab
  moves between the two sides, Up/Down move, Enter or Right goes into a
  provider's models, typing filters them, and a name no list holds can be
  typed and used. `/model provider/model` switches directly.
- `/login [provider]` saves an API key, or a name, base URL
  and optional key for any other OpenAI-compatible endpoint; `/logout
  [provider]` removes one. Keys go to `~/.axio/agent/auth.json`.
- `/effort` opens a slider of the levels the current model takes (with each
  level's description when the provider gives one); `/effort <level>` sets it.
  The model browser also shows the effort under the list: Left and Right
  change it for the highlighted model.
- `/ultra` turns ultra on or off, on a model whose list offers it. Ultra is
  a switch beside the effort level and not the top of the scale: while it
  is on, a request carries ultra in the level's place, and the level comes
  back when it goes off.
- `/resume` picks a saved session from this directory to continue. A session
  you named with `/name` is listed by that title; otherwise by its first
  prompt. `/sessions <text>` lists the matches, and `/fork` continues in a
  copy titled `<title> (fork)`.
- Esc twice on an empty prompt (or `/rewind`) lists your messages in this
  session; choosing one cuts the conversation back to just before it and
  puts it in the prompt to edit and send again. When files were written or
  edited since, it offers to put them back too (commands are not undone).
  A file that changed since its turn is named and nothing is rewound.
  Resuming the session keeps the rewind.
- `/history` picks any prompt you typed before, in any session, into the
  prompt to edit.
- A dim status line under the prompt shows the model, how full the context
  is and what the session has cost so far: an estimate from each reply's
  token counts and the published prices of Claude models (fast mode, cache
  reads and writes, web searches, side jobs and sub-agents included). On OpenRouter it
  is what OpenRouter says each reply cost, whichever model answered. A
  ChatGPT sign-in shows "ChatGPT plan"; models without a known price show
  their tokens.
  `/status` repeats it.
- After each turn the default line shows elapsed time, output tokens per
  second, the wait for the first token and how many files the turn wrote.
  A cancelled turn also shows `stopped`. Speed is measured from each
  reply's first token to its end. The spinner shows that speed during
  later steps, and `/status` gives the session average.
  If you set `statusLine.afterTurn`, the spinner shows elapsed time only
  and the line uses exactly the fields you list. An empty list hides it.
  `"statusLine": {"afterTurn": ["context", "output", "cache", "first"]}`.
- Each item on both lines can be switched off: `/settings` → "Under the
  prompt" or "After each turn" (Enter switches an item, Esc saves; it
  applies at once), or in settings.json, where an empty list hides the line:
  `"statusLine": {"underPrompt": ["model", "context", "cost"], "afterTurn":
  ["context", "output", "cache", "time", "speed", "first", "files", "stopped"]}`.
- Code blocks in Rust, Python, JavaScript or TypeScript, Go, shell, JSON,
  TOML, YAML and C show keywords, strings, comments and numbers in your
  terminal's own 16 colours, so its palette decides the look. `"theme"` in
  settings.json, or `/settings` → "Theme", picks `dark` (the
  default), `light` or `none` (code in one colour). `NO_COLOR`,
  `TERM=dumb` (or no `TERM`, outside Windows), or output that is not a
  terminal prints everything without colour, and the markdown as written.
- `/context` shows what fills the context window: a bar, then the system
  prompt, AGENTS.md, skills list, MCP guidance, built-in tools, the Agent
  tool, each MCP server's tools and the messages, with the free space and
  where compaction starts.
- `/settings` lists every setting with its value; Enter toggles, picks or
  asks for a new one and saves it in `~/.axio/agent/settings.json` for new
  sessions.
- `/init [notes]` asks the model to write or improve the project's
  AGENTS.md.
- Long tool output is collapsed to its end; Ctrl-O on an empty prompt (or
  `/output`) shows the last result in full.
- `!command` runs the rest of the line in your shell, in the session's
  folder, without the model and without asking: the output prints as it
  arrives, Esc stops it, and a failing command shows its exit code. It gets
  no keyboard input, so a program that waits for typing gets none. The
  command and its output go to the model with your next message, shortened
  the way tool output is, so it sees what you saw. These are your commands,
  so the `sandbox` module does not apply to them.
- `/mcp` lists MCP servers with their state (tools and transport, signed in,
  disabled, needs sign-in, or disconnected). Choose a server to show its tools
  or manage its HTTP sign-in. Use `/mcp enable <name>` or `/mcp disable <name>`
  to change whether a server is available for the current session.
- `/skills` lists skills and commands, the ones you can run first; Enter runs
  one, or shows where a model-only skill lives. `/agents` lists sub-agent
  roles and shows one in full. `/hooks` lists hooks by event with their
  source, `/plugins` what each plugin provides, and `/status` the model,
  profile, project, session, context and servers at a glance.
- `/new`, `/undo [path]` (put back the files the last turn wrote or edited,
  or one of them; a file changed or replaced since the turn is refused and
  named; a file put back keeps its permissions but not its owner or
  group),
  `/output` (the last tool call's full result), `/compact [focus]`, `/name`,
  `/sessions`, `/fork`, `/profile`, `/session`, `/help`, `/quit`, plus plugin
  commands and skills.

In both, Enter makes the choice the default for new sessions (saved as
`"model"` and `"effort"` in `~/.axio/agent/settings.json`) and Ctrl-S uses it
for this session only (`s` in the effort slider; in the browser Tab switches
sides and typing filters).
Keys typed while a turn runs are kept for the next prompt.

Follow-ups queued with Alt-Enter run one by one, in order, each as its own
turn, once the running turn ends (a line sent with Enter instead joins the
running turn at its next step). Esc stops only the running turn: the queue
stays, listed under the prompt with its count and the first line of each,
and nothing in it starts until you press Enter, on an empty prompt to run
it as it is or after a prompt of your own, which runs first (a `/` or `!`
command leaves it waiting). A turn that fails holds the queue the same
way, and so does Esc after Up took a follow-up back to edit: the text goes
back in the queue. While the queue is shown, Up on an empty prompt takes
the last follow-up back to edit, `/queue` lists it and `/queue clear`
empties it; Esc twice still opens `/rewind`.

## Editors and Axio Atrium (ACP)

`axio acp` serves the [Agent Client Protocol](https://agentclientprotocol.com)
(version 1) on stdin and stdout, so an ACP client such as Zed or Axio Atrium
can run axio as its agent: give the client the command `axio acp`.

Each session is set up as `axio -p` would be in its folder: your settings,
profile, plugins, hooks, skills and MCP servers, plus any MCP servers the
client passes. A project's own configuration loads only if you trusted it
before, in a terminal, or when the client starts `axio acp --trust`;
`--profile <name>` picks a profile. Unlike `axio -p`, it starts with no
sign-in: the handshake and sessions work, and a prompt whose model has no
sign-in gets the "authentication required" error (`-32000`) with the line
naming `ax setup`.

- Changes and commands ask through the client, with the same choices the
  terminal offers. The call a question is about is announced first, with
  its input and, for Write and Edit, the change as a diff, so the client
  can show what a yes would do. The modes are axio's permission modes.
- Model, effort and mode are session options, and so is ultra (`off` or
  `on`) on a model whose list offers it. The model list fills in once
  the signed-in providers have answered.
- `_axio/options` (advertised as `agentCapabilities._meta.axio.options`)
  with a `cwd` answers with the `configOptions` a new session there would
  start with, once the model list is in. Nothing starts for it: no session
  file, MCP server or sandbox. Clients use it to offer the options before
  the first prompt. Its `_meta.axio.signedIn` lists the providers that have
  a credential, the session's own among them when it was set up through
  the environment; when it is empty a first prompt would fail, and a client
  can open axio in a terminal, where the first run offers every way to
  sign in.
- Write and Edit show a diff of the whole file; TodoWrite becomes the client's
  plan; `/compact`, your commands and skills appear as slash commands.
- An Agent call stays open while its sub-agent works: an update names the
  sub-agent as it starts, each tool it starts updates the call, and the answer completes it. The update's
  `_meta.axio.subagent` holds `label`, `status` (`running`, `completed`,
  `failed`), the latest `steps` (each with a `title`), the `tools` count and,
  at the end, a `summary`.
- Each turn ends with a `usage_update` whose `_meta.axio.context` holds
  `parts` (each a `label` and estimated `tokens`, as `/context` shows them)
  and `loadedTools`, the MCP tools the session has loaded.
- Sessions are the usual JSONL files, so a session started in the client can
  be continued with `axio -c`, or by its id with `axio --session <id>`, and
  the other way round (`session/load`); `session/list` shows a folder's
  saved sessions.
- `_axio/rewind` (advertised as `agentCapabilities._meta.axio.rewind`) with
  a `sessionId` and `prompts`, a count of 1 or more, takes the conversation
  back to before the last that many of your messages, as `/rewind` does, and
  answers with the `prompts` kept. Files stay as they are: a client that
  keeps its own checkpoints puts those back.
- `_axio/steer` (advertised as `agentCapabilities._meta.axio.steer`) with a
  `sessionId`, `text` and the client's own `id` for it, sent while that
  session's `session/prompt` runs, gives the model your message at its next
  step, with the results of the tools it ran, as typing during a turn does
  in the terminal. It answers `{"queued": true}` at once, or an error when
  no prompt is running. A turn that is stopping takes none. The ids of
  messages the model never got come back in the prompt's result as
  `_meta.axio.unsteered`; the client keeps their text and sends them next.
- When the client offers file access, Read, Write and Edit go through it: they
  see unsaved buffers, and the editor applies the changes. Commands still run
  in axio, under its sandbox and permission rules, not in the editor's
  terminal. A client that also asks about each write (Axio Atrium does) asks
  twice in the default mode; the Accept edits mode leaves its question only.
- With the sandbox module on, one `axio acp` process serves one project.

## Security and privacy

- **What leaves your machine**: your conversation, the files and command
  output tools read, and AGENTS.md go to the model provider you chose. MCP
  servers get the calls the model makes to them, and WebFetch fetches the
  addresses the model asks for. With web search on, what the model searches
  for goes to Anthropic's search; the sandbox does not limit it. axio sends no telemetry. `axio update` is the
  only time it contacts GitHub.
- **What stays on it**: keys in `~/.axio/agent/auth.json`, sessions, prompt
  history and command logs under `~/.axio/agent/`. On macOS and Linux these
  are readable only by you (folders 0700, files 0600). On Windows they take
  your profile folder's permissions. Sessions and logs hold whatever tools
  saw, secrets included, so treat them like the files themselves.
- **What can run**: commands the model asks for, in your user's name, under
  the permission mode you pick (see [Permissions](#permissions)). A project's
  own `.axio/` folder and `.mcp.json` can start programs, so they load only
  after you trust that project. Credential commands come only from your own
  `auth.json`: no project file, trusted or not, can name one. The `sandbox` module (macOS and Linux)
  confines commands to the project and temporary folders with no network.
- **Updates**: `axio update` installs a release binary only when its SHA-256
  matches the release's `SHA256SUMS`. That guards against a damaged or
  swapped download, not against a compromised release.

Report a vulnerability privately as described in [SECURITY.md](SECURITY.md).

## What it leaves out

`/undo` and `/rewind` put back files written by Write and Edit, not changes
made by commands. Commands run with your user's rights in the working
directory: keep the default permission mode, or use the sandbox, where that
matters.

## Dependencies

- `serde`, `serde_json`: messages and provider JSON
- `ureq`: blocking HTTPS with rustls, so there is no async runtime
- `gpui` and `gpui_platform` 0.3.0 (Apache-2.0), only in a build with the
  `gui` feature: the desktop app (`axio gui`), drawn on the GPU in Rust like
  the rest of axio. The default, CLI-only and `axio work` builds never
  compile them. GPUI tracks the latest stable Rust, so that build needs Rust
  1.100 (`cargo +1.100.0 build --features gui`).

Two workspace crates keep remote screens separate from the CLI.
`axio-protocol` defines the wire messages. `axio-remote` uses them to
manage client state and test reconnects against a fake server. Neither
crate ships in the default binary.

Axio started as a Rust CLI agent in 2026. This repository is a fresh start on
that idea; the desktop app that grew out of it is Axio Atrium.

## Contributing

[CONTRIBUTING.md](CONTRIBUTING.md) says what axio turns down, how to run
the checks and what a change needs.
Questions and feedback go to
[Discussions](https://github.com/axio-sh/axio/discussions).

## Licence

axio is licensed under the [Apache License, Version 2.0](LICENSE).
