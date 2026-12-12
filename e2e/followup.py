"""Alt+Enter during a turn queues a follow-up: it runs as its own turn once the
turn ends, in order; Esc stops the turn and keeps the queue under the prompt."""
import http.server, json, os, pty, select, sys, threading, time
import loopback  # noqa: F401  (skips a 35 s reverse lookup on macOS)
BIN, HOME = sys.argv[1], os.path.abspath(sys.argv[2])
asked = []  # the last message of each request, in order
# A slow reply streams until the test opens the gate, or the client hangs up.
gate = threading.Event()
class Stub(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.0'
    def log_message(self, *a): pass
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['content-length'])))
        last = json.dumps(body['messages'][-1])
        asked.append(last)
        self.send_response(200); self.send_header('content-type', 'text/event-stream'); self.end_headers()
        def ev(d): self.wfile.write(f'data: {json.dumps(d)}\n\n'.encode()); self.wfile.flush()
        try:
            # The prompt is the last paragraph that is not one of axio's
            # [notes]: a stopped turn's prompt and a shell note can share it.
            paras = str(body['messages'][-1].get('content')).split('\n\n')
            said = {([p for p in paras if not p.startswith('[')] or [''])[-1]}
            if body['messages'][-1]['role'] == 'tool':
                ev({'choices': [{'delta': {'content': 'tool done'}, 'finish_reason': 'stop'}]})
            elif 'slow reply' in said:
                ev({'choices': [{'delta': {'content': 'thinking '}}]})
                gate.wait(20)
                ev({'choices': [{'delta': {'content': 'done'}, 'finish_reason': 'stop'}]})
            elif 'fail reply' in said:
                ev({'choices': [{'delta': {'content': 'thinking '}}]})
                gate.wait(20)
                ev({'error': {'message': 'boom', 'type': 'invalid_request_error'}})
            elif 'run it' in said:
                ev({'choices': [{'delta': {'tool_calls': [{'index': 0, 'id': 'c1', 'function': {'name': 'Bash', 'arguments': json.dumps({'command': 'touch asked-file'})}}]}, 'finish_reason': 'tool_calls'}]})
            else:
                ev({'choices': [{'delta': {'content': 'ok'}, 'finish_reason': 'stop'}]})
            self.wfile.write(b'data: [DONE]\n\n')
        except OSError:
            pass
srv = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Stub)
threading.Thread(target=srv.serve_forever, daemon=True).start()
# Asking permission is on: one check below answers a question while the queue waits.
env = dict(os.environ, AXIO_PERMISSION_MODE='default', AXIO_HOME=HOME, AXIO_MODEL='stub/test', STUB_BASE_URL=f'http://127.0.0.1:{srv.server_port}', NO_COLOR='1', TERM='xterm', COLUMNS='120')
pid, fd = pty.fork()
if pid == 0: os.chdir(HOME); os.execve(BIN, [BIN, '--no-session'], env)
out = b''
def read(t):
    global out
    end = time.time() + t
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.05)
        if r:
            try: out += os.read(fd, 65536)
            except OSError: return
def seen(text, since=0):
    """Whether `text` is in the output from byte `since` on, read so far or within 8 s."""
    end = time.time() + 8
    while text.encode() not in out[since:] and time.time() < end:
        read(0.05)
    return text.encode() in out[since:]
def user(text):
    """The requests whose last message is the user's `text`, after any note axio adds."""
    said = [json.loads(m).get('content') for m in asked]
    return [i for i, c in enumerate(said) if isinstance(c, str) and (c == text or c.endswith('\n\n' + text))]
def ran(text):
    """Waits up to 8 s for a request whose last message is `text`."""
    end = time.time() + 8
    while not user(text) and time.time() < end:
        read(0.05)
    return user(text)
ok = lambda name, v: print(('PASS ' if v else 'FAIL ') + name)

seen('› ')
os.write(fd, b'slow reply\r')
seen('thinking')
os.write(fd, b'first task\x1b\r')
ok('Alt+Enter queues a follow-up', seen('follow-up 1: first task'))
os.write(fd, b'second task\x1b\r')
ok('a second follow-up is numbered', seen('follow-up 2: second task'))
slow = len(asked) - 1
gate.set()
b, a = ran('second task'), user('first task')
ok('both ran afterwards as their own turns, in order', a and b and slow < a[0] < b[0])
ok('the running turn never saw them', not any('while you were working' in m for m in asked))

