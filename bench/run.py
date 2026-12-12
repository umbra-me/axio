"""Speed and size baseline for the axio workspace. See bench/README.md.

    python3 bench/run.py [--out PATH] [--runs N] [--only a,b] [--quick]

Writes one JSON file. Python 3.9+ standard library only; hyperfine and gh
are used when present. No model is called: the terminal measures drive the
release binary in a pseudo-terminal against a local stub provider, with a
temporary HOME and AXIO_HOME.
"""
import argparse
from contextlib import ExitStack, closing
import ctypes
import datetime
import http.server
import json
import os
from pathlib import Path
import platform
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
EXE = ".exe" if os.name == "nt" else ""
RELEASE_BIN = ROOT / "target" / "release" / f"axio{EXE}"
HAS_PTY = os.name == "posix"
LINUX = sys.platform.startswith("linux")
if HAS_PTY:
    import fcntl
    import pty
    import select
    import struct
    import termios

SECTIONS = ["build", "incremental", "test", "size", "version", "handoff", "print", "tui", "memory", "ci"]

# One-line edits for the incremental rebuilds: a comment inserted as the first
# line, so every span in the file moves, as a real edit near the top would.
EDITS = {
    # Used only by import.rs; nothing else in core depends on it.
    "core-leaf": "crates/axio-core/src/toml_lite.rs",
    # The turn loop: most of core and the binary call into it.
    "core-central": "crates/axio-core/src/agent.rs",
    "tui": "crates/axio-tui/src/ui.rs",
}
INCREMENTAL = {
    "debug": ["cargo", "build", "--locked"],
    "test-no-run": ["cargo", "test", "--workspace", "--exclude", "axio-gui", "--locked", "--no-run"],
}


def log(msg):
    print(f"[bench {time.strftime('%H:%M:%S')}] {msg}", file=sys.stderr, flush=True)


def stats(samples, unit, extra=None):
    s = sorted(samples)
    out = {"unit": unit, "n": len(s)}
    if s:
        out.update(median=round(statistics.median(s), 4), min=round(s[0], 4), max=round(s[-1], 4),
                   stdev=round(statistics.stdev(s), 4) if len(s) > 1 else 0.0)
        if len(s) >= 10:
            out["p95"] = round(s[min(len(s) - 1, int(round(0.95 * (len(s) - 1))))], 4)
        out["samples"] = [round(x, 4) for x in samples]
    if extra:
        out.update(extra)
    return out


def run(cmd, env=None, check=True, cwd=ROOT):
    """Runs cmd in the repository; returns (wall seconds, combined output)."""
    start = time.perf_counter()
    p = subprocess.run(cmd, cwd=cwd, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    wall = time.perf_counter() - start
    text = p.stdout.decode(errors="replace")
    if check and p.returncode != 0:
        raise RuntimeError(f"{' '.join(cmd)} exited {p.returncode}:\n{text[-3000:]}")
    return wall, text


def capture(cmd):
    try:
        return subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                              cwd=ROOT).stdout.decode(errors="replace").strip()
    except OSError:
        return None


# ---------------------------------------------------------------- machine


def machine():
    m = {"os": platform.system(), "arch": platform.machine(), "python": platform.python_version(),
         "cores_logical": os.cpu_count()}
    if sys.platform == "darwin":
        m["cpu"] = capture(["sysctl", "-n", "machdep.cpu.brand_string"])
        m["cores_physical"] = int(capture(["sysctl", "-n", "hw.physicalcpu"]) or 0) or None
        perf = capture(["sysctl", "-n", "hw.perflevel0.physicalcpu"])
        eff = capture(["sysctl", "-n", "hw.perflevel1.physicalcpu"])
        if perf and eff:
            m["cores_performance"], m["cores_efficiency"] = int(perf), int(eff)
        m["ram_bytes"] = int(capture(["sysctl", "-n", "hw.memsize"]) or 0)
        m["os_version"] = f"macOS {platform.mac_ver()[0]} ({capture(['sw_vers', '-buildVersion'])})"
        m["model"] = capture(["sysctl", "-n", "hw.model"])
    elif sys.platform.startswith("linux"):
        try:
            info = Path("/proc/cpuinfo").read_text()
            m["cpu"] = next((l.split(":", 1)[1].strip() for l in info.splitlines()
                             if l.startswith("model name")), None)
            mem = Path("/proc/meminfo").read_text().split()
            m["ram_bytes"] = int(mem[mem.index("MemTotal:") + 1]) * 1024
        except (OSError, ValueError):
            pass
        try:
            rel = dict(l.split("=", 1) for l in Path("/etc/os-release").read_text().splitlines() if "=" in l)
            m["os_version"] = rel.get("PRETTY_NAME", "").strip('"') + f" (kernel {platform.release()})"
        except OSError:
            m["os_version"] = f"Linux {platform.release()}"
    else:
        m["cpu"] = platform.processor()
        m["os_version"] = f"{platform.system()} {platform.version()}"
    m["rustc"] = capture(["rustc", "-V"])
    m["cargo"] = capture(["cargo", "-V"])
    m["hyperfine"] = capture(["hyperfine", "--version"]) if shutil.which("hyperfine") else None
    return m


def commit():
    head = capture(["git", "rev-parse", "HEAD"])
    # The measured code is the crates and manifests; bench/ itself does not count.
    dirty = capture(["git", "status", "--porcelain", "--", "crates", "Cargo.toml", "Cargo.lock",
                     "rust-toolchain.toml"])
    return {"sha": head, "subject": capture(["git", "log", "-1", "--format=%s"]),
            "code_dirty": bool(dirty)}


# ---------------------------------------------------------------- builds


def timings_breakdown(profile_args):
    """One extra clean build with --timings; the slowest units from its report."""
    run(["cargo", "clean"])
    run(["cargo", "build", "--locked", "--timings"] + profile_args)
    reports = sorted((ROOT / "target" / "cargo-timings").glob("cargo-timing-*.html"))
    if not reports:
        return None
    html = reports[-1].read_text(errors="replace")
    found = re.search(r"const UNIT_DATA = (\[.*?\]);\s*$", html, re.S | re.M)
    if not found:
        return {"report": str(reports[-1].relative_to(ROOT)), "units": "unparsed"}
    units = json.loads(found.group(1))
    units.sort(key=lambda u: -u.get("duration", 0))
    total = re.search(r"Total time:</td><td>([\d.]+)s", html)

    def frontend(u):
        # Newer cargo: "sections"; older: "rmeta_time".
        for name, span in u.get("sections") or []:
            if name == "frontend":
                return round(span["end"] - span["start"], 2)
        return round(u["rmeta_time"], 2) if u.get("rmeta_time") else None

    return {
        "total_s": float(total.group(1)) if total else None,
        "units": len(units),
        "slowest_units": [{"unit": f"{u['name']} {u.get('target', '').strip()}".strip(),
                           "start_s": u.get("start"), "duration_s": round(u.get("duration", 0), 2),
                           "frontend_s": frontend(u)} for u in units[:10]],
    }


