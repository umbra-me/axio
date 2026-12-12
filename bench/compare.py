"""Compares two axio builds against the rules in budgets.json. See bench/README.md.

    python3 bench/compare.py --base-tree ../main --head-tree . [--rounds N]
    python3 bench/compare.py --base A/axio --head B/axio [--rounds N]
    python3 bench/compare.py --base-report a.json --head-report b.json

With trees it builds both in release mode with one target folder, then
measures. The runtime measures run in rounds, base and head alternating
(A B, B A, ...), so drift on the machine falls on both. Prints a markdown
table, appends it to $GITHUB_STEP_SUMMARY when set, and exits 1 only when a
blocking measure is over budget. With --ratchet, a size over its held value
in bench/ratchet.json exits 1 before the timed rounds, which then cannot
change the verdict. Python 3.9+ standard library only.
"""
import argparse
import fnmatch
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ratchet  # noqa: E402
import run as bench  # noqa: E402

BUDGETS = Path(__file__).resolve().parent / "budgets.json"
MIB = 2**20


def load_rules(path=BUDGETS):
    return json.loads(Path(path).read_text())["compare"]["measures"]


def rule_for(rules, key):
    if key in rules:
        return rules[key]
    return next((r for pattern, r in rules.items() if "*" in pattern and fnmatch.fnmatchcase(key, pattern)), None)


def judge(rule, base, head):
    """One measure: base and head are lists of samples."""
    b, h = statistics.median(base), statistics.median(head)
    allowed = max(abs(b) * rule["margin"], rule["slack"])
    over = h - b > allowed
    return {"base": b, "head": h, "base_n": len(base), "head_n": len(head), "allowed": allowed,
            "status": ("fail" if rule["level"] == "block" else "warn") if over else "pass"}


def compare(rules, base, head):
    """Rows for every measure with a rule that has samples on both sides."""
    rows = []
    for key in sorted(set(base) & set(head), key=lambda k: ((rule_for(rules, k) or {}).get("level") != "block", k)):
        rule = rule_for(rules, key)
        if rule and base[key] and head[key]:
            rows.append({"key": key, "level": rule["level"], "unit": rule["unit"], **judge(rule, base[key], head[key])})
    return rows


def fmt(value, unit):
    if unit == "bytes":
        return f"{value:,.0f} B"
    if unit == "s":
        return f"{value:.2f} s"
    return f"{value:.2f} {unit}"


def table(rows, notes=()):
    lines = ["| Measure | Level | Base median (n) | Head median (n) | Change | Allowed | Result |",
             "|---|---|---|---|---|---|---|"]
    for r in rows:
        change = r["head"] - r["base"]
        pct = f" ({change / r['base']:+.1%})" if r["base"] else ""
        result = {"pass": "pass", "warn": "warn: over", "fail": "**FAIL: over**"}[r["status"]]
        lines.append(f"| `{r['key']}` | {r['level']} | {fmt(r['base'], r['unit'])} ({r['base_n']}) "
                     f"| {fmt(r['head'], r['unit'])} ({r['head_n']}) | {'+' if change >= 0 else '-'}"
                     f"{fmt(abs(change), r['unit'])}{pct} | +{fmt(r['allowed'], r['unit'])} | {result} |")
    failed = [r["key"] for r in rows if r["status"] == "fail"]
    warned = [r["key"] for r in rows if r["status"] == "warn"]
    lines.append("")
    lines.append(f"**{len(failed)} blocking budget(s) failed**: {', '.join(failed)}." if failed
                 else "All blocking budgets pass.")
    if warned:
        lines.append(f"Warnings (not blocking): {', '.join(warned)}.")
    lines.extend(notes)
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------- measuring


def add(into, key, values):
    into.setdefault(key, []).extend(v for v in values if v is not None)