gate.clear()
mark = len(out)
os.write(fd, b'slow reply\r')
seen('thinking', mark)
os.write(fd, b'third task\x1b\r')
seen('follow-up 1: third task', mark)
os.write(fd, b'fourth task\x1b\r')
seen('follow-up 2: fourth task', mark)
read(0.2)
os.write(fd, b'\x1b')
ok('Esc stops the turn', seen('stopped', mark))
ok('the queue stays under the prompt', seen('2 queued', mark) and seen('1. third task', mark))
read(1.5)
ok('Esc did not run the queue', not user('third task') and not user('fourth task'))
mark = len(out)
os.write(fd, b'\x1b[A')
ok('Up pulls the last one back into the prompt', seen('› fourth task', mark) and seen('1 queued', mark))
os.write(fd, b'\r')
d, c = ran('third task'), user('fourth task')
ok('sending it runs it, then the rest of the queue', c and d and c[0] < d[0])

mark = len(out)
os.write(fd, b'slow reply\r')
seen('thinking', mark)
os.write(fd, b'fifth task\x1b\r')
seen('follow-up 1: fifth task', mark)
os.write(fd, b'a steer\r')
seen('queued: a steer', mark)
read(0.2)
os.write(fd, b'\x1b')
ran('a steer')
seen('1 queued', mark)
read(1)
ok('a steer left at Esc runs, and the queue still waits', user('a steer') and not user('fifth task'))
mark = len(out)
os.write(fd, b'/queue clear\r')
ok('/queue clear empties it', seen('cleared 1 queued', mark))
read(1)
ok('a cleared item never runs', not user('fifth task'))

# Shift+Enter under the kitty keyboard protocol is a new line, never a follow-up.
gate.clear()
mark = len(out)
os.write(fd, b'slow reply\r')
seen('thinking', mark)
os.write(fd, b'line one\x1b[13;2uline two\x1b\r')
seen('follow-up 1: line one', mark)
gate.set()
ok('Shift+Enter (kitty) is a new line inside a follow-up', ran('line one\nline two') and not user('line one'))

# Text from the terminal can carry escapes; none reach the screen again.
gate.clear()
mark = len(out)
os.write(fd, b'slow reply\r')
seen('thinking', mark)
os.write(fd, b'\x1b[200~evil\x1b[31mred\x1b[201~\x1b\r')
seen('follow-up 1: evilred', mark)
gate.set()
ran('evil\x1b[31mred')
read(1)
ok('an escape in a follow-up never reaches the terminal', b'\x1b[31mred' not in out[mark:])

# A turn that fails holds the queue as Esc does.
gate.clear()
mark = len(out)
os.write(fd, b'fail reply\r')
seen('thinking', mark)
os.write(fd, b'after failure\x1b\r')
seen('follow-up 1: after failure', mark)
gate.set()
ok('a failed turn holds the queue', seen('boom', mark) and seen('1 queued', mark))
read(1)
ok('the held follow-up did not run after the failure', not user('after failure'))

# Commands leave it held.
os.write(fd, b'/status\r')
read(1)
os.write(fd, b'!echo shell-ran\r')
seen('shell-ran\r\n', mark)
ok('a / or ! command keeps the queue held', seen('1 queued', out.rfind(b'shell-ran\r\n')))
read(1)
ok('the held follow-up still did not run', not user('after failure'))

# Esc twice is /rewind still, and the queue survives it.
mark = len(out)
os.write(fd, b'\x1b')
read(0.2)
os.write(fd, b'\x1b')
ok('Esc twice still opens /rewind while a queue waits', seen('Rewind to before', mark))
os.write(fd, b'\x1b')
ok('the queue survives /rewind', seen('1 queued', out.rfind(b'Rewind to before')))

# A permission question while the queue waits: a steer left at Esc asks one.
gate.clear()
mark = len(out)
os.write(fd, b'slow reply\r')
seen('thinking', mark)
os.write(fd, b'run it\r')
seen('queued: run it', mark)
read(0.2)
os.write(fd, b'\x1b')
ok('a permission question comes while the queue is held', seen('touch asked-file', mark) and seen('Esc means no', mark))
os.write(fd, b'\r')
seen('tool done', mark)
ok('answering it runs the tool', os.path.exists(os.path.join(HOME, 'asked-file')))
ok('the queue is still held after it', seen('1 queued', out.rfind(b'tool done')))
read(1)
ok('and its follow-up never ran', not user('after failure'))
gate.set()
os.write(fd, b'\x04'); read(0.5)
