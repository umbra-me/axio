"""Unit tests for the comparison rules in compare.py.

    python3 -m unittest discover -s bench
"""
import io
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest import mock

import compare

RULES = {
    "tui.first_frame.prompt_ready": {"level": "block", "unit": "ms", "margin": 0.5, "slack": 5.0},
    "size.release_bytes": {"level": "block", "unit": "bytes", "margin": 0.05, "slack": 0},
    "build.release_workspace": {"level": "warn", "unit": "s", "margin": 0.15, "slack": 10.0},
    "incremental.*": {"level": "warn", "unit": "s", "margin": 0.25, "slack": 0.25},
}


def status(key, base, head):
    (row,) = compare.compare(RULES, {key: base}, {key: head})
    return row["status"]


class Rules(unittest.TestCase):
    def test_regression_over_budget_fails(self):
        # 8 ms to 30 ms: over both +50% and +5 ms.
        self.assertEqual(status("tui.first_frame.prompt_ready", [7.9, 8.0, 8.1], [29.0, 30.0, 31.0]), "fail")
        self.assertEqual(status("size.release_bytes", [3_000_000], [3_200_000]), "fail")

    def test_jitter_inside_the_slack_passes(self):
        # +3 ms is +170% of 1.7 ms, but inside the 5 ms floor.
        self.assertEqual(status("tui.first_frame.prompt_ready", [1.6, 1.7, 1.8], [4.6, 4.7, 4.8]), "pass")
        self.assertEqual(status("size.release_bytes", [3_000_000], [3_100_000]), "pass")

    def test_the_median_decides_not_one_outlier(self):
        self.assertEqual(status("tui.first_frame.prompt_ready", [8.0, 8.0, 8.0], [8.0, 8.1, 500.0]), "pass")

    def test_improvements_pass(self):
        self.assertEqual(status("tui.first_frame.prompt_ready", [30.0], [8.0]), "pass")

    def test_warn_only_measures_never_fail(self):
        self.assertEqual(status("build.release_workspace", [60.0], [600.0]), "warn")
        self.assertEqual(status("incremental.core-leaf/debug", [0.8], [8.0]), "warn")  # matched by a pattern
        self.assertEqual(status("build.release_workspace", [60.0], [65.0]), "pass")

    def test_measures_without_a_rule_or_samples_are_left_out(self):
        rows = compare.compare(RULES, {"other": [1.0], "size.release_bytes": []},
                               {"other": [9.0], "size.release_bytes": [1]})
        self.assertEqual(rows, [])


class Report(unittest.TestCase):
    def run_main(self, base, head):
        with tempfile.TemporaryDirectory() as tmp:
            paths = []
            for name, results in (("base", base), ("head", head)):
                p = Path(tmp) / f"{name}.json"
                p.write_text(compare.json.dumps({"results": results}))
                paths.append(str(p))
            budgets = Path(tmp) / "budgets.json"
            budgets.write_text(compare.json.dumps({"compare": {"measures": RULES}}))
            summary = Path(tmp) / "summary.md"
            out = io.StringIO()
            with mock.patch.dict(os.environ, {"GITHUB_STEP_SUMMARY": str(summary)}), \
                    mock.patch("sys.stdout", out):
                code = compare.main(["--base-report", paths[0], "--head-report", paths[1],
                                     "--budgets", str(budgets)])
            return code, out.getvalue(), summary.read_text()

    def test_exit_code_and_table(self):
        frame = lambda xs: {"first_frame": {"prompt_ready": {"samples": xs}}}
        code, text, summary = self.run_main(
            {"tui": frame([8.0, 8.2, 8.4]), "incremental": {"tui/debug": {"samples": [0.5]}}},
            {"tui": frame([8.1, 8.3, 8.5]), "incremental": {"tui/debug": {"samples": [5.0]}}})
        self.assertEqual(code, 0)  # the warning does not fail
        self.assertIn("| `tui.first_frame.prompt_ready` | block | 8.20 ms (3) | 8.30 ms (3) |", text)
        self.assertIn("warn: over", text)
        self.assertIn(text.strip(), summary)

        code, text, _ = self.run_main({"size": {"release_bytes": 1000}}, {"size": {"release_bytes": 2000}})
        self.assertEqual(code, 1)
        self.assertIn("**FAIL: over**", text)


