"""Compare axio's complete 100x30 pseudo-terminal session against the golden."""
import base64
import difflib
import loopback  # noqa: F401  (skips a 35 s reverse lookup on macOS)
import errno
import fcntl
import http.server
import json
import os
from pathlib import Path
import pty
import re
import select
import shlex
import signal
import struct
import sys
import tempfile
import termios
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
GOLDEN = ROOT / "crates/axio/tests/golden"
FIXTURE = json.loads((GOLDEN / "session.json").read_text(encoding="utf-8"))
LIMIT = 15


class Model(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def setup(self):
        self.request.settimeout(LIMIT)
        super().setup()

    def do_POST(self):
        requests = self.server.requests
        if self.path != "/v1/chat/completions" or len(requests) >= len(self.server.replies):
            requests.append(f"unexpected POST {self.path}".encode())
            self.send_error(400)
            return
        reply = self.server.replies[len(requests)]
        requests.append(self.rfile.read(int(self.headers["Content-Length"])))
        body = "".join(f"data: {json.dumps(event)}\n\n" for event in reply)
        body = (body + "data: [DONE]\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def run_pty(bin_path, work, env, server, interact=None, redirect=None):
    args = [
        str(bin_path), "--no-session", "--no-project-config", "--profile", "golden",
        "-m", "golden/fixture", "--permission-mode", "bypassPermissions",
    ]
    pid, fd = pty.fork()
    if pid == 0:
        # Set the size on the slave before axio can draw its first frame.
        try:
            server.server_close()
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 100, 0, 0))
            os.chdir(work)
            if redirect is not None:
                with redirect.open("wb") as stream:
                    os.dup2(stream.fileno(), 1)
            os.execve(bin_path, args, env)
        except OSError as error:
            os.write(2, f"{error}\n".encode())
            os._exit(1)

    # Start the thread after fork so the child inherits no locks.
    thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.02})
    thread.start()
    deadline = time.monotonic() + LIMIT
    output = bytearray()

    def read():
        remaining = deadline - time.monotonic()
        if remaining <= 0 or not select.select([fd], [], [], remaining)[0]:
            raise RuntimeError(f"PTY timed out. Last output: {bytes(output[-1200:])!r}")
        try:
            data = os.read(fd, 65536)
        except OSError as error:
            if error.errno != errno.EIO:  # Linux PTYs report EIO on slave close.
                raise
            data = b""
        output.extend(data)
        return bool(data)

    def wait_for(marker, start=0):
        while (index := output.find(marker, start)) == -1:
            if not read():
                raise RuntimeError(f"PTY closed before {marker!r}. Last output: {bytes(output[-1200:])!r}")
        return index + len(marker)

    reaped = False
    try:
        # Wait for the cursor to return to the empty prompt before sending input.
        ready = b"\r\x1b[2C" if redirect is None else b"Ctrl-D exits"
        start = wait_for(ready)
        if interact is None:
            os.write(fd, b"\x1b[200~" + FIXTURE["prompt"].encode() + b"\x1b[201~\r")
            wait_for(ready, start)
        else:
            interact(fd, output, wait_for, start)
        os.write(fd, b"\x04")
        while read():
            pass
        while time.monotonic() < deadline:
            done, status = os.waitpid(pid, os.WNOHANG)
            if done:
                reaped = True
                if os.waitstatus_to_exitcode(status) != 0:
                    raise RuntimeError(f"axio exited with {os.waitstatus_to_exitcode(status)}: {bytes(output)!r}")
                return output.decode()
            time.sleep(0.005)
        raise RuntimeError("axio held the process open after closing the PTY")
    finally:
        if not reaped:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
        os.close(fd)
        server.shutdown()
        thread.join()


def compose(fd, output, wait_for, start):
    raw = termios.tcgetattr(fd)
    ready = b"\r\x1b[2C\x1b[?2026l"
    for draft, key, marker in (
        (b"/bogus", b"\x07", b"list the commands"),
        (b"/status", b"\x1b[103;5u", b"not saved"),
    ):
        os.write(fd, b"\x1b[200~" + draft + b"\x1b[201~" + key)
        opened = wait_for(b"editor ready: " + draft, start)
        assert b"\x1b[?2004l\x1b[<u" in output[start:opened], output[start:opened]
        cooked = termios.tcgetattr(fd)[3]
        assert cooked & termios.ICANON and cooked & termios.ECHO
        os.write(fd, b"editor input\n")
        closed = wait_for(b"\x1b[?1049l\x1b[?2004h\x1b[>1u", opened)
        painted = wait_for(b"\x1b[?2026l", closed)
        assert termios.tcgetattr(fd) == raw
        shown = b"/help" if draft == b"/bogus" else draft
        frame = output[closed:painted]
        assert shown in frame, frame
        assert b"\x1b[31m" not in frame, frame
        os.write(fd, b"\r")
        start = wait_for(ready, wait_for(marker, painted))


