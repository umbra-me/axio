"""First interactive run with no one signed in: every way to sign in is
offered, a key is saved to auth.json, and leaving the list still gets a prompt.
The later first-run questions are skipped here; e2e/setup.py checks them."""
import http.server, json, os, pty, select, stat, sys, threading, time
import loopback  # noqa: F401  (skips a 35 s reverse lookup on macOS)
BIN, HOME = sys.argv[1], sys.argv[2]

class Models(http.server.BaseHTTPRequestHandler):
    """Stands in for the provider's model list, so nothing leaves the machine."""
    protocol_version = 'HTTP/1.0'
    def do_GET(self):
        body = json.dumps({'data': [{'id': 'claude-opus-5-5', 'display_name': 'Opus'}], 'has_more': False}).encode()
        self.send_response(200); self.send_header('content-type', 'application/json')
        self.send_header('content-length', str(len(body))); self.end_headers(); self.wfile.write(body)
    def log_message(self, *a): pass
server = http.server.HTTPServer(('127.0.0.1', 0), Models)
threading.Thread(target=server.serve_forever, daemon=True).start()

# Hosted runners set CI, which makes axio name ax setup instead of asking;
# e2e/setup.py sets it on purpose. Keys and base URLs would sign in.
env = {k: v for k, v in os.environ.items()
       if not k.startswith(('ANTHROPIC_', 'AXIO_', 'OPENAI_', 'OPENROUTER_', 'OLLAMA_', 'OPENCODE_'))
       and k != 'CI' and not k.endswith(('_API_KEY', '_BASE_URL'))}
env.update(AXIO_MODEL='anthropic/claude-opus-5-5', NO_COLOR='1', TERM='xterm',
           ANTHROPIC_BASE_URL=f'http://127.0.0.1:{server.server_port}')
ok = lambda name, v: print(('PASS ' if v else 'FAIL ') + name)

def run(home):
    os.makedirs(home, exist_ok=True)
    pid, fd = pty.fork()
    if pid == 0:
        # A home of its own, so other harnesses' settings offer no import.
        os.makedirs(os.path.join(home, 'user'), exist_ok=True)
        os.execve(BIN, [BIN, '--no-session'], dict(env, AXIO_HOME=home, HOME=os.path.join(home, 'user')))
    state = {'out': b''}
    def until(t, timeout=5):
        start = len(state['out']); end = time.time() + timeout
        while time.time() < end:
            if t.encode() in state['out'][start:]: return True
            r, _, _ = select.select([fd], [], [], 0.05)
            if r:
                try: state['out'] += os.read(fd, 4096)
                except OSError: break
        return t.encode() in state['out'][start:]
    def seen(t, timeout=5):
        """Anywhere in what was printed so far, waiting for it if need be."""
        return t.encode() in state['out'] or until(t, timeout)
    def skip_rest():
        """Esc on the questions after the sign-in and the model."""
        for title in ('Profile', 'Theme', 'Pieces to add'):
            if not seen(title): return False
            os.write(fd, b'\x1b')
        return True
    return fd, state, until, seen, skip_rest

# Signing in with a key.
fd, state, until, seen, skip_rest = run(HOME)
ok('says no one is signed in', until('not signed in'))
ok('offers every way to sign in', seen('Sign in to') and seen('OpenRouter'))
ok('a subscription is one of them', b'ChatGPT subscription' in state['out'])
os.write(fd, b'\r')
ok('asks for the key', until('API key for Anthropic'))
os.write(fd, b'sk-test-0000\r')
ok('saved', until('saved anthropic'))
ok('key not echoed', b'sk-test-0000' not in state['out'])
p = os.path.join(HOME, 'auth.json')
ok('auth.json holds it', json.load(open(p))['anthropic']['apiKey'] == 'sk-test-0000')
ok('auth.json is 0600', stat.S_IMODE(os.stat(p).st_mode) == 0o600)
ok('offers that provider\'s models', until('claude-opus-5-5'))
os.write(fd, b'\x1b')
ok('the other questions can be skipped', skip_rest()); time.sleep(0.3)
ok('prompt shown', until('\xe2\x80\xba '.encode('latin1').decode('utf8')))
os.write(fd, b'/help\r')
ok('help listed', until('!command runs in your shell'))
os.write(fd, b'\x04'); until('zzz', 1)

# Leaving the list without signing in.
fd, state, until, seen, skip_rest = run(HOME + '-esc')
ok('the list opens again in a new home', until('Sign in to'))
os.write(fd, b'\x1b')
ok('says how to sign in later', until('/login'))
ok('the other questions can be skipped', skip_rest()); time.sleep(0.3)
ok('still gets a prompt', seen('\xe2\x80\xba '.encode('latin1').decode('utf8')))
ok('nothing was saved', not os.path.exists(os.path.join(HOME + '-esc', 'auth.json')))
os.write(fd, b'\x04'); until('zzz', 1)
