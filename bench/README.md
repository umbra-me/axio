# Speed and size baseline

`run.py` measures how long axio takes to build, rebuild and test, how big
and fast the release binary is, and how the terminal UI responds, then
writes one JSON file. No model is called. The terminal measures drive the
release binary in a pseudo-terminal against a local stub provider (an
OpenAI-compatible server on loopback, as in `e2e/`), with temporary `HOME`,
`XDG_*` and `AXIO_HOME` folders.

```sh
python3 bench/run.py                         # everything, includes idle samples and release rebuilds
python3 bench/run.py --only tui,memory       # some sections
python3 bench/run.py --quick                 # one run of each, to try the harness
python3 bench/run.py --out bench/baseline/macos-arm64.json
```

Requirements: Python 3.9 or later and the Rust toolchain. `hyperfine` adds a
second `--version` measure when installed, and `gh` (signed in) adds the CI
section; without them those parts are skipped. The default output is
`target/bench/<os>-<arch>.json`.

`build` runs `cargo clean` several times, and `incremental` edits four
source files and restores them (also on error or Ctrl-C). Do not edit those
files or run other builds in the checkout while it runs.

## Sections

Every timed measure records its samples with `n`, `median`, `min`, `max`
and `stdev`, plus `p95` when there are at least 10 samples. `--runs`
(default 5) sets the runs for builds, rebuilds and tests.