def copy(fd, output, wait_for, start):
    ready = b"\r\x1b[2C"
    for prompt in (b"first reply", b"second reply"):
        os.write(fd, b"\x1b[200~" + prompt + b"\x1b[201~\r")
        start = wait_for(ready, start)
    for command, expected, note in (
        (b"/copy", "é" * 37_499, b"copied 37499 characters (truncated"),
        (b"/copy 2", "old\n````sh\n  echo é\n```\n````\nend", b"copied 32 characters"),
        (b"/copy code", "  echo é\n```", b"copied 12 characters"),
    ):
        os.write(fd, command + b"\r")
        osc = b"\x1bPtmux;\x1b\x1b]52;c;" + base64.b64encode(expected.encode()) + b"\x07\x1b\\"
        end = wait_for(note, start)
        assert osc in output[start:end], f"{command!r} wrote an unexpected clipboard payload"
        start = wait_for(ready, end)


def unsupported_copy(fd, output, wait_for, start):
    os.write(fd, b"/copy\r")
    wait_for(b"terminal does not support OSC 52", start)
    assert b"\x1b]52;" not in output


def check_compose(bin_path, root, work, env, server):
    helper = root / "test editor.py"
    helper.write_text(
        """import os
from pathlib import Path
import stat
import sys
import termios

assert sys.argv[1] == 'two words' and sys.argv[2] == '$()'
path = Path(sys.argv[3])
assert stat.S_IMODE(path.stat().st_mode) == 0o600
assert all(os.isatty(fd) for fd in range(3))
draft = path.read_text()
sys.stdout.write('\\x1b[?1049h')
print('editor ready: ' + draft, flush=True)
assert sys.stdin.readline() == 'editor input\\n'
path.write_text('\\x1b[31m/help\\t\\x1b[0m')
# The editor may leave settings behind. Axio must use its own saved mode.
settings = termios.tcgetattr(0)
settings[1] &= ~termios.OPOST
termios.tcsetattr(0, termios.TCSANOW, settings)
sys.stdout.write('\\x1b[?1049l')
sys.exit(0 if draft == '/bogus' else 7)
""", encoding="utf-8")
    visual = f"{shlex.quote(sys.executable)} {shlex.quote(str(helper))} 'two words' '$()'"
    run_pty(bin_path, work, dict(env, VISUAL=visual, EDITOR="wrong-editor"), server, compose)
    assert not list((root / "tmp").iterdir()), "compose temp file leaked"
    assert not server.requests, "compose called the provider"
    print("PASS golden external editor handoff")


def check_copy(bin_path, work, env, server):
    replies = [
        "old\n````sh\n  echo \x1b[31mé\x1b[0m\n```\n````\nend",
        "é" * 37_499 + "🙂more",
    ]
    server.replies = [
        [{"choices": [{"delta": {"content": reply}, "finish_reason": "stop"}]}]
        for reply in replies
    ]
    run_pty(bin_path, work, dict(env, TMUX="fixture"), server, copy)
    assert len(server.requests) == 2, "copy called the provider"
    run_pty(bin_path, work, dict(env, TERM="dumb"), server, unsupported_copy)
    redirected = work.parent / "redirected"
    run_pty(bin_path, work, env, server, unsupported_copy, redirect=redirected)
    assert b"\x1b]52;" not in redirected.read_bytes()
    assert len(server.requests) == 2, "unsupported copy called the provider"
    print("PASS golden OSC 52 copy")


def check(name, actual, update=False):
    path = GOLDEN / name
    if update:
        path.write_bytes(actual.encode())
        return
    expected = path.read_text(encoding="utf-8")
    if expected != actual:
        diff = difflib.unified_diff(expected.splitlines(keepends=True), actual.splitlines(keepends=True),
                                    fromfile=name, tofile="actual")
        raise RuntimeError("".join(diff) or f"{name} differs")