def measure_round(exe, into, a):
    """One round for one binary; samples are appended to `into`."""
    cmd = [str(exe), "--version"]
    for _ in range(3):
        subprocess.run(cmd, stdout=subprocess.DEVNULL)
    spawn = []
    for _ in range(a.version_runs):
        start = time.perf_counter()
        subprocess.run(cmd, stdout=subprocess.DEVNULL)
        spawn.append((time.perf_counter() - start) * 1000)
    add(into, "version.python_spawn", spawn)
    if not bench.HAS_PTY:
        return
    with tempfile.TemporaryDirectory(prefix="axio-compare-") as raw:
        root = Path(raw).resolve()
        frame = bench.bench_first_frame(root, a.frame_runs, exe)
        add(into, "tui.first_frame.prompt_ready", frame["prompt_ready"]["samples"])
        heavy = bench.bench_heavy_frame(root, a.frame_runs, exe)
        add(into, "tui.first_frame_heavy.prompt_ready", heavy["prompt_ready"]["samples"])
        add(into, "tui.first_frame_heavy.key_echo", heavy["key_echo"]["samples"])
        mcp_frame = bench.bench_configured_frame(root, a.frame_runs, exe)
        add(into, "tui.first_frame_mcp.prompt_ready", mcp_frame["prompt_ready"]["samples"])
        typing = bench.bench_typing(root, a.queue_samples, a.tokens, exe)
        for k in ("enter_to_queued_notice", "stream_token_to_screen"):
            add(into, f"tui.typing_while_streaming.{k}", typing[k]["samples"])
        add(into, "tui.typing_while_streaming.rss_after_reply", [typing["rss_after_reply_bytes"] / MIB])
        add(into, "tui.esc_to_stopped", bench.bench_esc(root, a.esc_runs, exe)["samples"])
        mem = bench.bench_memory(root, 1, {"session_in_context": 60, "session_long": a.session_turns}, exe)
        add(into, "memory.idle_rss", mem["idle_rss"]["samples"])
        for name in ("session_in_context", "session_long"):
            for k in ("resume_to_prompt", "rss_after_resume", "peak_rss"):
                add(into, f"memory.{name}.{k}", mem[name][k]["samples"])


def sizes(exe):
    return {"size.release_bytes": [exe.stat().st_size]}


def over_held(measures, head):
    """ratchet.py's verdict on the measures taken so far: the rows that fail."""
    rows = ratchet.check({k: m for k, m in measures.items() if k in head}, head)
    return [r for r in rows if r["status"] == "fail"]


def measure(base_exe, head_exe, a):
    base, head = sizes(base_exe), sizes(head_exe)
    for r in range(a.rounds):
        order = [(base_exe, base, "base"), (head_exe, head, "head")]
        for exe, into, name in order if r % 2 == 0 else reversed(order):
            start = time.perf_counter()
            measure_round(exe, into, a)
            bench.log(f"round {r + 1}/{a.rounds} {name}: {time.perf_counter() - start:.1f}s")
    return base, head


def cargo_release(tree, target):
    start = time.perf_counter()
    subprocess.run(["cargo", "build", "--release", "--locked"], cwd=tree, check=True,
                   env={**os.environ, "CARGO_TARGET_DIR": str(target)})
    return time.perf_counter() - start


def touch_crates(tree):
    now = time.time()
    for rel in ("crates/axio-core/src/lib.rs", "crates/axio/src/main.rs"):
        os.utime(tree / rel, (now, now))


def build_trees(base_tree, head_tree, target, out):
    """Builds both trees into one target folder, so the dependencies build
    once. Cargo names workspace crates by their path inside the workspace, so
    both trees share those artifacts and judge freshness by file times: a
    tree checked out before the other was built would look up to date. Each
    timed build therefore touches its crate roots first, and the binary is
    copied out straight after its build."""
    exes, times = {}, {}

    def keep(name):
        exe = out / name / f"axio{bench.EXE}"  # must stay "axio": axio-<name> selects a profile
        exe.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(target / "release" / f"axio{bench.EXE}", exe)
        exes[name] = exe

    bench.log("building the dependencies (base)")
    cargo_release(base_tree, target)
    for name, tree in (("head", head_tree), ("base", base_tree)):
        bench.log(f"building {name}'s workspace crates")
        touch_crates(tree)
        times[name] = cargo_release(tree, target)
        keep(name)
    return exes, times


