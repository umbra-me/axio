"""Holds the head build to bench/ratchet.json. See bench/README.md, "Ratchets".

    python3 bench/ratchet.py --report compare.json [--base-ratchet BASE/bench/ratchet.json]

A measure fails when its median in the report's head samples (bench/compare.py
--out) is past held + slack. The measures with source "cargo test" are held
by crates/axio/tests/golden.rs instead. With --base-ratchet, a held value or
slack that went up, or a measure that went away, fails unless the measure
carries a new "raised" reason. A report compare.py stopped before its
timed rounds (a size over held) is judged on the measures it took. Prints a
markdown table, appends it to $GITHUB_STEP_SUMMARY when set, and exits 1 on
any failure. Python 3.9+ standard library only.
"""
import argparse
import json
import os
from pathlib import Path
import statistics
import sys

RATCHET = Path(__file__).resolve().parent / "ratchet.json"


def check(measures, head):
    """One row per bench measure: pass, fail, or lower (shrunk past its slack)."""
    rows = []
    for key, m in sorted(measures.items()):
        if m.get("source") != "bench":
            continue
        samples = head.get(key) or []
        if not samples:
            rows.append({"key": key, "unit": m["unit"], "held": m["held"], "head": None, "status": "fail"})
            continue
        h = statistics.median(samples)
        if h > m["held"] + m["slack"]:
            status = "fail"
        elif h < m["held"] - m["slack"]:
            status = "lower"
        else:
            status = "pass"
        rows.append({"key": key, "unit": m["unit"], "held": m["held"], "head": h, "status": status})
    return rows


def raised_without_reason(base, head):
    """Measures whose held or slack went up, or that went away, with no new reason."""
    out = []
    for key, b in sorted(base.items()):
        h = head.get(key)
        if h is None:
            out.append(key)
        elif (h["held"] > b["held"] or h["slack"] > b["slack"]) and h.get("raised") in (None, b.get("raised")):
            out.append(key)
    return out


def fmt(value, unit):
    if value is None:
        return "no samples"
    if unit == "bytes":
        return f"{value:,.0f} B"
    return f"{value:.2f} {unit}"


def table(rows, raised):
    say = {"pass": "pass", "fail": "**over**", "lower": "pass; lower held to this"}
    lines = ["| Measure | Held | Head median | Result |", "|---|---|---|---|"]
    for r in rows:
        lines.append(f"| `{r['key']}` | {fmt(r['held'], r['unit'])} | {fmt(r['head'], r['unit'])} | {say[r['status']]} |")
    text = "\n".join(lines) + "\n"
    for key in raised:
        text += f"\n**{key}**: held or slack went up, or the measure went away, with no new \"raised\" reason.\n"
    return text


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--report", type=Path, required=True, help="bench/compare.py --out file")
    ap.add_argument("--ratchet", type=Path, default=RATCHET)
    ap.add_argument("--base-ratchet", type=Path, help="the base branch's ratchet.json, if it has one")
    a = ap.parse_args(argv)
    measures = json.loads(a.ratchet.read_text())["measures"]
    report = json.loads(a.report.read_text())
    head = report["head"]
    taken = {k: m for k, m in measures.items() if k in head} if report.get("stopped") else measures
    rows = check(taken, head)
    raised = []
    if a.base_ratchet and a.base_ratchet.is_file():
        raised = raised_without_reason(json.loads(a.base_ratchet.read_text())["measures"], measures)
    text = table(rows, raised)
    if report.get("stopped"):
        text += f"\nThe timed rounds did not run ({report['stopped']}), so only the measures taken are judged.\n"
    print(text)
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as f:
            f.write("## Ratchets: head against bench/ratchet.json\n\n" + text)
    return 1 if raised or any(r["status"] == "fail" for r in rows) else 0


if __name__ == "__main__":
    sys.exit(main())