def bench_build(runs):
    out = {}
    for name, args in (("release", ["--release"]), ("debug", [])):
        log(f"--timings breakdown, {name}")
        out[f"timings_{name}"] = timings_breakdown(args)
    # Release last, so the later sections find the binary built.
    for name, args in (("debug", []), ("release", ["--release"])):
        samples = []
        for i in range(runs):
            run(["cargo", "clean"])
            wall, _ = run(["cargo", "build", "--locked"] + args)
            samples.append(wall)
            log(f"clean {name} build {i + 1}/{runs}: {wall:.1f}s")
        out[f"clean_{name}"] = stats(samples, "s", {"command": " ".join(["cargo", "build", "--locked"] + args)})
    return out


RELEASE_BUILD = ["cargo", "build", "--release", "--locked"]
RELEASE_EDIT = "crates/axio/src/main.rs"


def release_rebuild(tree, env, sample):
    path = tree / RELEASE_EDIT
    original = path.read_bytes()
    try:
        path.write_bytes(f"// bench: release rebuild {sample}\n".encode() + original)
        return run(RELEASE_BUILD, env=env, cwd=tree)[0]
    finally:
        path.write_bytes(original)


def bench_incremental(runs):
    out = {}
    for cmd in INCREMENTAL.values():
        run(cmd)
    for key, rel in EDITS.items():
        path = ROOT / rel
        original = path.read_bytes()
        try:
            for profile, cmd in INCREMENTAL.items():
                samples = []
                for i in range(runs):
                    # A different comment each time, so every build sees a new edit.
                    path.write_bytes(f"// bench: incremental probe {i}\n".encode() + original)
                    wall, _ = run(cmd)
                    samples.append(wall)
                out[f"{key}/{profile}"] = stats(samples, "s", {"file": rel, "command": " ".join(cmd)})
                log(f"incremental {key}/{profile}: median {statistics.median(samples):.2f}s")
        finally:
            path.write_bytes(original)
        for cmd in INCREMENTAL.values():
            run(cmd)
    run(RELEASE_BUILD)
    samples = [release_rebuild(ROOT, None, i) for i in range(runs)]
    out["cli/release"] = stats(samples, "s", {"file": RELEASE_EDIT, "command": " ".join(RELEASE_BUILD)})
    return out


def bench_test(runs):
    run(["cargo", "test", "--workspace", "--exclude", "axio-gui", "--locked", "--no-run"])
    samples, text = [], ""
    for i in range(runs):
        wall, text = run(["cargo", "test", "--workspace", "--exclude", "axio-gui", "--locked"])
        samples.append(wall)
        log(f"cargo test {i + 1}/{runs}: {wall:.1f}s")
    # Per test binary, from the last run: "Running <target>" then "finished in".
    per_binary, current = [], None
    for line in text.splitlines():
        line = line.strip()
        if line.startswith("Running ") or line.startswith("Doc-tests "):
            current = re.sub(r" \(.*\)$", "", line)
        found = re.search(r"test result: \w+\. (\d+) passed.*finished in ([\d.]+)s", line)
        if found and current:
            per_binary.append({"binary": current, "tests": int(found.group(1)),
                               "seconds": float(found.group(2))})
            current = None
    per_binary.sort(key=lambda b: -b["seconds"])
    return {"workspace": stats(samples, "s", {"command": "cargo test --workspace --exclude axio-gui --locked",
                                              "per_binary_last_run": per_binary})}


def ensure_release():
    if not RELEASE_BIN.exists():
        log("building the release binary")
        run(["cargo", "build", "--release", "--locked"])
    # macOS checks a new binary on its first exec (hundreds of ms): pay it here.
    for _ in range(3):
        subprocess.run([str(RELEASE_BIN), "--version"], stdout=subprocess.DEVNULL)


def bench_size():
    ensure_release()
    profile = {}
    try:
        import tomllib
        profile = tomllib.loads((ROOT / "Cargo.toml").read_text()).get("profile", {}).get("release", {})
    except ImportError:
        pass
    out = {"release_bytes": RELEASE_BIN.stat().st_size, "profile_release": profile}
    if profile.get("strip") in (True, "symbols"):
        out["stripped_note"] = "[profile.release] strips symbols, so release_bytes is the stripped size"
    elif shutil.which("strip"):
        with tempfile.TemporaryDirectory() as tmp:
            copy = Path(tmp) / RELEASE_BIN.name
            shutil.copy2(RELEASE_BIN, copy)
            subprocess.run(["strip", str(copy)], check=True)
            out["stripped_bytes"] = copy.stat().st_size
    return out


