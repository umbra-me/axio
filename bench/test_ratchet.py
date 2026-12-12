"""Unit tests for the ratchet rules in ratchet.py.

    python3 -m unittest discover -s bench
"""
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest import mock

import ratchet

HELD = {
    "size.release_bytes": {"unit": "bytes", "held": 1000, "slack": 0, "source": "bench"},
    "memory.idle_rss": {"unit": "MiB", "held": 4.0, "slack": 0.25, "source": "bench"},
    "overhead.minimal.tokens": {"unit": "tokens", "held": 900, "slack": 0, "source": "cargo test"},
}


def rows(head, measures=HELD):
    return {r["key"]: r for r in ratchet.check(measures, head)}


class Held(unittest.TestCase):
    def test_at_the_held_value_passes(self):
        self.assertEqual(rows({"size.release_bytes": [1000]})["size.release_bytes"]["status"], "pass")

    def test_one_byte_over_fails(self):
        self.assertEqual(rows({"size.release_bytes": [1001]})["size.release_bytes"]["status"], "fail")

    def test_within_the_slack_passes(self):
        self.assertEqual(rows({"memory.idle_rss": [4.2, 4.24, 4.1]})["memory.idle_rss"]["status"], "pass")

    def test_past_the_slack_fails(self):
        # The median, 4.3, is past 4.0 + 0.25.
        self.assertEqual(rows({"memory.idle_rss": [4.3, 4.3, 3.0]})["memory.idle_rss"]["status"], "fail")

    def test_below_by_more_than_the_slack_says_lower_it(self):
        row = rows({"memory.idle_rss": [3.5]})["memory.idle_rss"]
        self.assertEqual(row["status"], "lower")
        self.assertEqual(row["head"], 3.5)

    def test_cargo_test_measures_are_not_judged_here(self):
        self.assertNotIn("overhead.minimal.tokens", rows({"overhead.minimal.tokens": [5000]}))

    def test_a_bench_measure_with_no_samples_fails(self):
        self.assertEqual(rows({})["size.release_bytes"]["status"], "fail")


class Raised(unittest.TestCase):
    def test_lowering_needs_no_reason(self):
        head = {**HELD, "size.release_bytes": {**HELD["size.release_bytes"], "held": 900}}
        self.assertEqual(ratchet.raised_without_reason(HELD, head), [])

    def test_raising_without_a_reason_is_refused(self):
        head = {**HELD, "overhead.minimal.tokens": {**HELD["overhead.minimal.tokens"], "held": 950}}
        self.assertEqual(ratchet.raised_without_reason(HELD, head), ["overhead.minimal.tokens"])

    def test_raising_with_a_new_reason_is_allowed(self):
        head = {**HELD, "overhead.minimal.tokens": {
            **HELD["overhead.minimal.tokens"], "held": 950, "raised": "the Agent tool says when to use it (#230)"}}
        self.assertEqual(ratchet.raised_without_reason(HELD, head), [])

    def test_raising_again_under_the_old_reason_is_refused(self):
        base = {**HELD, "overhead.minimal.tokens": {**HELD["overhead.minimal.tokens"], "raised": "first (#230)"}}
        head = {**base, "overhead.minimal.tokens": {**base["overhead.minimal.tokens"], "held": 950}}
        self.assertEqual(ratchet.raised_without_reason(base, head), ["overhead.minimal.tokens"])

    def test_more_slack_counts_as_raising(self):
        head = {**HELD, "memory.idle_rss": {**HELD["memory.idle_rss"], "slack": 1.0}}
        self.assertEqual(ratchet.raised_without_reason(HELD, head), ["memory.idle_rss"])

    def test_dropping_a_measure_is_refused(self):
        head = {k: v for k, v in HELD.items() if k != "memory.idle_rss"}
        self.assertEqual(ratchet.raised_without_reason(HELD, head), ["memory.idle_rss"])

    def test_a_new_measure_is_allowed(self):
        head = {**HELD, "memory.new": {"unit": "MiB", "held": 1.0, "slack": 0.1, "source": "bench"}}
        self.assertEqual(ratchet.raised_without_reason(HELD, head), [])


class Main(unittest.TestCase):
    def run_main(self, head_samples, base=None, head_file=None):
        with tempfile.TemporaryDirectory() as raw:
            d = Path(raw)
            (d / "ratchet.json").write_text(json.dumps({"schema": 1, "measures": head_file or HELD}))
            (d / "compare.json").write_text(json.dumps({"base": {}, "head": head_samples}))
            argv = ["--ratchet", str(d / "ratchet.json"), "--report", str(d / "compare.json")]
            if base is not None:
                (d / "base.json").write_text(json.dumps({"schema": 1, "measures": base}))
                argv += ["--base-ratchet", str(d / "base.json")]
            return ratchet.main(argv)

    def test_passing_measures_exit_0(self):
        self.assertEqual(self.run_main({"size.release_bytes": [1000], "memory.idle_rss": [4.0]}), 0)

    def test_a_failing_measure_exits_1(self):
        self.assertEqual(self.run_main({"size.release_bytes": [2000], "memory.idle_rss": [4.0]}), 1)

    def test_a_raise_without_a_reason_exits_1(self):
        head = {**HELD, "size.release_bytes": {**HELD["size.release_bytes"], "held": 2000}}
        self.assertEqual(self.run_main({"size.release_bytes": [2000], "memory.idle_rss": [4.0]},
                                       base=HELD, head_file=head), 1)

    def test_a_missing_base_ratchet_skips_the_raise_check(self):
        with tempfile.TemporaryDirectory() as raw:
            d = Path(raw)
            (d / "ratchet.json").write_text(json.dumps({"schema": 1, "measures": HELD}))
            (d / "compare.json").write_text(json.dumps({"head": {"size.release_bytes": [1000],
                                                                 "memory.idle_rss": [4.0]}}))
            self.assertEqual(ratchet.main(["--ratchet", str(d / "ratchet.json"), "--report",
                                           str(d / "compare.json"), "--base-ratchet",
                                           str(d / "absent.json")]), 0)


class Stopped(unittest.TestCase):
    """compare.py stops before the timed rounds when the size is over held."""

    def test_only_the_measures_taken_are_judged(self):
        with tempfile.TemporaryDirectory() as raw:
            d = Path(raw)
            (d / "ratchet.json").write_text(json.dumps({"schema": 1, "measures": HELD}))
            (d / "compare.json").write_text(json.dumps({"base": {"size.release_bytes": [900]},
                                                        "head": {"size.release_bytes": [2000]},
                                                        "stopped": "size over held"}))
            (d / "base.json").write_text(json.dumps({"schema": 1, "measures": HELD}))
            out = io.StringIO()
            with mock.patch("sys.stdout", out):
                code = ratchet.main(["--ratchet", str(d / "ratchet.json"), "--report", str(d / "compare.json"),
                                     "--base-ratchet", str(d / "base.json")])
        self.assertEqual(code, 1)
        text = out.getvalue()
        self.assertIn("| `size.release_bytes` | 1,000 B | 2,000 B | **over** |", text)
        self.assertNotIn("memory.idle_rss", text.split("\n\n")[0])
        self.assertIn("timed rounds did not run", text)
        self.assertNotIn("went away", text)  # a measure not taken is not a measure removed


if __name__ == "__main__":
    unittest.main()
