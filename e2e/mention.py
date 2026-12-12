"""@notes<Tab> completes, and the file's text reaches the model."""
import http.server, json, os, sys, threading, time
from terminal import launch
import loopback  # noqa: F401  (skips a 35 s reverse lookup on macOS)
BIN, HOME = sys.argv[1], os.path.abspath(sys.argv[2])
work = os.path.join(HOME, 'w'); os.makedirs(work)
open(os.path.join(work, 'notes.md'), 'w').write('remember the milk\n')
open(os.path.join(work, 'pic.png'), 'wb').write(b'\x89PNG')
seen = []
class Stub(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.0'
    def log_message(self, *a): pass
    def do_POST(self):
        seen.append(json.loads(self.rfile.read(int(self.headers['content-length']))))
        self.send_response(200); self.send_header('content-type', 'text/event-stream'); self.end_headers()
        self.wfile.write(f'data: {json.dumps({"choices": [{"delta": {"content": "noted"}, "finish_reason": "stop"}]})}\n\ndata: [DONE]\n\n'.encode())
srv = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Stub)
threading.Thread(target=srv.serve_forever, daemon=True).start()
env = dict(os.environ, AXIO_HOME=HOME, AXIO_MODEL='stub/test', STUB_BASE_URL=f'http://127.0.0.1:{srv.server_port}', NO_COLOR='1', TERM='xterm')
term = launch(BIN, ['--no-session', '--trust'], env, cwd=work)
out = b''
def pump(t):
    global out
    end = time.time() + t
    while time.time() < end:
        if term.ready(0.05):
            try: out += term.read(65536)
            except OSError: return
ok = lambda name, v: print(('PASS ' if v else 'FAIL ') + name)
pump(1); term.send(b'summarize @no\t'); pump(0.3); term.send(b'\r'); pump(2)
s = out.decode(errors='replace')
ok('tab completed the mention', 'summarize @notes.md' in s)
ok('user told it was attached', 'attached notes.md · 1 line' in s)
sent = json.dumps(seen[-1]['messages'][-1]) if seen else ''
ok('model got the file', '<file path=\\"notes.md\\">\\nremember the milk' in sent)
term.send(b'look @pic.png\r'); pump(2)
sent = json.dumps(seen[-1]['messages'][-1]) if seen else ''
ok('image sent as a data URL', 'data:image/png;base64,iVBORw==' in sent)
term.send(b'\x04'); pump(0.5)
