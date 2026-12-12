"""`!command` runs in the shell without the model; its output goes with the next message."""
import http.server, json, os, sys, threading, time
from terminal import displayed, launch
import loopback  # noqa: F401  (skips a 35 s reverse lookup on macOS)
BIN, HOME = sys.argv[1], os.path.abspath(sys.argv[2])
bodies = []
class Stub(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.0'
    def log_message(self, *a): pass
    def do_POST(self):
        bodies.append(self.rfile.read(int(self.headers['content-length'])).decode())
        self.send_response(200); self.send_header('content-type', 'text/event-stream'); self.end_headers()
        self.wfile.write(f'data: {json.dumps({"choices": [{"delta": {"content": "seen"}, "finish_reason": "stop"}]})}\n\n'.encode())
        self.wfile.write(b'data: [DONE]\n\n')
srv = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Stub)
threading.Thread(target=srv.serve_forever, daemon=True).start()
env = dict(os.environ, AXIO_HOME=HOME, AXIO_MODEL='stub/test', STUB_BASE_URL=f'http://127.0.0.1:{srv.server_port}', NO_COLOR='1', TERM='xterm')
term = launch(BIN, ['--no-session'], env, cwd=HOME)
out = b''
def pump(t):
    global out
    end = time.time() + t
    while time.time() < end:
        if term.ready(0.05):
            try: out += term.read(65536)
            except OSError: return
ok = lambda name, v: print(('PASS ' if v else 'FAIL ') + name)
pump(1)
term.send(b'!'); pump(0.4)
ok('! shows the shell hint', 'shell mode' in out.decode(errors='replace'))
term.send(b"printf 'one\\ntwo\\n'\r"); pump(1)
s = displayed(out).decode(errors='replace')
ok('! prints the output', 'one\r\ntwo' in s)
ok('! never asks the model', bodies == [] and 'thinking' not in s)
term.send(b'!\r'); pump(0.5)
ok('a lone ! sends nothing', bodies == [])
mark = len(out); term.send(b'!exit 4\r'); pump(1)
ok('! says a failing exit code', 'exit code 4' in out[mark:].decode(errors='replace'))
mark = len(out); started = time.time(); term.send(b'!sleep 30\r'); pump(0.5); term.send(b'\x1b'); pump(1.5)
ok('Esc stops a ! command', 'stopped' in out[mark:].decode(errors='replace') and time.time() - started < 5)
term.send(b'hello\r'); pump(2)
first = bodies[0] if bodies else ''
ok('the output goes with the next message', '$ printf' in first and 'one\\ntwo' in first and '$ exit 4' in first and 'hello' in first)
term.send(b'again\r'); pump(2)
ok('and only with that one', len(bodies) == 2 and bodies[1].count('Before this message') == first.count('Before this message') == 3)
term.send(b'\x04'); pump(0.5)