def bench_version(runs):
    ensure_release()
    cmd = [str(RELEASE_BIN), "--version"]
    for _ in range(10):
        subprocess.run(cmd, stdout=subprocess.DEVNULL)
    samples = []
    for _ in range(runs):
        start = time.perf_counter()
        subprocess.run(cmd, stdout=subprocess.DEVNULL)
        samples.append((time.perf_counter() - start) * 1000)
    out = {"python_spawn": stats(samples, "ms", {"method": "subprocess.run wall time, includes Python's spawn cost"})}
    if shutil.which("hyperfine"):
        with tempfile.TemporaryDirectory() as tmp:
            report = Path(tmp) / "h.json"
            subprocess.run(["hyperfine", "-N", "--warmup", "20", "--runs", str(runs), "--export-json",
                            str(report), f"{RELEASE_BIN} --version"],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
            result = json.loads(report.read_text())["results"][0]
        extra = {"method": "hyperfine -N (no shell)"}
        if "times" in result:  # hyperfine 1.x
            times = result["times"]
        else:  # hyperfine 2.x
            times = [m["time_wall_clock"]["value"] for m in result["measurements"]]
            if "instructions" in result.get("summary", {}):
                # Retired instructions barely vary between runs: the steadiest signal here.
                extra["instructions_median"] = result["summary"]["instructions"]["median"]
        out["hyperfine"] = stats([t * 1000 for t in times], "ms", extra)
    return out


def bench_handoff(runs):
    """Wall time of `ax gui --version` handed to a stub axio-gui beside the binary.

    The stub prints and exits. The copy sits in a temporary directory so the
    release directory itself never gains an axio-gui, which would be a profile
    name if it were the real binary.
    """
    ensure_release()
    with tempfile.TemporaryDirectory(prefix="axio-handoff-") as tmp:
        root = Path(tmp)
        exe = root / f"axio{EXE}"
        shutil.copy2(RELEASE_BIN, exe)
        if os.name != "nt":
            exe.chmod(exe.stat().st_mode | 0o755)
        stub = root / f"axio-gui{EXE}"
        if os.name == "nt":
            src = root / "stub.rs"
            src.write_text('fn main() { println!("axio-gui"); }\n')
            subprocess.run(["rustc", "-O", str(src), "-o", str(stub)], check=True, cwd=root)
        else:
            stub.write_text("#!/bin/sh\nprintf '%s\\n' axio-gui\n")
            stub.chmod(0o755)
        cmd = [str(exe), "gui", "--version"]
        probe = subprocess.run(cmd, cwd=root, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        got = probe.stdout.decode(errors="replace")
        if probe.returncode != 0 or "axio-gui" not in got:
            err = probe.stderr.decode(errors="replace")
            raise RuntimeError(f"handoff stub failed ({probe.returncode}): {got}{err}")
        for _ in range(3):
            subprocess.run(cmd, cwd=root, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        samples = []
        for _ in range(runs):
            start = time.perf_counter()
            subprocess.run(cmd, cwd=root, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            samples.append((time.perf_counter() - start) * 1000)
    return {"exec": stats(samples, "ms", {
        "what": "ax gui --version handed off to a stub axio-gui beside the binary",
        "method": "subprocess.run wall time, includes Python's spawn cost",
    })}


# ---------------------------------------------------------------- terminal


class Model(http.server.BaseHTTPRequestHandler):
    """An OpenAI-compatible stub. A prompt containing BENCH_STREAM gets a long
    reply, one token every `interval` seconds; anything else gets "ok"."""
    protocol_version = "HTTP/1.0"

    def log_message(self, *_):
        pass

    def do_GET(self):
        self.server.gets.append(self.path)
        self.send_error(404)

    def do_POST(self):
        srv = self.server
        raw = self.rfile.read(int(self.headers["content-length"]))
        received = time.perf_counter()
        body = json.loads(raw)
        srv.requests.append({"bytes": int(self.headers["content-length"]), "messages": len(body["messages"])})
        if getattr(srv, "record_text", False):
            srv.texts.append(json.dumps(body["messages"]))
        last = json.dumps(body["messages"][-1])
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()

        def event(delta, finish=None):
            choice = {"delta": delta}
            if finish:
                choice["finish_reason"] = finish
            payload = f"data: {json.dumps({'choices': [choice]})}\n\n".encode()
            sent_at = time.perf_counter()
            self.wfile.write(payload)
            self.wfile.flush()
            return sent_at

        try:
            if "BENCH_FETCH" in last and body["messages"][-1]["role"] == "user":
                count = int(body["messages"][-1]["content"].split()[-1])
                calls = [
                    {"index": i, "id": f"fetch-{i}", "function": {
                        "name": "WebFetch", "arguments": json.dumps({
                            "url": f"http://127.0.0.1:{srv.server_port}/bench-fetch/{i}",
                        }),
                    }}
                    for i in range(count)
                ]
                event({"tool_calls": calls}, "tool_calls")
                self.wfile.write(b"data: [DONE]\n\n")
                return
            if "BENCH_STREAM" in last:
                for i in range(srv.tokens):
                    token = f"w{len(srv.sent):05d}"
                    sep = "\n\n" if i % 12 == 11 else " "
                    sent_at = time.perf_counter()
                    event({"content": token + sep})
                    srv.sent.append((token, sent_at))
                    time.sleep(srv.interval)
            else:
                replied = event({"content": srv.reply})
                if srv.finish_delay:
                    time.sleep(srv.finish_delay)
                    srv.timings.append((received, replied, time.perf_counter()))
                    srv.reply_stopped.set()
            event({}, "stop")
            self.wfile.write(b"data: [DONE]\n\n")
        except (BrokenPipeError, ConnectionResetError):
            pass


def stub(tokens=0, interval=0.02, handler=Model, reply="ok", *, finish_delay=0):
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    srv.daemon_threads = True
    srv.requests, srv.gets, srv.sent = [], [], []
    srv.timings = []
    srv.finish_delay = finish_delay
    srv.reply_stopped = threading.Event()
    srv.tokens, srv.interval, srv.reply = tokens, interval, reply
    threading.Thread(target=srv.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True).start()
    return srv


READY = b"\r\x1b[2C"  # the cursor back on the empty prompt, as e2e/golden_tui.py waits for


def fixture_env(root, srv):
    home = Path(tempfile.mkdtemp(prefix="h", dir=root))
    for d in ("home", "tmp", "config", "cache", "data", "state", "axio", "work"):
        (home / d).mkdir()
    return home, {
        "PATH": os.environ.get("PATH", os.defpath),
        "HOME": str(home / "home"), "TMPDIR": str(home / "tmp"),
        "XDG_CONFIG_HOME": str(home / "config"), "XDG_CACHE_HOME": str(home / "cache"),
        "XDG_DATA_HOME": str(home / "data"), "XDG_STATE_HOME": str(home / "state"),
        "AXIO_HOME": str(home / "axio"), "AXIO_MODEL": "stub/test",
        "STUB_BASE_URL": f"http://127.0.0.1:{srv.server_port}", "TERM": "xterm-256color", "LC_ALL": "C",
    }


class Tui:
    """axio in a 100x30 pseudo-terminal, with every read timestamped."""

    def __init__(self, root, srv, args, cwd=None, exe=RELEASE_BIN, *, configure=None, prefix=()):
        self.home, env = fixture_env(root, srv)
        self.cwd = Path(cwd or self.home / "work")
        if configure is not None:
            configure(self.home, self.cwd, env)
        self.out, self.chunks, self.reaped = bytearray(), [], None
        argv = [*prefix, str(exe), *args]
        self.t0 = time.perf_counter()
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            try:
                fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 100, 0, 0))
                os.chdir(self.cwd)
                os.execve(argv[0], argv, env)
            finally:
                os._exit(127)

    def pump(self, timeout):
        r, _, _ = select.select([self.fd], [], [], max(0.0, timeout))
        if not r:
            return False
        try:
            data = os.read(self.fd, 65536)
        except OSError:
            data = b""
        if data:
            self.chunks.append((time.perf_counter(), len(self.out)))
            self.out += data
        return bool(data)

    def wait_for(self, marker, start=0, timeout=15.0):
        """The time `marker` was first read after offset `start`; raises on timeout."""
        marker = marker.encode() if isinstance(marker, str) else marker
        end = time.perf_counter() + timeout
        while (i := self.out.find(marker, start)) == -1:
            if time.perf_counter() > end:
                raise TimeoutError(f"no {marker!r}; last output {bytes(self.out[-300:])!r}")
            if not self.pump(min(0.05, end - time.perf_counter())) and self.reaped is None:
                pid, status, usage = os.wait4(self.pid, os.WNOHANG)
                if pid:
                    self.reaped = (status, usage)
                    raise RuntimeError(f"process exited before {marker!r}: {bytes(self.out[-600:])!r}")
        return self.time_at(i + len(marker)), i + len(marker)

    def time_at(self, offset):
        """When the byte before `offset` arrived."""
        for t, start in reversed(self.chunks):
            if start < offset:
                return t
        return self.t0

    def drain(self, seconds):
        end = time.perf_counter() + seconds
        while time.perf_counter() < end:
            self.pump(end - time.perf_counter())

    def send(self, data):
        os.write(self.fd, data.encode() if isinstance(data, str) else data)
        return time.perf_counter()

    def proc_status(self, field):
        """A size field of /proc/<pid>/status (Linux) in bytes, or None."""
        try:
            for line in Path(f"/proc/{self.pid}/status").read_text().splitlines():
                if line.startswith(field + ":"):
                    return int(line.split()[1]) * 1024
        except (OSError, ValueError, IndexError):
            pass
        return None

    def rss_bytes(self):
        """Resident set now: VmRSS on Linux, else ps (KiB)."""
        if LINUX:
            return self.proc_status("VmRSS")
        text = capture(["ps", "-o", "rss=", "-p", str(self.pid)])
        return int(text) * 1024 if text and text.isdigit() else None

    def close(self, timeout=10.0):
        """Ctrl-U, Ctrl-D, then the child's peak RSS in bytes and CPU time."""
        # Linux carries the pre-exec high-water mark across execve, so wait4's
        # ru_maxrss would include the forked Python child (tens of MiB, more than
        # axio at idle). VmHWM belongs to axio's own address space.
        hwm = self.proc_status("VmHWM") if LINUX and self.reaped is None else None
        if self.reaped is None:
            try:
                self.send(b"\x15\x04")
            except OSError:
                pass
            end = time.perf_counter() + timeout
            while time.perf_counter() < end:
                self.pump(0.02)
                pid, status, usage = os.wait4(self.pid, os.WNOHANG)
                if pid:
                    self.reaped = (status, usage)
                    break
            else:
                os.kill(self.pid, 9)
                self.reaped = os.wait4(self.pid, 0)[1:]
        os.close(self.fd)
        usage = self.reaped[1]
        # ru_maxrss is bytes on macOS and KiB on Linux.
        peak = hwm or (usage.ru_maxrss if sys.platform == "darwin" else usage.ru_maxrss * 1024)
        return {"peak_rss_bytes": peak, "cpu_s": round(usage.ru_utime + usage.ru_stime, 3)}


FIRST_TOKEN = "benchfirsttoken5729"


def turn_latencies(server, index, started, observed):
    if len(server.requests) != index + 1 or len(server.timings) != index + 1:
        raise RuntimeError("expected exactly one new single-token fixture request")
    received, replied, finish_at = server.timings[index]
    if not started <= received <= replied <= observed:
        raise RuntimeError("turn timestamps are out of order")
    if observed >= finish_at:
        raise RuntimeError("expected to observe the first token before stop")
    return (received - started) * 1000, (observed - replied) * 1000


def print_text_time(pipe, token, timeout=15):
    output = bytearray()
    deadline = time.perf_counter() + timeout
    while (remaining := deadline - time.perf_counter()) > 0:
        ready, _, _ = select.select([pipe], [], [], remaining)
        if not ready:
            break
        chunk = os.read(pipe.fileno(), 65536)
        observed = time.perf_counter()
        if not chunk:
            break
        output.extend(chunk)
        while (newline := output.find(b"\n")) != -1:
            event = json.loads(output[:newline])
            del output[:newline + 1]
            if isinstance(event, dict) and event.get("type") == "text" and event.get("text") == token:
                return observed
    raise RuntimeError(f"no text event for {token!r} in print output: {bytes(output[-600:])!r}")


def bench_print(root, runs, exe=RELEASE_BIN):
    starts, replies = [], []
    with stub(reply=FIRST_TOKEN, finish_delay=0.1) as srv:
        try:
            for i in range(runs):
                home, env = fixture_env(root, srv)
                args = [str(exe), "--no-session", "-p", "--output-format", "stream-json", "Say hello"]
                started = time.perf_counter()
                with subprocess.Popen(args, env=env, cwd=home / "work", stdin=subprocess.DEVNULL,
                                      stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
                    try:
                        observed = print_text_time(child.stdout, FIRST_TOKEN)
                        _, stderr = child.communicate(timeout=15)
                        if child.returncode:
                            raise RuntimeError(f"print exited {child.returncode}: {stderr[-600:]!r}")
                    finally:
                        if child.poll() is None:
                            child.kill()
                start, reply = turn_latencies(srv, i, started, observed)
                starts.append(start)
                replies.append(reply)
        finally:
            srv.shutdown()
    return {"start_to_request": stats(starts, "ms"), "reply_to_first_token": stats(replies, "ms")}


def bench_turn(root, runs, exe=RELEASE_BIN):
    enters, replies = [], []
    # The Markdown renderer keeps a partial word until it has a delimiter.
    with stub(reply=FIRST_TOKEN + "\n", finish_delay=0.1) as srv:
        try:
            for i in range(runs):
                srv.reply_stopped.clear()
                with closing(Tui(root, srv, ["--no-session"], exe=exe)) as tui:
                    _, ready = tui.wait_for(READY)
                    tui.send("Say hello")
                    _, typed = tui.wait_for("Say hello", ready)
                    started = time.perf_counter()
                    tui.send("\r")
                    observed, token = tui.wait_for(FIRST_TOKEN, typed)
                    if not srv.reply_stopped.wait(15):
                        raise RuntimeError("fixture did not finish the TUI reply")
                    tui.wait_for(READY, token)
                    enter, reply = turn_latencies(srv, i, started, observed)
                    enters.append(enter)
                    replies.append(reply)
        finally:
            srv.shutdown()
    return {"enter_to_request": stats(enters, "ms"), "reply_to_first_token": stats(replies, "ms")}


class MachTimebaseInfo(ctypes.Structure):
    _fields_ = [("numer", ctypes.c_uint32), ("denom", ctypes.c_uint32)]


class DarwinUsage(ctypes.Structure):
    # rusage_info_v0 in sys/resource.h.
    _fields_ = [("uuid", ctypes.c_uint8 * 16)] + [
        (name, ctypes.c_uint64) for name in (
            "user_time", "system_time", "pkg_idle_wkups", "interrupt_wkups", "pageins",
            "wired_size", "resident_size", "phys_footprint", "proc_start_abstime", "proc_exit_abstime",
        )
    ]


def darwin_usage(lib, pid):
    usage = DarwinUsage()
    if lib.proc_pid_rusage(pid, 0, ctypes.byref(usage)) != 0:
        raise OSError(ctypes.get_errno(), f"proc_pid_rusage({pid})")
    return usage


def mach_seconds(ticks, numer, denom):
    return ticks * numer / (denom * 1_000_000_000)


def linux_cpu_ticks(stat):
    # The command can contain spaces and right parentheses. Split at the last one.
    fields = stat.rsplit(")", 1)[1].split()
    return sum(map(int, fields[11:13]))


def process_cpu_seconds(pid):
    if LINUX:
        return linux_cpu_ticks(Path(f"/proc/{pid}/stat").read_text()) / os.sysconf("SC_CLK_TCK")
    if sys.platform == "darwin":
        lib = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
        usage = darwin_usage(lib, pid)
        scale = MachTimebaseInfo()
        if (error := lib.mach_timebase_info(ctypes.byref(scale))) != 0:
            raise RuntimeError(f"mach_timebase_info returned {error}")
        return mach_seconds(usage.user_time + usage.system_time, scale.numer, scale.denom)
    raise NotImplementedError("idle CPU needs Linux /proc or macOS proc_pid_rusage")


def linux_idle_wakeups(task):
    total = 0
    for thread in task.iterdir():
        try:
            status = (thread / "status").read_text()
        except FileNotFoundError:  # A disappearing thread may race the snapshot.
            continue
        for line in status.splitlines():
            if line.startswith(("voluntary_ctxt_switches:", "nonvoluntary_ctxt_switches:")):
                total += int(line.split()[1])
    return total


def process_idle_wakeups(pid):
    if LINUX:
        return linux_idle_wakeups(Path(f"/proc/{pid}/task"))
    if sys.platform == "darwin":
        lib = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
        usage = darwin_usage(lib, pid)
        return usage.pkg_idle_wkups + usage.interrupt_wkups
    raise NotImplementedError("idle wakeups need Linux /proc or macOS proc_pid_rusage")


def drain_tuis(tuis, seconds):
    fds = {tui.fd: tui for tui in tuis}
    end = time.perf_counter() + seconds
    while (remaining := end - time.perf_counter()) > 0:
        ready, _, _ = select.select(fds, [], [], remaining)
        for fd in ready:
            if not fds[fd].pump(0):
                raise RuntimeError("TUI exited during the idle window")


def bench_idle_wakeups(root, exes, seconds=5):
    """Sample all the listed executables in the same idle window."""
    with ExitStack() as stack:
        srv = stack.enter_context(stub())
        stack.callback(srv.shutdown)
        tuis = [stack.enter_context(closing(Tui(root, srv, ["--no-session"], exe=exe))) for exe in exes]
        for tui in tuis:
            tui.wait_for(READY)
        drain_tuis(tuis, 1)
        starts = [(process_idle_wakeups(tui.pid), time.perf_counter()) for tui in tuis]
        drain_tuis(tuis, seconds)
        samples = []
        for tui, (before, started) in zip(tuis, starts):
            wakeups = process_idle_wakeups(tui.pid) - before
            if wakeups < 0:
                raise RuntimeError("idle counter decreased during the sample")
            samples.append(wakeups / (time.perf_counter() - started))
        if srv.requests or srv.gets:
            raise RuntimeError("model request during the idle wakeups sample")
    return samples


def bench_first_frame(root, runs, exe=RELEASE_BIN):
    srv = stub()
    first_byte, ready = [], []
    for i in range(runs + 2):
        tui = Tui(root, srv, ["--no-session"], exe=exe)
        t, _ = tui.wait_for(READY)
        if i >= 2:  # two warm-up launches
            ready.append((t - tui.t0) * 1000)
            first_byte.append((tui.chunks[0][0] - tui.t0) * 1000)
        tui.close()
    srv.shutdown()
    return {
        "first_output": stats(first_byte, "ms", {"what": "fork to the first byte axio writes"}),
        "prompt_ready": stats(ready, "ms", {"what": "fork to the drawn prompt with the cursor on it"}),
        "requests_before_first_frame": {"get": srv.gets, "post": len(srv.requests)},
    }


class SlowPage(Model):
    def do_GET(self):
        if not self.path.startswith("/bench-fetch/"):
            return super().do_GET()
        self.server.gets.append(self.path)
        time.sleep(self.server.interval)
        self.send_response(200)
        self.send_header("content-type", "text/plain")
        self.end_headers()
        self.wfile.write(b"bench page")


def bench_tool_calls(root, runs, exe=RELEASE_BIN):
    """Prompt to prompt again for one or two WebFetch calls, at 250 ms each."""
    srv = stub(interval=0.25, handler=SlowPage)
    out = {}
    try:
        for count, name in ((1, "one"), (2, "two")):
            times = []
            for _ in range(runs):
                tui = Tui(root, srv, ["--no-session", "--profile", "full",
                                      "--permission-mode", "bypassPermissions"], exe=exe)
                try:
                    _, offset = tui.wait_for(READY)
                    before = len(srv.gets)
                    start = tui.send(f"BENCH_FETCH {count}\r")
                    end, _ = tui.wait_for(READY, offset)
                    if len(srv.gets) != before + count:
                        raise RuntimeError(f"expected {count} fetches: {bytes(tui.out[-600:])!r}")
                    times.append((end - start) * 1000)
                finally:
                    tui.close()
            out[name] = stats(times, "ms")
    finally:
        srv.shutdown()
        srv.server_close()
    return out


class McpHttp(http.server.BaseHTTPRequestHandler):
    """A streamable HTTP MCP server. `initialize` waits `server.delay` seconds."""

    protocol_version = "HTTP/1.0"

    def log_message(self, *_):
        pass

    def do_POST(self):
        length = int(self.headers.get("content-length", "0") or 0)
        raw = self.rfile.read(length) if length else b"{}"
        try:
            body = json.loads(raw)
        except json.JSONDecodeError:
            body = {}
        method = body.get("method")
        if method == "initialize" and self.server.delay:
            time.sleep(self.server.delay)
        if "id" not in body:
            self.send_response(202)
            self.send_header("content-length", "0")
            self.end_headers()
            return
        if method == "initialize":
            result = {
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "remote"},
            }
            extra = "mcp-session-id: s1\r\n"
        elif method == "tools/list":
            result = {"tools": [{
                "name": "ping",
                "description": "Ping.",
                "inputSchema": {"type": "object"},
            }]}
            extra = ""
        else:
            self.send_error(404)
            return
        payload = json.dumps({"jsonrpc": "2.0", "id": body["id"], "result": result}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(payload)))
        if extra:
            self.send_header("mcp-session-id", "s1")
        self.end_headers()
        self.wfile.write(payload)


def mcp_http(delay):
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), McpHttp)
    srv.delay = delay
    threading.Thread(target=srv.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True).start()
    return srv