| Section | Measure | Meaning |
|---|---|---|
| `build` | `clean_release`, `clean_debug` | `cargo build [--release] --locked` after `cargo clean`, dependencies included. |
| | `timings_release`, `timings_debug` | One more clean build with `--timings`: the ten slowest units and their front-end (type-check) share. The HTML report stays in `target/cargo-timings/`. |
| `incremental` | `<file>/<profile>` | A comment line inserted at the top of a file, then `cargo build --locked` (`debug`) or `cargo test --workspace --exclude axio-gui --locked --no-run` (`test-no-run`), from warm builds. Each run inserts a different comment. Files: `core-leaf` is `axio-core/src/toml_lite.rs` (only `import.rs` uses it), `core-central` is `axio-core/src/agent.rs`, `tui` is `axio-tui/src/ui.rs`. |
| | `cli/release` | A one-line comment edit to `axio/src/main.rs`, followed by `cargo build --release --locked` using a warm release target. Cargo's release profile controls which work can be reused. |
| `test` | `workspace` | `cargo test --workspace --exclude axio-gui --locked` with the tests already built, and each test binary's own time from the last run. |
| `size` | `release_bytes` | Size of `target/release/axio`. `[profile.release]` sets `strip = true`, so this is already the stripped size. |
| `version` | `python_spawn`, `hyperfine` | Wall time of `axio --version`: 300 runs from Python (includes Python's spawn cost), and `hyperfine -N` when installed. |
| `handoff` | `exec` | Wall time of `ax gui --version` handed to a stub `axio-gui` that prints and exits, placed beside a copy of the release binary. Same Python spawn cost as `version.python_spawn`. |
| `print` | `start_to_request`, `reply_to_first_token` | Launch `axio -p --output-format stream-json` in an empty workspace. Time to receipt of the complete HTTP request body, then from the first SSE content write to the matching JSON text event on stdout. |
| `tui` | `first_frame` | From `fork` to axio's first byte, and to the drawn prompt with the cursor on it (`\r\e[2C`, the marker `e2e/golden_tui.py` waits for). 20 runs after two warm-ups, fresh `AXIO_HOME` each. Also lists any request axio sent the stub before its first frame. |
| `tui` | `tool_calls.one`, `tool_calls.two` | From submitting the prompt to the next prompt after one model reply requests one or two WebFetch calls. The loopback server waits 250 ms per page. The two rows show how much of the delay the calls share. |
| | `first_frame_mcp` | The same prompt, with a stdio MCP server and an HTTP one that waits 300 ms on `initialize`. |
| | `turn.enter_to_request`, `turn.reply_to_first_token` | Type a prompt and wait for its echo. Time Enter to receipt of the complete HTTP request body, then the SSE content write to the reply appearing in the PTY. The stub's request parsing and response preparation are outside both intervals. |
| | `idle_wakeups` | Wakeups per second over five seconds after a one-second settle. Linux sums the voluntary and involuntary context-switch counters across threads present at each snapshot. macOS sums package-idle and interrupt wakeups from `proc_pid_rusage`. |
| | `typing_while_streaming` | The stub streams 1,200 tokens, one every 20 ms. axio does not echo the prompt editor during a turn (`echo_while_streaming` records whether any typed text appeared before Enter), so each of 40 samples types a word and presses Enter, and the measure is Enter to the `queued: <word>` notice. The terminal reader wakes the turn loop on Enter. `stream_token_to_screen` is the time from the stub writing a token to that token reaching the terminal. The process's CPU time and peak RSS for the whole session are recorded too. |
| | `first_frame_heavy` | Time to the first prompt, with 50 skills, 5 plugins (one with a skill, one with an agent, one with `.mcp.json`), 5 stdio MCP connectors that wait 300 ms on `initialize`, a 50 KB `AGENTS.md` and nested instruction files. `key_echo` is a character typed as soon as that prompt is drawn, until it is echoed. A warm-up run checks the first model request contains a skill name and the AGENTS.md text. |
| | `esc_to_stopped` | Esc during a streaming reply to the `stopped` line. On Unix during a turn, Esc can stop immediately if the rest of an escape sequence is not already buffered. |
| `memory` | `idle_rss`, `idle_peak_rss` | Resident size one second after the first frame, and peak resident size over the process's life: `VmRSS` and `VmHWM` from `/proc/<pid>/status` on Linux, `ps -o rss` and `wait4` `ru_maxrss` elsewhere. |
| | `session_in_context` | A generated 60-turn session (240 messages, about 300 KB) resumed with `--session`: time to the prompt, RSS after resume, then one more turn that sends the whole history, RSS after it and peak RSS. |
| | `session_long` | The same with 1,000 turns (4,000 messages, about 5 MB; `--session-turns`). It is over the stub model's 128k-token window, so the next turn compacts first; `next_turn_requests` shows the request sizes. |
| `ci` | `jobs`, `slowest_steps` | Duration of each job of `ci.yml` in the last five successful runs on `main`, from `gh run view --json jobs`, and the four slowest steps per job. |

The generated sessions use the JSONL form `crates/axio-core/src/session.rs`
writes. Each turn is a user prompt, a Bash call, a 60-line result and a
markdown answer. If that form changes, `write_session` must follow, and the
harness fails if axio does not report resuming every message.

## Noise

- **Clean builds** depend on CPU frequency, thermal state, other load and
  the file system cache. Expect 10 to 30 percent spread on a laptop. The
  `--timings` build is not one of the samples.
- **Incremental rebuilds** are short (around a second), so a few hundred
  milliseconds of spread is normal. Compare medians.
- **Test wall time** is dominated by a few slow tests (see
  `per_binary_last_run`); it moves when those change.
- **First exec on macOS**: the first run of a newly built binary takes
  hundreds of milliseconds longer while the system checks it. The harness
  runs `axio --version` three times before timing anything.
- **Request and first-token timings** include loopback and observer scheduling.
  The request timestamp follows the complete body read. The SSE timestamp is
  just before the content chunk is written. The stub waits 100 ms to send
  the stop event and the harness requires the first token before that event.
  The first TUI chunk is a complete Markdown line so it can render immediately.
- **Idle wakeups** are platform-specific counters. The comparison opens base
  and head together and samples both across the same five-second window.
- **Terminal latencies** are a few milliseconds and include Python's own
  scheduling. They are good at catching a jump from 5 to 50 ms, not a change
  from 5 to 6 ms. `stream_token_to_screen` is sub-millisecond on loopback.
- **Memory** is stable to a few hundred KiB between runs. macOS reports
  `ru_maxrss` in bytes. Linux reports it in KiB and, worse, carries the
  high-water mark across `execve`, so the pty child's `ru_maxrss` would
  include the forked Python process (tens of MiB); the harness reads
  axio's own `VmHWM` there instead.
- **CI times** depend on the runner and its caches, and the job set changes
  when `ci.yml` does: read `n` beside each step.

## Platforms

- **macOS and Linux** run every section.
- **Windows** runs `build`, `incremental`, `test`, `size`, `version` and
  `ci`. `print` needs POSIX selectable pipes. `tui` and `memory` need
  `pty` and `wait4`. The report records these skips.
  A Windows version would need ConPTY and the process's
  `PeakWorkingSetSize`.
- **Linux memory** reads `/proc/<pid>/status` (see Noise). Without the
  harness, `/usr/bin/time -v axio ...` prints "Maximum resident set size
  (kbytes)", and `/proc/<pid>/status` has `VmRSS` and `VmHWM` (peak).
  On macOS the equivalent is `/usr/bin/time -l` ("maximum resident set
  size", in bytes).

## Baselines and budgets

`baseline/<os>-<arch>.json` is a full run on a named machine, with the
machine (CPU, cores, RAM, OS, rustc) and the commit measured. `budgets.json`
proposes a budget per measure: the baseline (median, or p95 for the
queued-notice and token latencies) plus a stated margin, never less than a
minimum slack in the measure's unit, so tiny numbers are not flagged for
jitter.
The budgets are absolute for that machine. Pull requests are held to the
relative rules below instead, because hosted runners differ from this Mac
and from each other.

## Pull request check

`compare.py` measures two builds on one machine and compares them with the
rules in `budgets.json` (`compare.measures`): a measure is over budget when
the head's median exceeds the base's by more than
`max(base median × margin, slack)`. The slack is in the measure's unit, so
scheduler jitter on a 2 ms measure is not a regression. Measures marked
`block` fail the check; `warn` measures are reported and never fail it.

The runtime measures run in rounds that alternate base and head (A B, B A,
...), so drift on the machine (thermal, other load, cache) falls on both.
Each round runs, per binary: 30 `--version` spawns, 4 launches to the first
frame (after two warm-ups), 4 print launches, 4 idle-prompt submissions,
one streamed 300-token reply with 16 queued messages, 5 Esc stops, one
idle memory launch, and one resume each of the 60- and 1,000-turn sessions.
The two TUIs also share one five-second idle-wakeup window per round. The
table shows each median with its sample count. Source-tree comparisons
prime one fresh target per tree. `--build-runs` times warm one-line CLI
edits in those targets, alternating the tree order. `--clean-release`
reports the initial build times after locked dependency sources have been fetched.

| Measure | Level | Margin | At least |
|---|---|---|---|
| `size.release_bytes` | block | +5% | |
| `version.python_spawn` (`axio --version`) | block | +50% | +1 ms |
| `tui.first_frame.prompt_ready` | block | +50% | +5 ms |
| `print.start_to_request` | warn | +50% | +5 ms |
| `print.reply_to_first_token` | warn | +50% | +2 ms |
| `tui.turn.enter_to_request` | warn | +50% | +2 ms |
| `tui.turn.reply_to_first_token` | warn | +50% | +2 ms |
| `tui.idle_wakeups` | block | +25% | +1 wakeup/s |
| `tui.first_frame_mcp.prompt_ready` | block | +50% | +5 ms |
| `tui.first_frame_heavy.prompt_ready` | block | +50% | +5 ms |
| `tui.first_frame_heavy.key_echo` | block | +50% | +5 ms |
| `tui.typing_while_streaming.stream_token_to_screen` | block | +50% | +2 ms |
| `tui.typing_while_streaming.enter_to_queued_notice` | block | +25% | +8 ms |
| `tui.esc_to_stopped` | block | +25% | +5 ms |
| `memory.idle_rss` | block | +15% | +1 MiB |
| `tui.typing_while_streaming.rss_after_reply` | block | +15% | +1 MiB |
| `memory.session_in_context.resume_to_prompt` | block | +50% | +5 ms |
| `memory.session_in_context.peak_rss` | block | +15% | +1 MiB |
| `memory.session_long.resume_to_prompt` | block | +50% | +5 ms |
| `memory.session_long.rss_after_resume` | block | +15% | +1 MiB |
| `memory.session_long.peak_rss` | block | +15% | +2 MiB |
| `build.release_workspace` (historical reports) | warn | +15% | +10 s |
| `build.clean_release` and report-only `build.clean_debug` | warn | +15% | +5 s |
| `incremental.cli/release` and other report-only `incremental.*` rows | warn | +25% | +0.25 s |
| `test.workspace` (reports only) | warn | +30% | +2 s |

Why these block: size is exact; memory moves by a few hundred KiB between
runs; the latencies are medians of many samples from the same runner minutes
apart, and their allowance is well above the spread between two identical
builds (below). Build, rebuild and test times swing 10 to 30
percent with the runner's load and caches, and each sample costs from
seconds to minutes, so they only warn. CI job times are not compared: a pull
request's own CI runs alongside this job, and `run.py --only ci` reads
`main`'s history.

Ten runtime rounds yield 300 `--version` samples, 40 first frames, 40
print launches, 40 idle-prompt submissions, 160 queued notices, 3,000
streamed tokens, 50 Esc stops, and 10 of each idle, memory and session
measure per side. The paired idle windows take 50 seconds per comparison.
The new request and first-token rows remain warn-only pending a same-build
comparison on Linux. To choose the original allowances, two identical builds
were compared over 10 rounds on an M5 Max and in the `rust:1.98.1-bookworm` container (4 CPUs),
and the rounds resampled: the 99th percentile of the difference between the
two medians, against each allowance (macOS / Linux):

| Measure | macOS 5 rounds | macOS 10 | Linux 5 | Linux 10 | Allowed |
|---|---|---|---|---|---|
| `version.python_spawn` | 0.65 ms | 0.44 ms | 0.18 ms | 0.13 ms | 1.40 / 1.00 ms |
| `tui.first_frame.prompt_ready` | 2.02 ms | 1.19 ms | 0.68 ms | 0.53 ms | 5 ms |
| `tui.typing_while_streaming.enter_to_queued_notice` | 4.32 ms | 2.82 ms | 8.47 ms | 5.80 ms | 8 ms |
| `tui.typing_while_streaming.stream_token_to_screen` | 0.02 ms | 0.02 ms | 0.06 ms | 0.04 ms | 2 ms |
| `tui.esc_to_stopped` | 7.96 ms | 4.68 ms | 9.15 ms | 6.51 ms | 10.6 / 10.9 ms |
| `memory.session_in_context.resume_to_prompt` | 4.43 ms | 3.38 ms | 2.09 ms | 1.37 ms | 5 ms |
| `memory.session_long.resume_to_prompt` | 5.77 ms | 2.48 ms | 5.29 ms | 3.86 ms | 9.3 / 7.4 ms |
| `memory.session_long.peak_rss` | 0.19 MiB | 0.12 MiB | 0.19 MiB | 0.18 MiB | 4.3 / 4.2 MiB |
| other memory measures | ≤ 0.27 MiB | ≤ 0.13 MiB | ≤ 0.08 MiB | ≤ 0.02 MiB | ≥ 1 MiB |

At five rounds several measures come close to or past their allowance, so
an unchanged pull request would fail by chance; at ten every measure keeps
at least a quarter of it. The queued notice has the wider 8 ms floor: its
samples used to spread evenly over the 20 ms input poll, so its median moved
by up to 6 ms between identical builds on Linux. Since the terminal reader
wakes the turn loop on Enter it sits near 0.1 ms, and a regression to the
poll would move it by 10 ms or more. Hosted runners
are noisier than either machine: raise `--rounds` (a `workflow_dispatch`
input) before widening a margin.

`build.release_workspace` is `cargo build --release --locked` of the two
workspace crates, the dependencies already built: one sample per tree. Both
trees build into one target folder, so the dependencies build once. Cargo
names workspace crates by their path inside the workspace, so the two trees
share those artifacts and cargo judges them by file times; each build
therefore touches its crate roots first, or a tree checked out before the
other was built would look up to date and the comparison would measure one
binary twice. When base and head are byte-identical anyway (a change outside
the crates), the summary says so.

### Running it locally

```sh
# Two source trees, each with its own target under <head-tree>/target.
git worktree add --detach ../axio-main origin/main
python3 bench/compare.py --base-tree ../axio-main --head-tree .

# Two binaries you built; each must be named axio.
python3 bench/compare.py --base /path/a/axio --head /path/b/axio --rounds 4

# Take four warm edits and report the first clean build as well.
python3 bench/compare.py --base-tree ../main --head-tree . --build-runs 4 --clean-release

# Any two run.py reports, for the warn-only build, rebuild and test times.
# Not interleaved: run both back to back on an idle machine.
python3 bench/compare.py --base-report main.json --head-report branch.json
```

It exits 1 when a blocking budget fails, prints the markdown table, and
appends it to `$GITHUB_STEP_SUMMARY` when that is set. `--out file.json`
keeps the samples. The comparison rules have unit tests:

```sh
python3 -m unittest discover -s bench
```

## Ratchets

The comparison above is a fence: each pull request may grow a measure by its
margin, and the next one may spend the same margin again. `ratchet.json`
holds the measures that matter most at a fixed value, `held`, that only goes
down:

| Measure | Held by | Slack |
|---|---|---|
| `size.release_bytes` | `bench.yml` (`ratchet.py`) | none |
| `memory.idle_rss` | `bench.yml` (`ratchet.py`) | 0.25 MiB |
| `memory.session_in_context.peak_rss` | `bench.yml` (`ratchet.py`) | 0.25 MiB |
| `memory.session_long.peak_rss` | `bench.yml` (`ratchet.py`) | 0.75 MiB |
| `overhead.minimal.tokens` | `crates/axio/tests/golden.rs`, every platform | none |
| `overhead.standard.tokens` | `crates/axio/tests/golden.rs`, every platform | none |
| `overhead.worker.tokens` | `crates/axio/tests/golden.rs`, every platform | none |

- **Size and memory** are measured on GitHub's `ubuntu-latest` runner by the
  bench job, with `held` taken from that runner, not from the M5 Max
  baseline. The head's median may not pass `held + slack`; the slack covers
  the runner's noise (about 0.2 MiB between two runs of one build). Timings
  are not held: they vary between hosted runners far more than a ratchet
  could bear, so they stay fenced by the comparison alone. The size is known
  as soon as the head is built, so `compare.py --ratchet bench/ratchet.json`
  fails a size over `held` there, before the timed rounds; `ratchet.py` then
  judges only the measures taken.
- **Per-turn overhead** is the system prompt plus the tool list for the
  built-in `minimal` and `standard` profiles and `axio work` with Read,
  Edit and Grep in an empty project. The test reads the real binary's first
  request to a local stand-in and counts four bytes per token, as `/context`
  and compaction estimate. The counts must match `held` in `ratchet.json`
  exactly. Lower `held` when overhead shrinks.
- **Raising.** A pull request that raises `held` or `slack`, or drops a
  measure, must give that measure a new `"raised"` reason naming the pull
  request; `ratchet.py --base-ratchet` refuses it otherwise.
- **At each release**, run the bench by hand on the release tag and lower
  any `held` the table marks "lower held to this".

### In CI

`.github/workflows/bench.yml` runs on pull requests and main pushes
except for docs-only changes. It also runs nightly and by hand. On Ubuntu
it compares the checked-out commit with its first parent. A manual run
can choose an origin branch and a round count. The default is ten runtime rounds and four warm release
rebuilds per tree. The initial clean release build is reported on main and
nightly, and when a change touches a Cargo manifest, lockfile or Rust
toolchain file. A normal PR job is estimated at **11–14 minutes**, with a
20-minute timeout for runner variation. Each tree starts with its own
empty target and reuses it for the warm edits. A newer push cancels the
older PR run. On main the running comparison finishes and only the latest
pending push waits for a runner. Manual and nightly runs stay independent.

It runs on Linux only. Windows has no pty for the terminal and memory
measures, and Linux runs every measure; a macOS job would repeat the same
code paths and lengthen the queue. Cost is not the reason: hosted runners,
macOS included, are free for this public repository.

## The GUI's speed kit

`gui.py` measures the desktop app (`axio gui`, a build with `--features
gui`) on recorded inputs, from outside the app. The `gui` workflow runs it
on `ubuntu-latest` under Xvfb (960×720) with Mesa's software renderer,
whenever the app or the core interface it reads changes.

```sh
cargo +1.100.0 build --release -p axio --features gui --locked
xvfb-run -a -s "-screen 0 960x720x24" python3 bench/gui.py --head target/release/axio [--base main/axio]
```

Inputs, written fresh each run in the form axio saves: a small session
(8 messages), a long one (10,000 messages, about 12 MB), one whose tool
output is a 5,003-line diff, and a small one into which a long reply
(1,760 pieces) streams, six pieces a frame.

Each run starts `axio gui -s <input> --bench` with `GPUI_MEASUREMENTS=1`.
The app marks its first frame (`window`), the first frame with the session
(`shown`), then scrolls 48 px a frame for 240 frames, streams the reply if
it has one, and says it is `idle`, after which it asks for no frames. GPUI
prints each frame's draw-and-present time, which falls in the phase marked
before it. After the idle mark the harness waits a second, reads `VmRSS`,
counts CPU time from `/proc/<pid>/stat` over three seconds, reads `VmHWM`
and ends the app.

| Measure | Meaning |
|---|---|
| `<input>.window_ms` | Spawn to the window's first frame. |
| `<input>.shown_ms` | Spawn to the first frame with the session in it. |
| `<input>.scroll_frame_p50_ms`, `_p95_ms` | Frame times while scrolling (long and diff). |
| `stream.stream_frame_p50_ms`, `_p95_ms` | Frame times while the reply streams. |
| `<input>.rss_mib`, `<input>.peak_rss_mib` | Resident size once idle (`small` is memory at rest, `long` after the long session), and the peak. |
| `<input>.idle_cpu_pct`, `<input>.idle_frames` | CPU and frames while idle: near zero, and none. |

`gui-budgets.json` holds the rules. Base and head alternate on one runner
and are compared as `compare.py` compares the terminal (head minus base
against `max(base × margin, slack)`); while the base branch has no app, head
is compared with itself, which shows the runner's noise. Idle CPU and idle
frames are held absolutely, and so are ceilings on time, frames and peak
memory at about 1.5 times the first hosted run, so small regressions that
each pass the comparison cannot add up unseen. `baseline/gui-ubuntu-latest.json` is the first
hosted run the budgets were set from. The screenshots of each run (light,
dark, and the long session) and the report are the `gui-speed-kit` artifact.
