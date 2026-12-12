"""The model asks mid-turn. Check the terminal picker against a loopback provider."""
import http.server
import json
import os
import pty
import queue
import select
import signal
import sys
import threading
import time

import loopback  # noqa: F401  (skips a 35 s reverse lookup on macOS)

BIN, HOME = sys.argv[1:3]
results = queue.Queue()


class Stub(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        last = body["messages"][-1]
        if last["role"] == "tool":
            results.put(last["content"])
            choice = {"delta": {"content": "Recorded answer."}, "finish_reason": "stop"}
        else:
            case = last["content"]
            args = {
                "question": f"Choose a format for {case}?",
                "options": [
                    {"label": "JSON", "description": "Machine-readable"},
                    {"label": "Text", "description": "Human-readable"},
                ],
                "multi_select": case == "multiple",
            }
            choice = {"delta": {"tool_calls": [{
                "index": 0, "id": "question", "function": {
                    "name": "AskUser", "arguments": json.dumps(args),
                },
            }]}, "finish_reason": "tool_calls"}
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()
        self.wfile.write(f'data: {json.dumps({"choices": [choice]})}\n\ndata: [DONE]\n\n'.encode())


with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub) as server:
    threading.Thread(target=server.serve_forever, daemon=True).start()
    env = dict(os.environ, HOME=HOME, AXIO_HOME=os.path.join(HOME, "axio"),
               AXIO_MODEL="stub/test", STUB_BASE_URL=f"http://127.0.0.1:{server.server_port}",
               NO_COLOR="1", TERM="xterm", COLUMNS="100", AXIO_PERMISSION_MODE="default")
    for case, expected in [
        ("single", '["Text"]'),
        ("multiple", '["JSON","Text"]'),
        ("custom", "YAML"),
        ("custom-cancel", "user declined"),
        ("cancel", "user declined"),
    ]:
        pid, fd = pty.fork()
        if pid == 0:
            os.chdir(HOME)
            os.execve(BIN, [BIN, "--no-session", "--no-project-config", "--profile", "standard"], env)
        out = bytearray()

        def wait_for(marker, start=0):
            deadline = time.monotonic() + 4
            while marker.encode() not in out[start:]:
                left = deadline - time.monotonic()
                assert left > 0 and select.select([fd], [], [], left)[0], out.decode(errors="replace")
                chunk = os.read(fd, 65536)
                assert chunk, out.decode(errors="replace")
                out.extend(chunk)

        def press(keys, marker):
            start = len(out)
            os.write(fd, keys)
            wait_for(marker, start)

        try:
            wait_for("› ")
            press(f"{case}\r".encode(), "Human-readable")
            assert f"Choose a format for {case}?" in out.decode(errors="replace")
            assert b"Machine-readable" in out
            if case == "multiple":
                press(b"\r", "[x] JSON")
                press(b"\x1b[B\r", "[x] Text")
                press(b"Done\r", "Recorded answer.")
            elif case.startswith("custom"):
                press(b"Other\r", "Your answer")
                press(b"YAML\r" if case == "custom" else b"\x1b", "Recorded answer.")
            elif case == "cancel":
                press(b"\x1b", "Recorded answer.")
            else:
                press(b"\x1b[B\r", "Recorded answer.")
            result = results.get(timeout=2)
            assert result == expected, (result, expected)
            print(f"PASS AskUser {case}")
        finally:
            os.close(fd)
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
