"""A SessionStart message does not leave the prompt hidden."""
import http.server
import json
import os
import pty
import select
import sys
import threading
import time

import loopback  # noqa: F401

BIN, HOME = sys.argv[1], os.path.abspath(sys.argv[2])
os.makedirs(HOME, exist_ok=True)
json.dump(
    {
        "hooks": {
            "SessionStart": [
                {
                    "hooks": [
                        {
                            "type": "command",
                            "command": 'printf %s \'{"systemMessage":"hook-says-hello"}\'',
                        }
                    ]
                }
            ]
        }
    },
    open(os.path.join(HOME, "settings.json"), "w"),
)


class Stub(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.0"

    def log_message(self, *_a):
        pass

    def do_POST(self):
        self.rfile.read(int(self.headers.get("content-length", "0") or "0"))
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()
        self.wfile.write(b"data: [DONE]\n\n")


srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub)
threading.Thread(target=srv.serve_forever, daemon=True).start()
env = dict(
    os.environ,
    AXIO_HOME=HOME,
    AXIO_MODEL="stub/test",
    STUB_BASE_URL=f"http://127.0.0.1:{srv.server_port}",
    NO_COLOR="1",
    TERM="xterm",
)
pid, fd = pty.fork()
if pid == 0:
    os.chdir(HOME)
    os.execve(BIN, [BIN], env)
out = b""
end = time.time() + 8
while time.time() < end and b"hook-says-hello" not in out:
    if select.select([fd], [], [], 0.05)[0]:
        try:
            out += os.read(fd, 65536)
        except OSError:
            break
end = time.time() + 2
while time.time() < end:
    if select.select([fd], [], [], 0.05)[0]:
        try:
            out += os.read(fd, 65536)
        except OSError:
            break
os.write(fd, b"\x04")
text = out.decode(errors="replace")
note = text.find("hook-says-hello")
prompt = text.find("\r\x1b[2C", note if note >= 0 else 0)
print(("PASS " if note >= 0 and prompt > note else "FAIL ") + "prompt after a SessionStart message")