class StopsOverTheSizeRatchet(unittest.TestCase):
    """A size over bench/ratchet.json fails before the timed rounds."""

    def run_main(self, held, rounds_ran):
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            exes = []
            for name, size in (("base", 1000), ("head", 2000)):
                exe = d / name / f"axio{compare.bench.EXE}"
                exe.parent.mkdir()
                exe.write_bytes(bytes([len(name)]) * size)
                exes.append(str(exe))
            (d / "budgets.json").write_text(json.dumps({"compare": {"measures": RULES}}))
            (d / "ratchet.json").write_text(json.dumps({"schema": 1, "measures": {
                "size.release_bytes": {"unit": "bytes", "held": held, "slack": 0, "source": "bench"},
                "memory.idle_rss": {"unit": "MiB", "held": 4.0, "slack": 0.25, "source": "bench"},
            }}))
            out, summary = io.StringIO(), d / "summary.md"
            with mock.patch.dict(os.environ, {"GITHUB_STEP_SUMMARY": str(summary)}), \
                    mock.patch("sys.stdout", out), \
                    mock.patch.object(compare, "measure_round", side_effect=lambda *a: rounds_ran.append(a)):
                code = compare.main(["--base", exes[0], "--head", exes[1], "--rounds", "1",
                                     "--budgets", str(d / "budgets.json"), "--ratchet", str(d / "ratchet.json"),
                                     "--out", str(d / "compare.json")])
            return code, out.getvalue(), summary.read_text(), json.loads((d / "compare.json").read_text())

    def test_a_size_over_held_stops_before_the_rounds(self):
        rounds = []
        code, text, summary, report = self.run_main(held=1500, rounds_ran=rounds)
        self.assertEqual(code, 1)
        self.assertEqual(rounds, [])
        # The size row keeps today's format, base bytes to head bytes with the bucket.
        self.assertIn("| `size.release_bytes` | block | 1,000 B (1) | 2,000 B (1) | +1,000 B (+100.0%) |", text)
        self.assertIn("over held", text)
        self.assertIn(text.strip(), summary)
        self.assertEqual(report["stopped"], "size over held")
        self.assertEqual(report["head"], {"size.release_bytes": [2000]})

    def test_a_size_within_held_runs_the_rounds(self):
        rounds = []
        _, _, _, report = self.run_main(held=2000, rounds_ran=rounds)
        self.assertEqual(len(rounds), 2)  # base and head, one round
        self.assertNotIn("stopped", report)


class Budgets(unittest.TestCase):
    def test_existing_compare_rules_keep_their_level_and_slack(self):
        rules = compare.load_rules()
        held = {
            "tui.first_frame.prompt_ready": ("block", 0.5, 5.0),
            "version.python_spawn": ("block", 0.5, 1.0),
            "memory.session_long.peak_rss": ("block", 0.15, 2.0),
            "size.release_bytes": ("block", 0.05, 0),
        }
        for key, (level, margin, slack) in held.items():
            self.assertEqual(rules[key]["level"], level, key)
            self.assertEqual(rules[key]["margin"], margin, key)
            self.assertEqual(rules[key]["slack"], slack, key)
        added = rules["tui.first_frame_mcp.prompt_ready"]
        self.assertEqual(added["level"], "block")
        self.assertEqual(added["unit"], "ms")
        self.assertEqual(added["margin"], 0.5)
        self.assertEqual(added["slack"], 5.0)
        heavy = rules["tui.first_frame_heavy.prompt_ready"]
        self.assertEqual(heavy["level"], "block")
        self.assertEqual(heavy["unit"], "ms")
        self.assertEqual(heavy["margin"], 0.5)
        self.assertEqual(heavy["slack"], 5.0)
        echo = rules["tui.first_frame_heavy.key_echo"]
        self.assertEqual(echo["level"], "block")
        self.assertEqual(echo["unit"], "ms")

    def test_the_delayed_mcp_stub_answers_initialize(self):
        import run
        srv = run.mcp_http(0)
        try:
            import urllib.request
            body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize"}).encode()
            req = urllib.request.Request(
                f"http://127.0.0.1:{srv.server_port}/mcp",
                data=body,
                headers={"content-type": "application/json"},
            )
            with urllib.request.urlopen(req, timeout=2) as resp:
                payload = json.loads(resp.read())
                self.assertEqual(resp.headers["mcp-session-id"], "s1")
            self.assertEqual(payload["result"]["protocolVersion"], "2025-06-18")
        finally:
            srv.shutdown()


if __name__ == "__main__":
    unittest.main()
