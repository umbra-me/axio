"""Program status, progress and signed resume records on the terminal."""
import base64
import errno
import hashlib
import http.server
import json
import os
from pathlib import Path
import pty
import re
import select
import subprocess
import sys
import threading
import time

import loopback  # noqa: F401

BIN, HOME = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
TOKEN = "synthetic-resume-fixture-token"
START, END = b"\x1b[?2026h", b"\x1b[?2026l"
OSC = rb"\x1b\](?:9;4;|7501;|7577;)"

def frame(status, progress=b""):
    return START + b"\x1b]7501;state=" + status + b"\x1b\\" + progress + END

def progress(state, value=0):
    return f"\x1b]9;4;{state};{value}\x1b\\".encode()

class Stub(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        prompt = json.dumps(body["messages"][-1])
        if "fixture-failure" in prompt:
            self.send_error(400, "fixture-failure")
            return
        delta = {"choices": [{"delta": {"content": "fixture-answer"}, "finish_reason": "stop"}]}
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        self.wfile.write(f"data: {json.dumps(delta)}\n\ndata: [DONE]\n\n".encode())

def capture(port, terminal="xterm", tty=True, token=True, turns=False):
    env = dict(os.environ, AXIO_HOME=str(HOME / "axio-home"), HOME=str(HOME),
               AXIO_MODEL="stub/test", STUB_BASE_URL=f"http://127.0.0.1:{port}/v1",
               STUB_API_KEY="fixture", TERM=terminal, NO_COLOR="1")
    env.pop("OSC7577_TOKEN", None)
    if token:
        env["OSC7577_TOKEN"] = TOKEN
    master, slave = pty.openpty()
    command = [BIN, "--no-project-config", "--no-import", "--permission-mode", "plan"]
    with subprocess.Popen(command, cwd=HOME, env=env, stdin=slave,
                          stdout=slave if tty else subprocess.PIPE,
                          stderr=subprocess.STDOUT) as child:
        os.close(slave)
        fd = master if tty else child.stdout.fileno()
        output = bytearray()

        def read(deadline):
            if not select.select([fd], [], [], max(0, deadline - time.monotonic()))[0]:
                raise RuntimeError("terminal output timed out")
            try:
                data = os.read(fd, 65536)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                data = b""
            output.extend(data)
            return bool(data)

        def wait_for(marker, start=0):
            deadline = time.monotonic() + 8
            while output.find(marker, start) < 0:
                if not read(deadline):
                    raise RuntimeError(f"terminal closed before {marker!r}")
            return output.index(marker, start) + len(marker)

        try:
            ready = b"\r\x1b[2C"
            offset = wait_for(ready)
            if turns and tty and terminal != "dumb":
                os.write(master, b"! test -z \"${OSC7577_TOKEN+x}\" && echo fixture-env-clean\r")
                # The prompt can redraw during startup before the shell command completes.
                offset = wait_for(ready, wait_for(b"\r\nfixture-env-clean\r\n", offset))
            if turns:
                os.write(master, b"fixture-success\r")
                offset = wait_for(ready, wait_for(b"fixture-answer", offset))
                os.write(master, b"fixture-failure\r")
                offset = wait_for(ready, wait_for(b"axio: ", offset))
                if tty and terminal != "dumb":
                    os.write(master, b"/new\r")
                    wait_for(ready, wait_for(b"new session", offset))
            os.write(master, b"\x03\x03")
            deadline = time.monotonic() + 8
            while read(deadline):
                pass
            assert child.wait(timeout=2) == 0, "Axio did not exit cleanly"
            return bytes(output), child.pid
        finally:
            os.close(master)
            if child.poll() is None:
                child.kill()

def reports(output, pid):
    bodies = re.findall(rb"\x1b\]7577;(.*?)\x1b\\", output)
    if len(bodies) != 3 or TOKEN.encode() in output:
        return False
    for body in bodies:
        payload, mac = body.split(b":mac=")
        if not payload.startswith(f"pid={pid}:time=".encode()):
            return False
        if hashlib.sha256(payload + b":" + TOKEN.encode()).hexdigest().encode() != mac:
            return False
        if START + b"\x1b]7577;" + body + b"\x1b\\" + END not in output:
            return False
    paths = []
    for body in bodies[:-1]:
        argv, cwd = body.split(b":argv=")[1].split(b":cwd=")
        argv = [base64.b64decode(item).decode() for item in argv.split(b",")]
        if (argv[0] != str(BIN) or argv[1] != "--session"
                or not Path(argv[2]).is_file() or argv[3] != "--profile"
                or argv[5:] != ["--permission-mode", "plan", "--no-project-config", "--no-import"]
                or base64.b64decode(cwd.split(b":")[0]).decode() != str(HOME)):
            return False
        paths.append(argv[2])
    return paths[0] != paths[1] and b":clear=1:" in bodies[-1]

def main():
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            port = server.server_port
            out, pid = capture(port, turns=True)
            no_token, _ = capture(port, token=False)
            dumb, _ = capture(port, terminal="dumb", turns=True)
            pipe, _ = capture(port, tty=False, turns=True)
        finally:
            server.shutdown()
    checks = [
        ("starts idle and wraps the busy, done and failure reports in synchronized frames",
         all(item in out for item in (
             frame(b"idle:app=axio"), frame(b"working:app=axio", progress(3)),
             frame(b"done:app=axio", progress(0)), frame(b"error:app=axio", progress(2, 100)),
         ))),
        ("Ctrl-C clears progress and program status", frame(b"clear", progress(0)) in out),
        ("signed resume follows the saved session and clears on exit", reports(out, pid)),
        ("child commands do not inherit the resume token", b"\r\nfixture-env-clean\r\n" in out),
        ("no token disables resume only", b"\x1b]7577;" not in no_token and frame(b"idle:app=axio") in no_token),
        ("reports are silent on dumb terminals and redirected stdout", not re.search(OSC, dumb + pipe)),
    ]
    for name, passed in checks:
        print(("PASS " if passed else "FAIL ") + name)

if __name__ == "__main__":
    main()