STDIO_MCP = r"""
import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        msg = json.loads(line)
    except json.JSONDecodeError:
        continue
    if "id" not in msg:
        continue
    method = msg.get("method")
    if method == "initialize":
        result = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
                  "serverInfo": {"name": "local"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "ping", "description": "Ping.",
                             "inputSchema": {"type": "object"}}]}
    else:
        continue
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}) + "\n")
    sys.stdout.flush()
"""


def bench_configured_frame(root, runs, exe=RELEASE_BIN, delay=0.3):
    """Prompt time with a stdio MCP server and an HTTP one that delays initialize."""
    model = stub()
    remote = mcp_http(delay)
    script = root / "stdio_mcp.py"
    script.write_text(STDIO_MCP)
    doc = json.dumps({
        "mcpServers": {
            "remote": {"type": "http", "url": f"http://127.0.0.1:{remote.server_port}/mcp"},
            "local": {"command": sys.executable, "args": [str(script)]},
        }
    })

    def configure(home, _cwd, _env):
        (home / "axio" / "mcp.json").write_text(doc)

    ready = []
    for i in range(runs + 2):
        tui = Tui(root, model, ["--no-session"], exe=exe, configure=configure)
        t, _ = tui.wait_for(READY)
        if i >= 2:
            ready.append((t - tui.t0) * 1000)
        tui.close()
    remote.shutdown()
    model.shutdown()
    return {
        "prompt_ready": stats(ready, "ms", {
            "what": "fork to the prompt, with a stdio MCP server and an HTTP one "
                    f"that waits {delay:.3f}s on initialize",
        }),
    }


