# Contributing to axio

Thanks for looking. axio is small on purpose, so the most useful thing to
know first is what it turns down.

## Before you write code

- **A feature earns its place only when it cannot live in a prompt, an
  `AGENTS.md` file, a hook, a plugin or a shell command.** If it can, the
  answer is usually an example in [`examples/`](examples) rather than code.
  Open an issue before a feature, so nobody builds something that will not
  be merged.
- **Three dependencies: `serde`, `serde_json` and `ureq`.** A new crate
  needs a strong reason, and a line in the README saying why.
- **No async runtime.** Blocking I/O and threads are enough for one agent.
- A sub-agent is the same binary started again, so everything added to
  axio is carried by every sub-agent. Start-up work counts.

Bug fixes need no issue first.

Questions, and ideas that are not yet a proposal, go to
[Discussions](https://github.com/axio-sh/axio/discussions).

## Building and checking

The compiler is pinned in `rust-toolchain.toml`; `rustup` installs it.

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

For a change to the terminal, the keys or the turn loop, also run the
terminal checks. They drive the real binary in pseudo-terminals against
local stand-in servers:

```sh
cargo build --release --locked && sh e2e/all.sh target/release/axio
```

[`e2e/README.md`](e2e/README.md) says what each check covers, and
`sh e2e/linux.sh` repeats everything on Linux in a disposable container.

For code changes on a draft, CI runs the Linux check and dependency audit
on the same runner. Marking the PR ready runs the full checks. The
`full-ci` and `ci:macos` labels also request the full matrix on each
push while present.

Full checks run the audit separately, Linux and Windows for every code
change, and macOS unless every changed file is one that cannot behave differently
there (text, docs, the other workflows, the consistency checks, the
Linux-only benchmark): [`scripts/ci-scope.sh`](scripts/ci-scope.sh) holds
the list, and CI runs the base branch's copy of it. Add the `ci:macos` label
to run macOS anyway. On a pull request from a fork, the label takes effect
at the next push, or when a maintainer closes and reopens the pull request.
Main and a nightly run always cover every platform. The release
artifacts (`pull request artifacts`) build only when a build input changes
(Cargo files, build scripts, the build and release workflows, the
installers; [`scripts/build-scope.sh`](scripts/build-scope.sh) holds the
list), or with the `ci:build` label; main builds every commit through
dev-release. The builds are not a required check, but when they ran on a
pull request, they must be green before it merges.

GitHub's hosted macOS runners run short: a macOS job that waits 15 minutes
for one is cancelled before its first step, with the annotation "The job
was not acquired by Runner of type hosted even after multiple attempts". On
a pull request, `gate` passes over such a job, and only such a job
([`.github/scripts/ci-unacquired.py`](.github/scripts/ci-unacquired.py),
the base branch's copy, decides), so the merge does not wait on GitHub's capacity. The macOS
checks still have to have run somewhere before it merges:

- a maintainer's pull request merged this way needs `umbral/check` recorded
  from a Mac (`just check`, which runs the same terminal checks);
- an outside contribution gets the macOS jobs rerun until they pass, or a
  maintainer runs the checks above on a Mac.

A cancelled run, and any job that is cancelled after it started, still
fails `gate`. On main, the nightly run and a run by hand every job must run
and pass; when main's run fails only for want of a macOS runner,
`ci-rerun` reruns its failed jobs once.

The macOS terminal checks only really ran from #191 (December 2026): before
it, the runner had no `timeout` command, every check exited at once, and
the job passed without testing anything. Treat older macOS terminal greens
as no evidence.

## Making a change

- **Start with a failing test.** Every change in behaviour has one.
- **Tests never call a model.** Provider streams are tested from recorded
  server-sent events, and whole runs against a local stand-in server, as
  `crates/axio/tests/print_json.rs` does. A live run spends someone's money.
- **Tests wait on a signal, not a sleep**, such as a line of output, a file
  or a closed pipe. A sleep is flaky on a slow runner and slow everywhere
  else. `scripts/check-test-sleeps.py` holds the tests' sleeps at
  `scripts/test-sleep-baseline.json`: removing one means running it with
  `--write`, and a new one needs its count raised by hand, with the reason
  in the pull request.
- **Never edit history in place.** Anthropic binds thinking blocks to the
  exact prefix: append, or compact between prompts.
- **Title the pull request as a Conventional Commit**, such as
  `fix(mcp): restart a server that exited`. The type decides the next
  version, and the title becomes the pull request's line in
  `CHANGELOG.md`, written at release: see
  [`docs/releasing.md`](docs/releasing.md).

[`AGENTS.md`](AGENTS.md) maps the source files, and is also what a coding
agent reads when it works here.

## Security

Report a vulnerability privately, as [`SECURITY.md`](SECURITY.md) says. Do
not open a public issue for one.

## Licence

axio is licensed under the [Apache License, Version 2.0](LICENSE). As its
section 5 says, a contribution you submit is under the same licence.
