"""Foreground, background and blocked-turn notifications against a local provider."""
import errno
import http.server
import json
import os
from pathlib import Path
import pty
import select
import subprocess
import sys
import threading
import time

import loopback  # noqa: F401

BIN, HOME = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
FOCUS_IN, FOCUS_OUT = b"\x1b[I", b"\x1b[O"
ENABLE, DISABLE = b"\x1b[?1004h", b"\x1b[?1004l"
BELL = b"\x07"
DONE = b"\x1b]777;notify;Axio;Turn finished\x1b\\"
WAIT = b"\x1b]777;notify;Axio;Waiting for permission\x1b\\"

class Stub(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        messages = json.loads(self.rfile.read(int(self.headers["Content-Length"])))["messages"]
        if messages[-1]["role"] == "user" and "fixture-permission" in json.dumps(messages[-1]):
            delta = {"tool_calls": [{"index": 0, "id": "test", "function": {
                "name": "Bash", "arguments": json.dumps({"command": "echo fixture-tool"}),
            }}]}
            reason = "tool_calls"
        else:
            delta, reason = {"content": "fixture-answer"}, "stop"
        chunk = {"choices": [{"delta": delta, "finish_reason": reason}]}
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        self.wfile.write(f"data: {json.dumps(chunk)}\n\ndata: [DONE]\n\n".encode())

def capture(port, mode=None, terminal="xterm", tty=True, full=False):
    axio_home = HOME / "axio-home"
    axio_home.mkdir(exist_ok=True)
    (axio_home / "settings.json").write_text(json.dumps({} if mode is None else {"notify": mode}))
    env = dict(os.environ, AXIO_HOME=str(axio_home), HOME=str(HOME), AXIO_MODEL="stub/test",
               STUB_BASE_URL=f"http://127.0.0.1:{port}/v1", STUB_API_KEY="fixture",
               TERM=terminal, NO_COLOR="1", AXIO_PERMISSION_MODE="default")
    env.pop("OSC7577_TOKEN", None)
    master, slave = pty.openpty()
    with subprocess.Popen([BIN, "--no-session", "--no-project-config"], cwd=HOME, env=env,
                          stdin=slave, stdout=slave if tty else subprocess.PIPE,
                          stderr=subprocess.STDOUT) as child:
        os.close(slave)
        fd = master if tty else child.stdout.fileno()
        out = bytearray()

        def read(deadline):
            if not select.select([fd], [], [], max(0, deadline - time.monotonic()))[0]:
                raise RuntimeError("terminal output timed out")
            try:
                data = os.read(fd, 65536)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                data = b""
            out.extend(data)
            return bool(data)

        def wait_for(marker, start=0):
            deadline = time.monotonic() + 8
            while out.find(marker, start) < 0:
                if not read(deadline):
                    raise RuntimeError(f"terminal closed before {marker!r}")
            return out.index(marker, start) + len(marker)

        def turn(keys, start):
            os.write(master, keys)
            return wait_for(ready, wait_for(b"fixture-answer", start))

        try:
            ready = b"\r\x1b[2C"
            start = wait_for(ready)
            first = turn(FOCUS_OUT + b"fixture-background\r", start)
            if full:
                focused = turn(FOCUS_IN + b"fixture-foreground\r", first)
                os.write(master, FOCUS_OUT + b"fixture-permission\r")
                waiting = wait_for(b"Run \x60echo fixture-tool\x60?", focused)
                os.write(master, b"\r")
                answered = wait_for(ready, wait_for(b"fixture-answer", waiting))
                os.write(master, b"/notify bell\r")
                switched = wait_for(ready, answered)
                turn(b"fixture-bell\r", switched)
            os.write(master, b"\x04")
            deadline = time.monotonic() + 8
            while read(deadline):
                pass
            assert child.wait(timeout=2) == 0, "Axio did not exit cleanly"
            if full:
                return bytes(out), (first, focused, waiting, answered, switched)
            return bytes(out)
        finally:
            os.close(master)
            if child.poll() is None:
                child.kill()

def main():
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            port = server.server_port
            out, (first, focused, waiting, answered, switched) = capture(port, "osc", full=True)
            off = capture(port)
            dumb = capture(port, "bell", terminal="dumb")
            pipe = capture(port, "osc", tty=False)
        finally:
            server.shutdown()
    checks = [
        ("focus reporting enabled and restored for notifications", ENABLE in out and DISABLE in out),
        ("only the unfocused completed turn sends OSC", out[:first].count(DONE) == 1 and DONE not in out[first:focused]),
        ("the permission notification arrives before the reply", out[focused:waiting].count(WAIT) == 1
         and out[waiting:answered].count(DONE) == 1),
        ("/notify bell changes the next notification", out[switched:].count(BELL) == 1 and DONE not in out[switched:]),
        ("default off, TERM=dumb and redirected stdout are silent",
         all(seq not in off + dumb + pipe for seq in (ENABLE, DISABLE, BELL, DONE, WAIT))),
    ]
    for name, passed in checks:
        print(("PASS " if passed else "FAIL ") + name)

if __name__ == "__main__":
    main()
