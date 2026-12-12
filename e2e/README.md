# Terminal checks

`all.sh` drives a built axio in pseudo-terminals, one Python script per
feature, against local stub model servers: no model is called and nothing is
spent. Each script prints `PASS` or `FAIL` lines; `all.sh` prints only the
failures, the five slowest scripts and a count, and exits nonzero if a script
fails. The longest scripts start first. Results keep their original order.
Local runs default to one script per CPU. The hosted terminal jobs set
`AXIO_E2E_JOBS=6`. Each script has its own home and ports.

```sh
cargo build --release --locked
sh e2e/all.sh target/release/axio
```

On Windows, run the same case list through native Windows Python and ConPTY.
Git for Windows supplies Bash for the shell fixtures.

```powershell
cargo build -p axio --release --locked
python -X utf8 e2e/windows.py target/release/axio.exe
```

The Windows runner prints reasons for Unix-only cases, including checks that
capture the application's exact escape bytes before the terminal renders
them. The binary must be named `axio` or `axio.exe`, because
`axio-<name>` selects a profile. Both drivers use temporary homes.

`linux.sh` runs the checks for both builds and `sandbox_linux.py`
(bubblewrap) in a disposable `rust:1.98.1-bookworm` container. CI uses
`get.py` to install and launch each shipped Linux musl build on its native
runner before uploading it.

After the default checks, build CLI-only axio and check that it rejects a
terminal launch before setup, keeps the line prompts, and still reads piped
stdin on Unix:

```sh
cargo build --release --locked --no-default-features
python3 e2e/cli_only.py target/release/axio
python3 e2e/stdin_wait.py target/release/axio "$(mktemp -d)"
```

Run one full suite at a time; they start many short-lived processes.

## Golden CLI and TUI session

Both tests replay the same eight OpenAI-compatible SSE replies over loopback.
The session uses Bash, Read, Edit, Grep, Write and Glob, then a Bash command
that exits with code 7. Both use fresh workspaces and isolated HOME, XDG and
AXIO directories. No model service, credentials or new dependencies are
required. On Windows, the CLI test uses Git for Windows Bash and makes its
grep available as a fallback if ripgrep is absent.

```sh
cargo test --locked --test golden
cargo build --release --locked
python3 e2e/golden_tui.py
```

The Rust test also runs in the workspace test suite. The TUI test runs as a
standalone macOS and Linux CI step with a 100-column, 30-row PTY. It exits
nonzero and prints a diff on mismatch.

The baseline in `crates/axio/tests/golden/` comes from pre-split commit
`6e1769fb`. It records all eight request bodies, including the system prompt,
tool schemas and results, plus stream-JSON stdout, the PTY transcript and the
final workspace file names and contents. The TUI test also checks prompt
history. Both runs pass `--no-session` to avoid generating session IDs.

Request and CLI snapshots replace the absolute fixture paths, including
Windows path separators, and the UTC date in the system prompt. The PTY
capture keeps ANSI escape sequences and carriage returns. It replaces the
temporary work path and measured elapsed times, omits the speed field that
appears only above a timing threshold, and keeps the first frame of each
spinner draw while replacing the animated glyph and dropping later frames.

To accept an intentional change, record from the chosen built binary, then
review the snapshot diff and rerun both tests without `GOLDEN_UPDATE`.
Run the CLI recording first because the TUI test verifies the same request
and file snapshots.

```sh
export AXIO_GOLDEN_BIN=/absolute/path/to/axio
GOLDEN_UPDATE=1 cargo test --locked --test golden
GOLDEN_UPDATE=1 python3 e2e/golden_tui.py
cargo test --locked --test golden
python3 e2e/golden_tui.py
unset AXIO_GOLDEN_BIN
```