HEAVY_STDIO = r"""
import json, sys, time
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        msg = json.loads(line)
    except json.JSONDecodeError:
        continue
    if "id" not in msg:
        continue
    method = msg.get("method")
    if method == "initialize":
        time.sleep(0.3)
        result = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
                  "serverInfo": {"name": "heavy"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "ping", "description": "Ping.",
                             "inputSchema": {"type": "object"}}]}
    else:
        continue
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}) + "\n")
    sys.stdout.flush()
"""

# About 50 KB. The heavy frame reads this from the working directory, plus
# shorter instruction files in the parent directories and the agent home.
HEAVY_RULES = "Keep changes small and match the surrounding code. " * 1000


def bench_heavy_frame(root, runs, exe=RELEASE_BIN):
    """Prompt time with 50 skills, 5 plugins, 5 slow MCP connectors and nested instructions."""
    model = stub()
    script = root / "heavy_mcp.py"
    script.write_text(HEAVY_STDIO)
    project = root / "proj" / "a" / "b" / "c"

    def configure(home, cwd, _env):
        axio = home / "axio"
        for i in range(50):
            d = axio / "skills" / f"skill-{i:02d}"
            d.mkdir(parents=True)
            (d / "SKILL.md").write_text(
                f"---\nname: skill-{i:02d}\ndescription: Do task {i} for the project.\n---\nFollow the file.\n"
            )
        servers = {}
        for i in range(5):
            plug = axio / "plugins" / f"plug-{i}"
            (plug / ".claude-plugin").mkdir(parents=True)
            (plug / ".claude-plugin" / "plugin.json").write_text(
                json.dumps({"name": f"plug-{i}", "version": "1.0.0"})
            )
            (plug / "hooks").mkdir()
            (plug / "hooks" / "hooks.json").write_text('{"hooks":{}}\n')
            if i == 0:
                skill = plug / "skills" / "plug-skill"
                skill.mkdir(parents=True)
                (skill / "SKILL.md").write_text(
                    "---\nname: plug-skill\ndescription: From a plugin.\n---\nUse the plugin skill.\n"
                )
            if i == 1:
                (plug / "agents").mkdir()
                (plug / "agents" / "helper.md").write_text(
                    "---\nname: helper\ndescription: From a plugin.\n---\nHelp.\n"
                )
            if i == 2:
                (plug / ".mcp.json").write_text(
                    json.dumps({"mcpServers": {"plug": {"command": sys.executable, "args": [str(script)]}}})
                )
            servers[f"stub-{i}"] = {"command": sys.executable, "args": [str(script)]}
        (axio / "mcp.json").write_text(json.dumps({"mcpServers": servers}))
        (axio / "AGENTS.md").write_text("Global instructions.\n")
        levels = [cwd.parents[2], cwd.parents[1], cwd.parents[0], cwd]
        texts = [
            "Short instructions at the project root.\n" * 8,
            "Nested instructions, one directory down.\n" * 8,
            "Nested instructions, two directories down.\n" * 8,
            HEAVY_RULES,
        ]
        for d, text in zip(levels, texts):
            d.mkdir(parents=True, exist_ok=True)
            (d / "AGENTS.md").write_text(text)

    model.record_text = True
    model.texts = []
    ready, echo = [], []
    for i in range(runs + 2):
        tui = Tui(root, model, ["--no-session"], cwd=project, exe=exe, configure=configure)
        t, ready_at = tui.wait_for(READY)
        if i == 0:
            del model.requests[:]
            model.texts.clear()
            tui.send("hi\r")
            tui.wait_for("ok", ready_at, timeout=30)
            text = "\n".join(model.texts)
            skills = sum(f"skill-{i:02d}" in text for i in range(50))
            instructions = text.count("<project-instructions ")
            if skills != 50 or "plug-skill" not in text or instructions != 5:
                raise RuntimeError(
                    f"the heavy home was not loaded: {skills} skills, "
                    f"{instructions} instruction files"
                )
        if i >= 2:
            ready.append((t - tui.t0) * 1000)
            mark = len(tui.out)
            t_key = tui.send("zq")
            seen, _ = tui.wait_for("zq", mark, timeout=30)
            echo.append((seen - t_key) * 1000)
        tui.close()
    model.shutdown()
    return {
        "prompt_ready": stats(ready, "ms", {
            "what": "fork to the prompt with 50 skills, 5 plugins, 5 stdio MCP "
                    "connectors that wait 0.3s on initialize, a 50 KB AGENTS.md "
                    "and nested instruction files",
        }),
        "key_echo": stats(echo, "ms", {
            "what": "a character typed as soon as the heavy prompt is drawn, until it is echoed",
        }),
    }


