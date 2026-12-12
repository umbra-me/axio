"""Two saved sessions; axio -r lists both newest first and continues the chosen one."""
import http.server, json, os, re, sys, threading, time
from terminal import displayed, launch
import loopback  # noqa: F401  (skips a 35 s reverse lookup on macOS)
BIN, HOME = sys.argv[1], os.path.abspath(sys.argv[2])
work = os.path.join(HOME, 'w'); os.makedirs(work)
class Stub(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.0'
    def log_message(self, *a): pass
    def do_POST(self):
        self.rfile.read(int(self.headers['content-length']))
        self.send_response(200); self.send_header('content-type', 'text/event-stream'); self.end_headers()
        self.wfile.write(f'data: {json.dumps({"choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]})}\n\ndata: [DONE]\n\n'.encode())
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
    for k in keys: term.send(k); pump(1.2)
    return displayed(out).decode(errors='replace')
run([], [b'the older task\r', b'\x04'])
time.sleep(1.1)
run([], [b'the newer task\r', b'\x04'])
s = run(['-r'], [b'2\r', b'\x04'])
ok = lambda name, v: print(('PASS ' if v else 'FAIL ') + name)
# ConPTY can move to column two instead of writing the left padding.
listing = s.split('Continue which?')[0]
rows = re.findall(r'(?<!\d)([12])\s+[^\r\n]*?(the (?:newer|older) task)', listing)
ordered = rows == [('1', 'the newer task'), ('2', 'the older task')]
ok('lists newest first', ordered)
if not ordered:
    print('session list:', repr(listing[-320:]))
ok('continues the chosen session', '› the older task' in s.split('Continue which?')[1])
