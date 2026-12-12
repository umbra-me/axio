"""Unit tests for the comparison rules in compare.py.

    python3 -m unittest discover -s bench
"""
import io
import json
import os
import socket
import subprocess
import sys
import threading
import time
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

import compare
import run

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
                    mock.patch.object(run, "bench_idle_wakeups", return_value=(0, 0)), \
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

    def test_tree_size_check_precedes_rounds_and_rebuilds(self):
        def build(tree, target):
            exe = target / "release" / f"axio{run.EXE}"
            exe.parent.mkdir(parents=True)
            exe.write_bytes(b"x" * 2000)
            return 1.0

        for held in (1999, 2000):
            with self.subTest(held=held), tempfile.TemporaryDirectory() as raw:
                root = Path(raw)
                limit, out = root / "ratchet.json", root / "compare.json"
                limit.write_text(json.dumps({"measures": {
                    "size.release_bytes": {"unit": "bytes", "held": held, "slack": 0, "source": "bench"},
                }}))
                with mock.patch.object(compare, "cargo_release", side_effect=build), \
                     mock.patch.object(compare, "measure_round") as sample, \
                     mock.patch.object(run, "bench_idle_wakeups", return_value=(0, 0)) as idle, \
                     mock.patch.object(run, "release_rebuild", return_value=1.0) as edit, \
                     mock.patch("sys.stdout"):
                    code = compare.main(["--base-tree", str(root / "base"), "--head-tree", str(root / "head"),
                                         "--rounds", "1", "--build-runs", "4", "--ratchet", str(limit),
                                         "--out", str(out)])
                report = json.loads(out.read_text())
                if held < 2000:
                    self.assertEqual(code, 1)
                    self.assertEqual(report["stopped"], "size over held")
                    self.assertEqual(report["head"], {"size.release_bytes": [2000]})
                    sample.assert_not_called()
                    idle.assert_not_called()
                    edit.assert_not_called()
                else:
                    self.assertEqual(code, 0)
                    self.assertNotIn("stopped", report)
                    self.assertEqual(sample.call_count, 2)
                    self.assertEqual(edit.call_count, 8)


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


    def test_new_rows_have_compare_rules(self):
        rules = compare.load_rules()
        expected = {
            "print.start_to_request": "ms",
            "print.reply_to_first_token": "ms",
            "tui.turn.enter_to_request": "ms",
            "tui.turn.reply_to_first_token": "ms",
            "tui.idle_wakeups": "wakeups/s",
            "build.clean_release": "s",
            "incremental.cli/release": "s",
        }
        for key, unit in expected.items():
            with self.subTest(key=key):
                rule = compare.rule_for(rules, key)
                self.assertIsNotNone(rule)
                self.assertEqual(rule["unit"], unit)

    def test_new_latency_rows_warn_and_idle_wakeups_block(self):
        rules = compare.load_rules()
        for key, slack in {
            "print.start_to_request": 5.0,
            "print.reply_to_first_token": 2.0,
            "tui.turn.enter_to_request": 2.0,
            "tui.turn.reply_to_first_token": 2.0,
        }.items():
            self.assertEqual((rules[key]["level"], rules[key]["margin"], rules[key]["slack"]),
                             ("warn", 0.5, slack), key)
        self.assertEqual(rules["tui.idle_wakeups"]["level"], "block")

    def test_the_delayed_mcp_stub_answers_initialize(self):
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
            srv.server_close()