def bench_typing(root, samples, tokens, exe=RELEASE_BIN):
    """Keys sent while a long reply streams. axio does not echo the prompt
    editor during a turn, so per sample this types a word and presses Enter,
    and measures Enter to the "queued: <word>" notice."""
    srv = stub(tokens=tokens, interval=0.02)
    tui = Tui(root, srv, ["--no-session"], exe=exe)
    tui.wait_for(READY)
    mark = len(tui.out)
    tui.send("BENCH_STREAM go\r")
    tui.wait_for("w00000", mark)
    tui.drain(0.5)
    queued, echoed = [], False
    for k in range(samples):
        word = f"q{k:03d}"
        mark = len(tui.out)
        for ch in word:
            tui.send(ch)
            tui.drain(0.01)
        tui.drain(0.1)
        # Echo would put the word on screen before Enter.
        echoed = echoed or word.encode() in tui.out[mark:]
        t_enter = tui.send("\r")
        t, _ = tui.wait_for(f"queued: {word}", mark)
        queued.append((t - t_enter) * 1000)
        tui.drain(0.05)
    streaming_left = len(srv.sent) < tokens
    # Stream render latency: server write to the token reaching the terminal.
    tui.wait_for(f"w{tokens - 1:05d}", 0, timeout=tokens * 0.05 + 10)
    render = []
    for token, sent_at in srv.sent:
        i = tui.out.find(token.encode())
        if i != -1:
            render.append((tui.time_at(i + len(token)) - sent_at) * 1000)
    tui.drain(1.0)
    rss_after = tui.rss_bytes()
    usage = tui.close()
    srv.shutdown()
    return {
        "echo_while_streaming": echoed,
        "enter_to_queued_notice": stats(queued, "ms", {
            "what": "Enter during a streaming reply to the 'queued: <text>' notice",
            "stream_still_running_at_last_sample": streaming_left}),
        "stream_token_to_screen": stats(render, "ms", {
            "what": f"stub writes a token to it reaching the pty; {tokens} tokens, one per 20 ms"}),
        "rss_after_reply_bytes": rss_after,
        **{f"process_{k}": v for k, v in usage.items()},
    }


