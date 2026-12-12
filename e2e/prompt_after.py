"""An initial prompt carries startup context and leaves a usable next prompt."""
import http.server
import json
import os
from pathlib import Path
import pty
import select
import sys
import threading
import time

import loopback  # noqa: F401

BIN, HOME = sys.argv[1], os.path.abspath(sys.argv[2])
project = Path(HOME, "project")
project.mkdir(parents=True)
instruction = "Load the lighthouse checklist before touching files."
(project / "AGENTS.md").write_text(instruction + "\n", encoding="utf-8")
skill = Path(HOME, "skills", "lighthouse", "SKILL.md")
skill.parent.mkdir(parents=True)
skill_description = "Use the lighthouse checklist for this workspace."
skill.write_text(
    f"---\nname: lighthouse\ndescription: {skill_description}\n---\nLighthouse skill.\n",
    encoding="utf-8",
)
requests = []


class Stub(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.0"

    def log_message(self, *_a):
        pass

    def do_POST(self):
        requests.append(json.loads(self.rfile.read(int(self.headers["content-length"]))))
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()
        body = (
            'data: {"choices":[{"delta":{"content":"fine"},"finish_reason":"stop"}]}\n\n'
            "data: [DONE]\n\n"
        )
        self.wfile.write(body.encode())


srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub)
threading.Thread(target=srv.serve_forever, daemon=True).start()
env = dict(
    os.environ,
    HOME=HOME,
    AXIO_HOME=HOME,
    AXIO_MODEL="stub/test",
    STUB_BASE_URL=f"http://127.0.0.1:{srv.server_port}",
    NO_COLOR="1",
    TERM="xterm",
)
pid, fd = pty.fork()
if pid == 0:
    os.chdir(project)
    os.execve(BIN, [BIN, "--no-session", "hi"], env)
out = b""
end = time.time() + 8
while time.time() < end and b"fine" not in out:
    if select.select([fd], [], [], 0.05)[0]:
        try:
            out += os.read(fd, 65536)
        except OSError:
            break
# Give the following prompt a moment to be drawn.
end = time.time() + 2
while time.time() < end:
    if select.select([fd], [], [], 0.05)[0]:
        try:
            out += os.read(fd, 65536)
        except OSError:
            break
os.write(fd, b"\x04")
text = out.decode(errors="replace")
reply = text.find("fine")
prompt = text.find("\r\x1b[2C", reply if reply >= 0 else 0)
print(("PASS " if reply >= 0 and prompt > reply else "FAIL ") + "prompt after axio hi")

messages = requests[0]["messages"] if requests else []
system = "\n".join(msg["content"] for msg in messages if msg["role"] == "system")
checks = {
    "first request sends the initial prompt": [m["content"] for m in messages if m["role"] == "user"] == ["hi"],
    "first request includes AGENTS.md": instruction in system,
    "first request includes skills": skill_description in system,
}
for name, passed in checks.items():
    print(("PASS " if passed else "FAIL ") + name)
sys.exit(0 if reply >= 0 and prompt > reply and all(checks.values()) else 1)