def main():
    binary = sys.argv[1] if len(sys.argv) > 1 else os.environ.get("AXIO_GOLDEN_BIN", ROOT / "target/release/axio")
    bin_path = Path(binary).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="axio-golden-") as raw_root:
        root = Path(raw_root).resolve()
        for parent in root.parents:
            for name in ("AGENTS.md", "CLAUDE.md"):
                if (parent / name).is_file():
                    raise RuntimeError(f"use a temp directory outside project instructions: {parent / name}")
        work = root / "home/work"
        home = root / "axio-home"
        for path in ("home/work", "tmp", "config", "cache", "data", "state", "axio-home/profiles"):
            (root / path).mkdir(parents=True)
        (home / "AGENTS.md").write_text(FIXTURE["instructions"], encoding="utf-8")
        (home / "profiles/golden.json").write_text(json.dumps(FIXTURE["profile"]), encoding="utf-8")
        scenario = sys.argv[2] if len(sys.argv) > 2 else ""
        with http.server.HTTPServer(("127.0.0.1", 0), Model) as server:
            server.requests = []
            server.replies = FIXTURE["replies"]
            env = {
                "PATH": os.environ.get("PATH", os.defpath),
                "HOME": str(root / "home"),
                "TMPDIR": str(root / "tmp"),
                "XDG_CONFIG_HOME": str(root / "config"),
                "XDG_CACHE_HOME": str(root / "cache"),
                "XDG_DATA_HOME": str(root / "data"),
                "XDG_STATE_HOME": str(root / "state"),
                "AXIO_HOME": str(home),
                "GOLDEN_BASE_URL": f"http://127.0.0.1:{server.server_port}/v1",
                "GOLDEN_API_KEY": "local-test-key",
                "TERM": "xterm-256color",
                "LC_ALL": "C",
            }
            if scenario == "compose":
                return check_compose(bin_path, root, work, env, server)
            if scenario == "copy":
                return check_copy(bin_path, work, env, server)
            output = run_pty(bin_path, work, env, server)
            requests = "".join(f"=== request {number} ===\n{body.decode()}\n"
                               for number, body in enumerate(server.requests, 1))

        # JSON request bodies vary only by fixture paths and the UTC date.
        for path, marker in ((home, "<AXIO_HOME>"), (work, "<WORK>")):
            requests = requests.replace(json.dumps(str(path), ensure_ascii=False)[1:-1], marker)
        requests = re.sub(r"(?<=\\nDate: )\d{4}-\d{2}-\d{2}(?=\\nWorking directory: )", "<DATE>", requests)
        check("requests.txt", requests)
        files = {entry.name: entry.read_bytes().decode() for entry in work.iterdir()}
        check("files.json", json.dumps(files, sort_keys=True, indent=2) + "\n")
        history = (home / "history.jsonl").read_bytes()
        if history != (json.dumps(FIXTURE["prompt"]) + "\n").encode():
            raise RuntimeError(f"unexpected prompt history: {history!r}")

        # Keep ANSI escapes and carriage returns. Replace temporary paths and
        # timing values. The speed field appears only above a timing threshold.
        # The home-relative banner is stable because work is inside HOME.
        # --no-session keeps generated session IDs out of the capture.
        output = output.replace(str(work), "<WORK>")
        output = re.sub(r"(?<= out · )\d+\.\ds(?: · \d+ tok/s)?", "<TIME>", output)
        output = re.sub(r"(?<=first token )\d+\.\ds", "<TIME>", output)
        output = re.sub(r"(\d+ turns? · \d+ out · )\d+s(?=\x1b\[0m)", r"\g<1><TIME>", output)

        # A slow scheduler can insert extra spinner frames (including timer or
        # live-output updates) and change the glyph phase. Keep the initial
        # frame of each draw with its styling, label and clear sequences.
        start = r"\r\x1b\[K\x1b\[36m"
        glyph = "[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏]"
        label = r"\x1b\[0m \x1b\[2m[^\x1b\r\n]*\x1b\[0m"
        frame = rf"{start}{glyph}{label}"
        output = re.sub(rf"({start}){glyph}({label})(?:{frame})*", r"\1<FRAME>\2", output)

        # Encode the string losslessly so ANSI escapes and CRs show up in diffs.
        snapshot = "".join(json.dumps(s, ensure_ascii=False) + "\n"
                           for s in output.splitlines(keepends=True))
        check("terminal.jsonl", snapshot, os.environ.get("GOLDEN_UPDATE") == "1")
        with http.server.HTTPServer(("127.0.0.1", 0), Model) as server:
            server.requests = []
            server.replies = []
            env["GOLDEN_BASE_URL"] = f"http://127.0.0.1:{server.server_port}/v1"
            check_compose(bin_path, root, work, env, server)
            check_copy(bin_path, work, env, server)
    print("PASS golden TUI session")


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError) as error:
        sys.exit(str(error))