def from_report(path):
    """Samples per key from a run.py report: every stats entry with samples."""
    found = {}

    def walk(node, prefix):
        if isinstance(node, dict):
            if isinstance(node.get("samples"), list):
                found[prefix] = node["samples"]
            elif isinstance(node.get("release_bytes"), int):
                found[f"{prefix}.release_bytes"] = [node["release_bytes"]]
            for k, v in node.items():
                if k != "samples":
                    walk(v, f"{prefix}.{k}" if prefix else k)

    walk(json.loads(Path(path).read_text())["results"], "")
    return found


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--base", type=Path, help="base binary (named axio)")
    ap.add_argument("--head", type=Path, help="head binary (named axio)")
    ap.add_argument("--base-tree", type=Path, help="base source tree, built here")
    ap.add_argument("--head-tree", type=Path, help="head source tree, built here")
    ap.add_argument("--target-dir", type=Path, help="shared cargo target folder (default <head-tree>/target)")
    ap.add_argument("--base-report", type=Path, help="run.py report for the base (not interleaved)")
    ap.add_argument("--head-report", type=Path, help="run.py report for the head")
    ap.add_argument("--rounds", type=int, default=10, help="interleaved rounds (default 10)")
    ap.add_argument("--version-runs", type=int, default=30, help="axio --version runs per round")
    ap.add_argument("--frame-runs", type=int, default=4, help="launches to the first frame per round")
    ap.add_argument("--queue-samples", type=int, default=16, help="Enter-to-queued samples per round")
    ap.add_argument("--tokens", type=int, default=300, help="tokens in the streamed reply per round")
    ap.add_argument("--esc-runs", type=int, default=5, help="Esc-to-stopped samples per round")
    ap.add_argument("--session-turns", type=int, default=1000, help="turns in the long session")
    ap.add_argument("--budgets", type=Path, default=BUDGETS)
    ap.add_argument("--ratchet", type=Path, help="bench/ratchet.json: a size over held fails before the rounds")
    ap.add_argument("--out", type=Path, help="also write the samples as JSON")
    a = ap.parse_args(argv)
    rules = load_rules(a.budgets)
    notes = []
    stopped = None
    if a.base_report or a.head_report:
        if not (a.base_report and a.head_report):
            ap.error("--base-report and --head-report go together")
        base, head = from_report(a.base_report), from_report(a.head_report)
    else:
        if a.base_tree and a.head_tree:
            target = (a.target_dir or a.head_tree / "target").resolve()
            exes, times = build_trees(a.base_tree.resolve(), a.head_tree.resolve(), target,
                                      target / "bench-compare")
            a.base, a.head = exes["base"], exes["head"]
        elif not (a.base and a.head):
            ap.error("give --base and --head, --base-tree and --head-tree, or two reports")
        else:
            times = None
        for exe in (a.base, a.head):
            if not exe.is_file() or exe.name != f"axio{bench.EXE}":
                ap.error(f"{exe}: not a file named axio{bench.EXE}")
        if a.base.read_bytes() == a.head.read_bytes():
            notes.append("Base and head are the same binary, byte for byte.")
        over = over_held(json.loads(a.ratchet.read_text())["measures"], sizes(a.head)) if a.ratchet else []
        if over:
            stopped = "size over held"
            base, head = sizes(a.base), sizes(a.head)
            for r in over:
                notes.append(f"**`{r['key']}` is over held** in bench/ratchet.json: head "
                             f"{ratchet.fmt(r['head'], r['unit'])}, held {ratchet.fmt(r['held'], r['unit'])}. "
                             "The timed rounds did not run.")
        else:
            base, head = measure(a.base.resolve(), a.head.resolve(), a)
        if times:
            base["build.release_workspace"], head["build.release_workspace"] = [times["base"]], [times["head"]]
        if not bench.HAS_PTY and not stopped:
            notes.append("Skipped tui and memory: they need a POSIX pseudo-terminal.")
    rows = compare(rules, base, head)
    text = table(rows, notes)
    print(text)
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as f:
            f.write("## Speed and size: head against base\n\n" + text)
    if a.out:
        report = {"base": base, "head": head, "rows": rows}
        if stopped:
            report["stopped"] = stopped
        a.out.write_text(json.dumps(report, indent=2) + "\n")
    return 1 if stopped or any(r["status"] == "fail" for r in rows) else 0


if __name__ == "__main__":
    sys.exit(main())
