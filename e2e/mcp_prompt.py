"""The prompt is ready before a slow MCP server answers, and the first
request still carries that server's tools.

The stub sleeps on initialize on purpose, so the prompt can be seen to
arrive first. scripts/test-sleep-baseline.json counts that sleep.
"""
import json
import os
import sys
import threading
import time

from terminal import launch

import loopback  # noqa: F401  (skips a 35 s reverse lookup on macOS)


def mcp_main():
    mark = os.environ["AXIO_E2E_MCP_MARK"]
    out = sys.stdout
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
        method = msg.get("method") or ""
        if method == "initialize":
            time.sleep(2)
            with open(mark, "w", encoding="utf-8") as f:
                f.write("done")
            result = {
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "slow"},
                "instructions": "SLOW-RULES",
            }
        elif method == "tools/list":
            result = {
                "tools": [{
                    "name": "echo",
                    "description": "Echo the text.",
                    "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}},
                }]
            }
        else:
            continue
        out.write(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}) + "\n")
        out.flush()


def check(name, ok):
    print(("PASS " if ok else "FAIL ") + name, flush=True)
    return ok


def main():
    import http.server

    bin_path, home = sys.argv[1], os.path.abspath(sys.argv[2])
    work = os.path.join(home, "work")
    os.makedirs(work, exist_ok=True)
    mark = os.path.join(home, "init_done")
    script = os.path.abspath(__file__)
    mcp = {
        "mcpServers": {
            "slow": {
                "command": sys.executable,
                "args": [script],
                "env": {"AXIO_E2E_MCP": "1", "AXIO_E2E_MCP_MARK": mark},
            }
        }
    }
    with open(os.path.join(home, "mcp.json"), "w", encoding="utf-8") as f:
        json.dump(mcp, f)

    requests = []

    class Stub(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.0"

        def log_message(self, *_args):
            pass

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["content-length"])))
            requests.append(body)
            self.send_response(200)
            self.send_header("content-type", "text/event-stream")
            self.end_headers()
            chunk = {"choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]}
            self.wfile.write(f"data: {json.dumps(chunk)}\n\ndata: [DONE]\n\n".encode())

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    env = dict(
        os.environ,
        AXIO_HOME=home,
        AXIO_MODEL="stub/test",
        STUB_BASE_URL=f"http://127.0.0.1:{server.server_port}",
        NO_COLOR="1",
        TERM="xterm",
        COLUMNS="100",
    )
    # The MCP stub must not inherit the test's marker path by accident.
    env.pop("AXIO_E2E_MCP", None)
    term = launch(bin_path, ["--no-session", "--no-project-config"], env, cwd=work, columns=100)

    out = b""
    ready = "›".encode() if os.name == "nt" else b"\r\x1b[2C"
    ready_at = None
    deadline = time.monotonic() + 20

    def pump(until):
        nonlocal out
        while time.monotonic() < until:
            remaining = until - time.monotonic()
            if remaining <= 0:
                return
            if not term.ready(min(0.05, remaining)):
                continue
            try:
                chunk = term.read(65536)
            except OSError:
                return
            if not chunk:
                return
            out += chunk

    while ready_at is None and time.monotonic() < deadline:
        pump(time.monotonic() + 0.05)
        if ready in out:
            ready_at = time.monotonic()
    prompt_first = ready_at is not None and not os.path.exists(mark)
    check("prompt is ready before the MCP server answers", prompt_first)
    if ready_at is None:
        print("no prompt; last output", out[-400:], file=sys.stderr)
        return

    term.send(b"hi\r")
    request_deadline = time.monotonic() + 15
    while not requests and time.monotonic() < request_deadline:
        pump(time.monotonic() + 0.05)
    if requests:
        system = requests[0]["messages"][0]["content"]
        check("the first request lists the MCP tool", "mcp__slow__echo" in system)
    else:
        check("the first request lists the MCP tool", False)
        print("no model request; last output", out[-400:], file=sys.stderr)
    shown = out.decode("utf-8", "replace")
    check(
        "a connecting notice is shown while the server is still starting",
        "connecting MCP servers" in shown,
    )

    try:
        term.send(b"\x04")
    except OSError:
        pass
    pump(time.monotonic() + 0.3)
    term.close()
    server.shutdown()


if __name__ == "__main__":
    if os.environ.get("AXIO_E2E_MCP") == "1":
        mcp_main()
    else:
        main()
