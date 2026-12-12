"""@ then Tab, when the path cannot complete, opens a picker over the whole
tree ranked by fuzzy match; the pick becomes the mention the model gets.
Prints how long the picker took to open on a 20,000-file tree."""
import http.server, json, os, pty, select, sys, threading, time
import loopback  # noqa: F401  (skips a 35 s reverse lookup on macOS)
BIN, HOME = sys.argv[1], os.path.abspath(sys.argv[2])
work = os.path.join(HOME, 'w')
os.makedirs(os.path.join(work, 'deep/nested'))
os.makedirs(os.path.join(work, 'node_modules/x'))
open(os.path.join(work, 'deep/nested/widget_parser.rs'), 'w').write('fn parse_widgets() {}\n')
open(os.path.join(work, 'node_modules/x/widget_parser.js'), 'w').write('')
for d in range(200):
    gen = os.path.join(work, f'gen/pkg{d}')
    os.makedirs(gen)
    for f in range(100):
        open(os.path.join(gen, f'file_{f}.txt'), 'w').close()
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
env = dict(os.environ, AXIO_HOME=HOME, HOME=HOME, AXIO_MODEL='stub/test', STUB_BASE_URL=f'http://127.0.0.1:{srv.server_port}', NO_COLOR='1', TERM='xterm')
pid, fd = pty.fork()
if pid == 0: os.chdir(work); os.execve(BIN, [BIN, '--no-session', '--trust'], env)
out = b''
def pump(t, until=None):
    global out
    end = time.time() + t
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.01)
        if r:
            try: out += os.read(fd, 65536)
            except OSError: return
        if until and until in out: return
ok = lambda name, v: print(('PASS ' if v else 'FAIL ') + name)
def opened(keys):
    global out
    out = b''
    os.write(fd, keys)
    start = time.time()
    pump(5, b'Enter choose')
    return (time.time() - start) * 1000
pump(1)
os.write(fd, b'see @wpars'); pump(0.3)
first = opened(b'\t')
pump(0.3)
s = out.decode(errors='replace')
ok('the picker lists the nested file', 'deep/nested/widget_parser.rs' in s)
ok('it skips node_modules', 'node_modules' not in s)
os.write(fd, b'\r'); pump(0.5)
ok('Enter puts the mention in the prompt', 'see @deep/nested/widget_parser.rs' in out.decode(errors='replace'))
os.write(fd, b'\r'); pump(2)
sent = json.dumps(seen[-1]['messages'][-1]) if seen else ''
ok('the model got the picked file', 'parse_widgets' in sent)
os.write(fd, b'@zzqq'); pump(0.3)
again = opened(b'\t')
pump(0.3)
ok('a query nothing matches says so', 'nothing matches' in out.decode(errors='replace'))
out = b''
os.write(fd, b'\x1b'); pump(0.5)
ok('Esc keeps what was typed', '@zzqq' in out.decode(errors='replace'))
cached = opened(b'\t')
os.write(fd, b'\x1b'); pump(0.3)
print(f'picker opened in {first:.0f} ms walking 20,002 files, {again:.0f} ms walking again after a prompt, {cached:.0f} ms from the kept list')
ok('the picker opens within 2 s on 20,000 files', max(first, again, cached) < 2000)
os.write(fd, b'\x15\x04'); pump(0.5)
