"""Sub-agent progress, ordered completion, and cancellation in the terminal."""
import http.server, json, os, pty, re, select, subprocess, sys, threading, time
import loopback  # noqa: F401  (skips a 35 s reverse lookup on macOS)
BIN, HOME = sys.argv[1], sys.argv[2]
# A private copy, so the pgrep for leftover sub-agents below sees only this
# script's, even when other checks run at the same time.
import shutil
os.makedirs(HOME + '/bin', exist_ok=True)
BIN = shutil.copy2(BIN, HOME + '/bin/axio')
mode = {'slow': 1.0}
started_tasks = []

def sse(delta, fin):
    return ''.join(f'data: {json.dumps(c)}\n\n' for c in [{'choices': [{'delta': delta}]}, {'choices': [{'delta': {}, 'finish_reason': fin}]}]) + 'data: [DONE]\n\n'

class Stub(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.0'
    def log_message(self, *a): pass
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['content-length'])))
        child = body['messages'][0]['content'].startswith('You are a sub-agent')
        if child:
            n = sum(1 for m in body['messages'] if m['role'] == 'assistant')
            if n == 0:
                started_tasks.append(next(m['content'] for m in body['messages'] if m['role'] == 'user'))
                out = sse({'tool_calls': [{'index': 0, 'id': 'g', 'function': {'name': 'Glob', 'arguments': json.dumps({'pattern': '*.txt'})}}]}, 'tool_calls')
            else:
                time.sleep(mode['slow'])
                out = sse({'content': 'child answer'}, 'stop')
        elif any(m['role'] == 'tool' for m in body['messages']):
            out = sse({'content': 'all done'}, 'stop')
        else:
            calls = [{'index': i, 'id': f'c{i}', 'function': {'name': 'Agent', 'arguments': json.dumps(
                {'description': f'look {w}', 'prompt': f'find {w}', 'subagent_type': 'explore'})}} for i, w in enumerate('AB')]
            out = sse({'tool_calls': calls}, 'tool_calls')
        self.send_response(200); self.send_header('content-type', 'text/event-stream'); self.end_headers()
        try: self.wfile.write(out.encode())
        except OSError: pass

srv = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Stub)
threading.Thread(target=srv.serve_forever, daemon=True).start()
os.makedirs(HOME + '/proj', exist_ok=True)
open(HOME + '/auth.json', 'w').write(json.dumps({'stub': {'baseUrl': f'http://127.0.0.1:{srv.server_port}/v1', 'apiKey': 'k'}}))
env = dict(os.environ, AXIO_HOME=HOME, AXIO_MODEL='stub/m', TERM='xterm', COLUMNS='120')
env.pop('NO_COLOR', None)
results = {}

def session(keys_after_spin):
    pid, fd = pty.fork()
    if pid == 0:
        os.chdir(HOME + '/proj'); os.execve(BIN, [BIN, '--no-session'], env)
    out = b''
    def until(text, t=8.0):
        nonlocal out
        end = time.time() + t
        while time.time() < end:
            if text.encode() in out: return True
            r, _, _ = select.select([fd], [], [], 0.05)
            if r:
                try: out += os.read(fd, 65536)
                except OSError: return text.encode() in out
        return text.encode() in out
    until('› ')
    os.write(fd, b'go\r')
    spun = until('explore · look A: Glob', 6)
    t0 = time.time()
    if keys_after_spin:
        os.write(fd, keys_after_spin)
    back = until('all done', 10) if not keys_after_spin else until('stopped', 6)
    took = time.time() - t0
    until('› ', 4)
    kids = subprocess.run(['pgrep', '-f', f'{BIN} agent --attached'], capture_output=True, text=True).stdout.split()
    os.write(fd, b'\x04')
    time.sleep(0.5)
    try: os.kill(pid, 9)
    except OSError: pass
    return spun, back, took, kids, out.decode(errors='replace')

spun, done, took, kids, screen = session(None)
plain = re.sub(r'\x1b\[[0-?]*[ -/]*[@-~]', '', screen)
markers = ['explore · look A: Glob', '✓ explore · look A',
           'explore · look B: Glob', '✓ explore · look B']
positions = [plain.find(marker) for marker in markers]
results['each agent shows progress and finishes in call order'] = spun and 0 <= positions[0] < positions[1] < positions[2] < positions[3]
results['both finish and the main agent answers'] = done and 'all done' in screen
mode['slow'] = 30
before = len(started_tasks)
spun, stopped, took, kids, screen = session(b'\x1b')
results['Esc stops the active agent and turn within 3s'] = spun and stopped and took < 3
new_tasks = started_tasks[before:]
results['Esc leaves the next agent unstarted'] = len(new_tasks) == 1 and 'find A' in new_tasks[0]
results['no sub-agent processes left'] = kids == []
for k, v in results.items():
    print(('PASS ' if v else 'FAIL ') + k)
if not all(results.values()):
    print(repr(screen[-1500:]))
