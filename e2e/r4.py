"""Numbered Edit diff, Ctrl-R search and the exit summary, in a pty."""
import http.server, json, os, re, sys, threading, time
from terminal import launch
import loopback  # noqa: F401  (skips a 35 s reverse lookup on macOS)
BIN, HOME = sys.argv[1], os.path.abspath(sys.argv[2])
work = os.path.join(HOME, 'w'); os.makedirs(work)
src = os.path.join(work, 'a.py')
open(src, 'w').write('def f():\n    x = 1\n    return x\n')
n = [0]
class Stub(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.0'
    def log_message(self, *a): pass
    def do_POST(self):
        self.rfile.read(int(self.headers['content-length']))
        self.send_response(200); self.send_header('content-type', 'text/event-stream'); self.end_headers()
        n[0] += 1
        def ev(d): self.wfile.write(f'data: {json.dumps(d)}\n\n'.encode()); self.wfile.flush()
        if n[0] == 1:
            args = json.dumps({'file_path': src, 'old_string': 'x = 1', 'new_string': 'x = 2'})
            ev({'choices': [{'delta': {'tool_calls': [{'index': 0, 'id': 'c1', 'function': {'name': 'Edit', 'arguments': args}}]}, 'finish_reason': 'tool_calls'}]})
        else:
            ev({'choices': [{'delta': {'content': 'done'}, 'finish_reason': 'stop'}]})
        ev({'choices': [], 'usage': {'prompt_tokens': 10, 'completion_tokens': 7}})
        self.wfile.write(b'data: [DONE]\n\n')
srv = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Stub)
threading.Thread(target=srv.serve_forever, daemon=True).start()
os.makedirs(os.path.join(HOME, 'agent'), exist_ok=True)
env = dict(os.environ, AXIO_HOME=HOME, AXIO_MODEL='stub/test', STUB_BASE_URL=f'http://127.0.0.1:{srv.server_port}', NO_COLOR='1', TERM='xterm')
term = launch(BIN, ['--trust'], env, cwd=work)
out = b''
def pump(t):
    global out
    end = time.time() + t
    while time.time() < end:
        if term.ready(0.05):
            try: out += term.read(65536)
            except OSError: return
ok = lambda name, v: print(('PASS ' if v else 'FAIL ') + name)
pump(1); term.send(b'bump x\r'); pump(3)
s = out.decode(errors='replace')
ok('numbered diff with context', all(t in s for t in ['1   def f():', '2 -     x = 1', '2 +     x = 2', '3       return x']))
mark = len(out)
term.send(b'\x12bu'); pump(0.5)
ok('ctrl-r finds the prompt', 'search history: bu  › bump x' in out[mark:].decode(errors='replace'))
term.send(b'\x1b'); pump(0.5)
term.send(b'\x04'); pump(1)
s = out.decode(errors='replace')
ok('exit summary', re.search(r'1 turn · 14 out · \d+s · `axio -c` continues this session', s) is not None)