class Measurements(unittest.TestCase):
    def test_turn_phases_exclude_time_in_the_stub(self):
        server = SimpleNamespace(requests=[{}], timings=[(1.125, 1.5, 2.0)])
        self.assertEqual(run.turn_latencies(server, 0, 1, 1.75), (125, 250))
        with self.assertRaisesRegex(RuntimeError, "out of order"):
            run.turn_latencies(server, 0, 1.25, 1.75)
        server.requests.append({})
        with self.assertRaisesRegex(RuntimeError, "exactly one"):
            run.turn_latencies(server, 0, 1, 1.75)

    def test_tui_fixture_sends_a_complete_markdown_line_before_stop(self):
        with mock.patch.object(run, "stub") as fixture:
            run.bench_turn(Path("."), 0)
        self.assertEqual(fixture.call_args.kwargs["reply"], run.FIRST_TOKEN + "\n")
        self.assertEqual(fixture.call_args.kwargs["finish_delay"], 0.1)

    def test_a_token_read_after_the_stop_is_not_a_streaming_sample(self):
        server = SimpleNamespace(requests=[{}], timings=[(1.125, 1.5, 1.875)])
        with self.assertRaisesRegex(RuntimeError, "before stop"):
            run.turn_latencies(server, 0, 1, 2)

    def test_request_timestamp_waits_for_the_body_and_stop_waits_for_content(self):
        headers_received = threading.Event()

        class BodyGate(run.Model):
            def do_POST(self):
                headers_received.set()
                super().do_POST()

        srv = run.stub(handler=BodyGate, reply=run.FIRST_TOKEN, finish_delay=0.1)
        try:
            body = b'{"messages":[{"role":"user","content":"hello"}]}'
            with socket.create_connection(("127.0.0.1", srv.server_port), timeout=2) as peer:
                peer.sendall(
                    b"POST /v1/chat/completions HTTP/1.0\r\nContent-Length: "
                    + str(len(body)).encode() + b"\r\n\r\n"
                )
                self.assertTrue(headers_received.wait(2))
                before_body = time.perf_counter()
                peer.sendall(body)
                with peer.makefile("rb") as reader:
                    for line in reader:
                        if run.FIRST_TOKEN.encode() in line:
                            observed = time.perf_counter()
            received, sent, finish = srv.timings[0]
            self.assertLessEqual(before_body, received)
            self.assertGreaterEqual(finish - sent, 0.09)
            self.assertLess(observed, finish)
        finally:
            srv.shutdown()
            srv.server_close()

    @unittest.skipUnless(run.HAS_PTY, "selectable stdout needs POSIX")
    def test_print_reader_decodes_split_json_and_requires_a_text_event(self):
        with tempfile.TemporaryFile() as pipe:
            chunks = [
                b'{"type":"notice","text":"first-token"}\n{"type":"text",',
                b' "text":"first-',
                b'token"}\n',
            ]
            with mock.patch("run.os.read", side_effect=chunks) as read:
                run.print_text_time(pipe, "first-token")
            self.assertEqual(read.call_count, 3)

    def test_linux_stat_cpu_handles_right_parentheses_in_process_name(self):
        stat = "42 (worker ) has parens)) S " + " ".join(map(str, range(1, 20)))
        self.assertEqual(run.linux_cpu_ticks(stat), 23)

    def test_linux_idle_wakeups_sum_both_switch_counters_for_each_thread(self):
        with tempfile.TemporaryDirectory() as raw:
            task = Path(raw)
            for tid, voluntary, involuntary in ((42, 7, 2), (43, 3, 5)):
                path = task / str(tid)
                path.mkdir()
                (path / "status").write_text(
                    f"Name:\taxio\nvoluntary_ctxt_switches:\t{voluntary}\n"
                    f"nonvoluntary_ctxt_switches:\t{involuntary}\n"
                )
            self.assertEqual(run.linux_idle_wakeups(task), 17)

    def test_mach_ticks_use_the_numer_and_denom(self):
        self.assertAlmostEqual(run.mach_seconds(24_000_000, 125, 3), 1.0)

    @unittest.skipUnless(sys.platform == "darwin", "requires macOS rusage")
    def test_macos_cpu_probe_agrees_with_reaped_busy_child(self):
        import resource

        code = (
            "import time\n"
            "end = time.process_time() + 0.15\n"
            "while time.process_time() < end: pass\n"
            "print('ready', flush=True)\n"
            "input()\n"
        )
        before = resource.getrusage(resource.RUSAGE_CHILDREN)
        with subprocess.Popen([sys.executable, "-c", code], stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE) as child:
            try:
                self.assertEqual(child.stdout.readline(), b"ready\n")
                probed = run.process_cpu_seconds(child.pid)
            finally:
                child.communicate(b"done\n", timeout=5)
        after = resource.getrusage(resource.RUSAGE_CHILDREN)
        reaped = after.ru_utime - before.ru_utime + after.ru_stime - before.ru_stime
        self.assertGreater(reaped, 0.1)
        self.assertAlmostEqual(probed, reaped, delta=0.025)

    @unittest.skipUnless(run.HAS_PTY, "idle samples need POSIX terminals")
    def test_comparison_opens_one_shared_idle_window_per_round(self):
        args = SimpleNamespace(rounds=2, idle_seconds=5)
        with tempfile.TemporaryDirectory() as raw:
            base, head = (Path(raw) / name for name in ("base", "head"))
            base.touch()
            head.touch()
            with mock.patch.object(compare, "measure_round"), \
                 mock.patch.object(run, "bench_idle_wakeups", create=True, return_value=[2.0, 3.0]) as idle:
                base_rows, head_rows = compare.measure(base, head, args)
        self.assertEqual(idle.call_count, 2)
        for call in idle.call_args_list:
            self.assertEqual(call.args[1:], ((base, head), 5))
        self.assertEqual(base_rows["tui.idle_wakeups"], [2.0, 2.0])
        self.assertEqual(head_rows["tui.idle_wakeups"], [3.0, 3.0])

    def test_comparison_primes_two_targets_and_times_four_edits_each(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            base, head = (root / name for name in ("base", "head"))
            for tree in (base, head):
                for rel in ("crates/axio-core/src/lib.rs", run.RELEASE_EDIT):
                    path = tree / rel
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.touch()
            out = root / "compare.json"

            def build(tree, target):
                exe = target / "release" / f"axio{run.EXE}"
                exe.parent.mkdir(parents=True, exist_ok=True)
                exe.write_text(tree.name)
                return 10.0

            args = ["--base-tree", str(base), "--head-tree", str(head), "--build-runs", "4", "--out", str(out)]
            with mock.patch.object(compare, "cargo_release", side_effect=build) as prime, \
                 mock.patch.object(compare, "measure", return_value=({}, {})), \
                 mock.patch.object(run, "release_rebuild", return_value=2.0) as edit, \
                 mock.patch("sys.stdout"):
                self.assertEqual(compare.main(args), 0)
            self.assertEqual(prime.call_count, 2)
            targets = {call.args[0]: str(call.args[1]) for call in prime.call_args_list}
            self.assertEqual(len(set(targets.values())), 2)
            self.assertEqual(edit.call_count, 8)
            for call in edit.call_args_list:
                self.assertEqual(call.args[1]["CARGO_TARGET_DIR"], targets[call.args[0]])
            result = json.loads(out.read_text())
            self.assertNotIn("build.clean_release", result["base"])
            self.assertEqual(result["head"]["incremental.cli/release"], [2.0] * 4)

    def test_clean_release_reports_the_one_prefetched_build_per_tree(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            base, head = (root / name for name in ("base", "head"))
            for tree in (base, head):
                tree.mkdir()

            def build(tree, target):
                exe = target / "release" / f"axio{run.EXE}"
                exe.parent.mkdir(parents=True)
                exe.write_text(tree.name)
                return 9.0 if tree == base else 10.0

            args = SimpleNamespace(clean_release=True, build_runs=0, ratchet=None)
            with mock.patch("compare.subprocess.check_output", return_value="x86_64-unknown-linux-gnu\n"), \
                 mock.patch("compare.subprocess.run") as fetch, \
                 mock.patch.object(compare, "cargo_release", side_effect=build) as prime, \
                 mock.patch.object(compare, "measure", return_value=({}, {})):
                a, b, _, over = compare.measure_trees(base, head, root / "target", args)
            self.assertEqual(over, [])
            self.assertEqual(prime.call_count, 2)
            self.assertEqual(fetch.call_count, 2)
            self.assertEqual(fetch.call_args.args[0],
                             ["cargo", "fetch", "--locked", "--target", "x86_64-unknown-linux-gnu"])
            self.assertEqual(a["build.clean_release"], [9.0])
            self.assertEqual(b["build.clean_release"], [10.0])

    def test_edited_build_restores_source_on_failure(self):
        with tempfile.TemporaryDirectory() as raw:
            tree = Path(raw)
            path = tree / run.RELEASE_EDIT
            path.parent.mkdir(parents=True)
            original = b"fn main() {}\n"
            path.write_bytes(original)

            def fail(cmd, env, cwd):
                self.assertEqual(cmd, ["cargo", "build", "--release", "--locked"])
                self.assertEqual(cwd, tree)
                self.assertEqual(path.read_bytes(), b"// bench: release rebuild 0\n" + original)
                raise RuntimeError("build failed")

            with mock.patch("run.run", side_effect=fail), self.assertRaisesRegex(RuntimeError, "build failed"):
                run.release_rebuild(tree, None, 0)
            self.assertEqual(path.read_bytes(), original)


if __name__ == "__main__":
    unittest.main()
