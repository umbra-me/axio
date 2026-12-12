"""A saved session, then -c shows where it left off."""
import http.server, json, os, sys, threading, time
from terminal import launch
import loopback  # noqa: F401  (skips a 35 s reverse lookup on macOS)
BIN, HOME = sys.argv[1], os.path.abspath(sys.argv[2])
work = os.path.join(HOME, 'w'); os.makedirs(work)
class Stub(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.0'
    def log_message(self, *a): pass
    def do_POST(self):
        self.rfile.read(int(self.headers['content-length']))
        self.send_response(200); self.send_header('content-type', 'text/event-stream'); self.end_headers()
        body = json.dumps({"choices": [{"delta": {"content": "Line one.\nThe fix is in parser.rs."}, "finish_reason": "stop"}]})
        self.wfile.write(f'data: {body}\n\ndata: [DONE]\n\n'.encode())
srv = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Stub)
threading.Thread(target=srv.serve_forever, daemon=True).start()
env = dict(os.environ, AXIO_HOME=HOME, AXIO_MODEL='stub/test', STUB_BASE_URL=f'http://127.0.0.1:{srv.server_port}', NO_COLOR='1', TERM='xterm')
def run(args, keys):
    term = launch(BIN, ['--trust'] + args, env, cwd=work)
    out = b''
    def pump(t):
        nonlocal out
        end = time.time() + t
        while time.time() < end:
            if term.ready(0.05):
                try: out += term.read(65536)
                except OSError: return
    pump(1)
    for k in keys: term.send(k); pump(1.5)
    return out.decode(errors='replace')
run([], [b'where is the parser bug?\r', b'\x04'])
s = run(['-c'], [b'\x04'])
ok = lambda name, v: print(('PASS ' if v else 'FAIL ') + name)
ok('resume recap', 'resumed 2 messages' in s and '› where is the parser bug?' in s and 'The fix is in parser.rs.' in s)
