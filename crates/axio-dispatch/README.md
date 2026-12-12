# Axio dispatch

`axio-dispatch` is an optional binary and library. Run
`axio-dispatch --help` for the command syntax. New jobs start disabled.
`resume <job-id>` enables the current definition and records its SHA-256
approval. `pause <job-id>` stops new admission. `runs cancel <run-id>`
cancels the specific attempt. Recurring manual runs leave the next scheduled
slot in place. One-shots share one occurrence key with their manual run.

The store is under `context::home()/dispatch/`. Configuration and definitions
have version 1. The run journal records a durable claim before advancing the
job or starting a child. A second journal line marks the point where process
start becomes possible. Recovery can retry a claim that predates that
line. It pauses an attempt with ambiguous execution. A cancellation
reserves the job until its supervisor confirms the child group stopped.

A corrupt document is moved to `quarantine/<filename>/original` during a
locked read. The quarantine directory blocks further mutations so the
original can be inspected and recovered. A truncated final journal line
is repaired on the next append. The store caps configuration at 16 KiB,
definitions at 1 MiB and the journal at 16 MiB. The capped journal requires
manual recovery or a future archival mechanism once full.

`install --directory <existing-directory>` stages the timer definition.
It records the opt-in in dispatch configuration. The timer calls
`axio-dispatch tick` with the absolute Axio home. This command stages files
only. `uninstall --directory <same-directory>` turns dispatch off and
removes matching artifacts. Both commands preserve jobs and history.
`status` reports the switch, staged timer and next job.

## Integration

- When the installed dispatch piece declares its commands in the pieces
  manifest, Axio routes `axio schedule …`, `axio runs …` and `axio dispatch …`
  to it. The handoff preserves `runs` so the piece can distinguish a history
  request from a schedule command, including `axio runs --json`. Without a
  manifest, use the standalone binary.
- The binary selects `UnattendedModelGate`, which keeps model firing off.
  The test runner exercises lifecycle and permissions with fake children.
  A future production adapter needs the owner's go, workspace hooks and
  MCP integration, and confinement that prevents a child from modifying
  the dispatch store. The proposed child specification offers read-only
  tools in this slice.
- The GUI link, workflow driver, timed workflow waits and webhook listener
  are separate integrations. The current tick records that a due workflow
  could not start because its driver is unavailable.

## Approval and tool boundary

The adversary is Axio's own agent tools. Arbitrary code running as the same
user is out of scope. Core protects the dispatch directory from Write and
Edit. The Bash check covers recognized literal words and redirect operands,
including supported home prefixes. Variables other than HOME, command
substitutions, globs, relative paths after changing into the dispatch
directory, and other computed paths need the full profile's OS sandbox.

`resume` requires an interactive terminal and prints the canonical launch
manifest before asking the owner to type `approve`. The manifest covers
the definition, model, effort, permissions, tools, capability roots, pinned
paths, and the environment allowlist. The hook and MCP digests are empty
until their dispatch adapters exist.

Each confirmed approval advances the store's generation. The seal retains
each approval's manifest digest, generation, and original `jobs.json` file
identity and modification time. It also binds the current file identity,
modification time, and content digest. A rewrite detected when dispatch
checks whether it can fire clears the affected approvals and pauses the
jobs. A crash between replacing the jobs file and committing its seal also
requires fresh approval. A store with definitions and no CLI seal keeps every
job paused until the owner explicitly approves it. The journal independently
checks every occurrence against an approved schedule and rejects invalid
state transitions. The seal retains historical schedule approvals so completed
runs remain verifiable after a job is removed or approved again. Civil times
are recomputed in the host's current time zone.

The project and resumed session are pinned by identity and checked again
before starting a child. A job's timeout defaults to 30 minutes and can be
set to 1–120 minutes when adding the job. Timer invocations have an additional
50-second limit across the whole tick. The supervisor stops the child group
at the first deadline and records `timed_out`.

Host time and file identity use the standard platform interfaces on Unix
and kernel32 on Windows. Dispatch supports x86-64 and Arm64 on Linux and
macOS, and x86, x86-64 and Arm64 on Windows. The platform layouts are checked
without a direct `libc` dependency. Real unattended model firing stays gated
off pending owner approval.