def bench_esc(root, runs, exe=RELEASE_BIN):
    srv = stub(tokens=400, interval=0.02)
    tui = Tui(root, srv, ["--no-session"], exe=exe)
    tui.wait_for(READY)
    samples = []
    for _ in range(runs):
        tui.drain(0.2)
        first = len(srv.sent)
        mark = len(tui.out)
        tui.send("BENCH_STREAM again\r")
        while len(srv.sent) <= first:
            tui.pump(0.01)
        tui.wait_for(srv.sent[first][0], mark)
        tui.drain(0.3)
        mark = len(tui.out)
        t_esc = tui.send(b"\x1b")
        t, end = tui.wait_for("stopped", mark)
        samples.append((t - t_esc) * 1000)
        tui.wait_for(READY, end)
    tui.close()
    srv.shutdown()
    return stats(samples, "ms", {"what": "Esc during a streaming reply to the 'stopped' line"})


def write_session(path, cwd, turns):
    """A session in the JSONL form axio writes (crates/axio-core/src/session.rs)."""
    prose = ("The parser reads one token at a time and keeps a small stack of open "
             "brackets so that it can report the first unbalanced one. ")
    listing = "\n".join(f"{n:4} | let value_{n} = compute(input, {n}) + offset; // keep" for n in range(60))
    with open(path, "w") as f:
        f.write(json.dumps({"type": "session", "version": 1, "cwd": str(cwd),
                            "created_ms": int(time.time() * 1000)}) + "\n")
        for t in range(turns):
            call = f"call_{t}"
            for m in (
                {"role": "user", "content": [{"type": "text", "text": f"Step {t}: " + prose * 2}]},
                {"role": "assistant", "content": [{"type": "tool_call", "id": call, "name": "Bash",
                                                   "input": {"command": f"sed -n 1,60p src/part_{t}.rs"}}]},
                {"role": "user", "content": [{"type": "tool_result", "id": call, "output": listing,
                                              "is_error": False}]},
                {"role": "assistant", "content": [{"type": "text", "text": f"## Step {t}\n\n" + prose * 6}]},
            ):
                f.write(json.dumps({"type": "message", "message": m}) + "\n")
    return turns * 4


def bench_memory(root, runs, sessions, exe=RELEASE_BIN):
    srv = stub()
    idle, idle_peak = [], []
    for _ in range(runs):
        tui = Tui(root, srv, ["--no-session"], exe=exe)
        tui.wait_for(READY)
        tui.drain(1.0)
        idle.append(tui.rss_bytes())
        idle_peak.append(tui.close()["peak_rss_bytes"])
    mib = lambda xs: stats([x / 2**20 for x in xs], "MiB")
    out = {"idle_rss": mib(idle), "idle_peak_rss": mib(idle_peak),
           "method": "resident size from /proc VmRSS on Linux, ps -o rss elsewhere; "
                     "peak from VmHWM on Linux, wait4() ru_maxrss elsewhere"}
    for name, turns in sessions.items():
        ready, resumed, after, peak, compacted = [], [], [], [], False
        for _ in range(runs):
            home = Path(tempfile.mkdtemp(prefix="s", dir=root))
            session = home / "long.jsonl"
            msgs = write_session(session, home, turns)
            tui = Tui(root, srv, ["--session", str(session)], cwd=home, exe=exe)
            t, end = tui.wait_for(READY, timeout=60)
            if f"resumed {msgs} messages".encode() not in tui.out:
                raise RuntimeError(f"session not resumed: {bytes(tui.out[-600:])!r}")
            ready.append((t - tui.t0) * 1000)
            tui.drain(1.0)
            resumed.append(tui.rss_bytes())
            # One more turn sends the history to the provider, or compacts it
            # first when it is near the stub model's 128k-token window.
            del srv.requests[:]
            tui.send("one more\r")
            tui.wait_for(READY, end, timeout=60)
            tui.drain(1.0)
            after.append(tui.rss_bytes())
            compacted = b"compacted:" in tui.out[end:]
            peak.append(tui.close()["peak_rss_bytes"])
        out[name] = {
            "messages": msgs, "file_bytes": session.stat().st_size,
            "resume_to_prompt": stats(ready, "ms"),
            "rss_after_resume": mib(resumed),
            "rss_after_one_turn": mib(after),
            "peak_rss": mib(peak),
            "next_turn_compacted": compacted,
            "next_turn_requests": list(srv.requests),
        }
    srv.shutdown()
    return out


def bench_tui(runs, samples, tokens, idle_runs):
    ensure_release()
    with tempfile.TemporaryDirectory(prefix="axio-bench-") as raw:
        root = Path(raw).resolve()
        return {
            "first_frame": bench_first_frame(root, runs),
            "first_frame_heavy": bench_heavy_frame(root, runs),
            "first_frame_mcp": bench_configured_frame(root, runs),
            "turn": bench_turn(root, runs),
            **({"idle_wakeups": stats([bench_idle_wakeups(root, (RELEASE_BIN,))[0] for _ in range(idle_runs)],
                                      "wakeups/s", {"window_s": 5})}
               if LINUX or sys.platform == "darwin" else {}),
            "tool_calls": bench_tool_calls(root, runs),
            "typing_while_streaming": bench_typing(root, samples, tokens),
            "esc_to_stopped": bench_esc(root, max(5, runs // 2)),
        }


def bench_print_section(runs):
    ensure_release()
    with tempfile.TemporaryDirectory(prefix="axio-bench-") as raw:
        return bench_print(Path(raw).resolve(), runs)


def bench_memory_section(runs, long_turns):
    ensure_release()
    # 60 turns stay under the stub model's 128k-token window; long_turns do not.
    sessions = {"session_in_context": 60, "session_long": long_turns}
    with tempfile.TemporaryDirectory(prefix="axio-bench-") as raw:
        return bench_memory(Path(raw).resolve(), runs, sessions)


# ---------------------------------------------------------------- CI


def bench_ci(limit):
    if not shutil.which("gh"):
        raise RuntimeError("gh is not installed")
    repo = "axio-sh/axio"
    listing = json.loads(capture(["gh", "run", "list", "--repo", repo, "--workflow", "ci.yml", "--branch", "main",
                                  "--status", "success", "--limit", str(limit),
                                  "--json", "databaseId,headSha,createdAt"]) or "[]")
    if not listing:
        raise RuntimeError("gh returned no runs (not signed in?)")

    def secs(item):
        a, b = item.get("startedAt"), item.get("completedAt")
        if not a or not b or a.startswith("0001"):
            return None
        parse = lambda s: datetime.datetime.fromisoformat(s.replace("Z", "+00:00"))
        return (parse(b) - parse(a)).total_seconds()

    jobs, steps = {}, {}
    for r in listing:
        data = json.loads(capture(["gh", "run", "view", str(r["databaseId"]), "--repo", repo, "--json", "jobs"]))
        for job in data["jobs"]:
            if (d := secs(job)) is not None:
                jobs.setdefault(job["name"], []).append(d)
            for step in job.get("steps", []):
                if (d := secs(step)) is not None:
                    steps.setdefault(job["name"], {}).setdefault(step["name"], []).append(d)
    return {
        "runs": [{"id": r["databaseId"], "sha": r["headSha"][:9], "created": r["createdAt"]} for r in listing],
        "jobs": {name: stats(v, "s") for name, v in sorted(jobs.items())},
        "slowest_steps": {name: sorted(({"step": s, "median_s": statistics.median(v), "n": len(v)}
                                              for s, v in st.items()),
                                       key=lambda x: -x["median_s"])[:4]
                          for name, st in sorted(steps.items())},
    }


# ---------------------------------------------------------------- main


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--out", type=Path, help="JSON file to write (default target/bench/<os>-<arch>.json)")
    ap.add_argument("--only", help="comma-separated sections: " + ",".join(SECTIONS))
    ap.add_argument("--runs", type=int, default=5, help="runs for builds, incremental builds and tests")
    ap.add_argument("--quick", action="store_true", help="one or two runs of everything, for trying the harness")
    ap.add_argument("--session-turns", type=int, default=1000, help="turns in the long resumed session (4 messages each)")
    a = ap.parse_args()
    only = a.only.split(",") if a.only else SECTIONS
    unknown = set(only) - set(SECTIONS)
    if unknown:
        ap.error(f"unknown sections: {', '.join(sorted(unknown))}")
    runs = 1 if a.quick else a.runs
    plan = {
        "build": lambda: bench_build(runs),
        "incremental": lambda: bench_incremental(runs),
        "test": lambda: bench_test(runs),
        "size": bench_size,
        "version": lambda: bench_version(20 if a.quick else 300),
        "handoff": lambda: bench_handoff(20 if a.quick else 100),
        "print": lambda: bench_print_section(runs),
        "tui": lambda: bench_tui(3 if a.quick else 20, 5 if a.quick else 40, 300 if a.quick else 1200, runs),
        "memory": lambda: bench_memory_section(1 if a.quick else 3, 100 if a.quick else a.session_turns),
        "ci": lambda: bench_ci(5),
    }
    report = {"schema": 1, "generated_at": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
              "commit": commit(), "machine": machine(), "runs": runs, "results": {}, "skipped": {}}
    for name in SECTIONS:
        if name not in only:
            continue
        if name in ("print", "tui", "memory") and not HAS_PTY:
            report["skipped"][name] = "needs POSIX selectable pipes or a pseudo-terminal; not on Windows"
            continue
        log(f"section {name}")
        try:
            report["results"][name] = plan[name]()
        except Exception as error:  # one failing section must not lose the others
            if name != "ci":
                raise
            report["skipped"][name] = str(error)
    out = a.out or ROOT / "target" / "bench" / f"{platform.system().lower()}-{platform.machine().lower()}.json"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(report, indent=2) + "\n")
    log(f"wrote {out}")


if __name__ == "__main__":
    main()
