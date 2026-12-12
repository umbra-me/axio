"""First run asks the setup questions in order, each with a default and
skippable with Esc, saving each answer as it is given. Answers already on
disk are not asked again, `axio setup <step>` asks one, and with CI set
nothing is asked. Setup cut short resumes, and the answers govern the first
session."""
import http.server, json, os, pty, select, shutil, signal, sys, threading, time
import loopback  # noqa: F401  (skips a 35 s reverse lookup on macOS)
BIN, HOME = sys.argv[1], sys.argv[2]

EVENTS = [
    {"type": "message_start", "message": {"usage": {"input_tokens": 1, "output_tokens": 0}}},
    {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
    {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "hi"}},
    {"type": "content_block_stop", "index": 0},
    {"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 1}},
    {"type": "message_stop"},
]
posted = []

class Models(http.server.BaseHTTPRequestHandler):
    """Stands in for the provider: its model list, and one short reply to
    each turn, so nothing leaves the machine."""
    protocol_version = 'HTTP/1.0'
    def do_POST(self):
        posted.append(json.loads(self.rfile.read(int(self.headers['content-length']))))
        self.send_response(200); self.send_header('content-type', 'text/event-stream'); self.end_headers()
        for e in EVENTS:
            self.wfile.write(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n".encode())
    def do_GET(self):
        ids = ['claude-haiku-5-5', 'claude-opus-5-5']
        body = json.dumps({'data': [{'id': i, 'display_name': i} for i in ids], 'has_more': False}).encode()
        self.send_response(200); self.send_header('content-type', 'application/json')
        self.send_header('content-length', str(len(body))); self.end_headers(); self.wfile.write(body)
    def log_message(self, *a): pass
server = http.server.HTTPServer(('127.0.0.1', 0), Models)
threading.Thread(target=server.serve_forever, daemon=True).start()

class NoModels(http.server.BaseHTTPRequestHandler):
    """A provider whose model list comes back empty."""
    protocol_version = 'HTTP/1.0'
    def do_GET(self):
        body = json.dumps({'data': [], 'has_more': False}).encode()
        self.send_response(200); self.send_header('content-type', 'application/json')
        self.send_header('content-length', str(len(body))); self.end_headers(); self.wfile.write(body)
    def log_message(self, *a): pass
empty = http.server.HTTPServer(('127.0.0.1', 0), NoModels)
threading.Thread(target=empty.serve_forever, daemon=True).start()

env = {k: v for k, v in os.environ.items()
       if not k.startswith(('ANTHROPIC_', 'AXIO_', 'OPENAI_', 'OPENROUTER_', 'OLLAMA_', 'OPENCODE_', 'CI'))
       and not k.endswith(('_API_KEY', '_BASE_URL'))}
env.update(NO_COLOR='1', TERM='xterm', COLUMNS='120',
           ANTHROPIC_BASE_URL=f'http://127.0.0.1:{server.server_port}')
ok = lambda name, v: print(('PASS ' if v else 'FAIL ') + name)

def run(home, args=('--no-session',), extra=None, piped_stdout=False):
    os.makedirs(os.path.join(home, 'user'), exist_ok=True)
    pipe = os.pipe() if piped_stdout else None
    pid, fd = pty.fork()
    if pid == 0:
        if pipe:
            os.dup2(pipe[1], 1)
        os.execve(BIN, [BIN, *args], dict(env, AXIO_HOME=home, HOME=os.path.join(home, 'user'), **(extra or {})))
    state = {'out': b'', 'pid': pid}
    def read(timeout):
        r, _, _ = select.select([fd], [], [], timeout)
        if r:
            try: state['out'] += os.read(fd, 4096)
            except OSError: return False
        return True
    def seen(t, timeout=5):
        """Anywhere in what was printed so far, waiting for it if need be."""
        end = time.time() + timeout
        while t.encode() not in state['out'] and time.time() < end:
            if not read(0.05): break
        return t.encode() in state['out']
    def since(mark, t, timeout=5):
        """Printed after `mark` bytes of output."""
        end = time.time() + timeout
        while t.encode() not in state['out'][mark:] and time.time() < end:
            if not read(0.05): break
        return t.encode() in state['out'][mark:]
    def exited(timeout=5):
        end = time.time() + timeout
        while time.time() < end:
            read(0.05)
            done, status = os.waitpid(pid, os.WNOHANG)
            if done: return os.waitstatus_to_exitcode(status)
        return None
    def prompt():
        """The prompt takes /help: no question is open any more."""
        mark = len(state['out'])
        os.write(fd, b'/help\r')
        return since(mark, '!command runs in your shell')
    return fd, state, seen, since, exited, prompt

def load(home, name):
    p = os.path.join(home, name)
    return json.load(open(p)) if os.path.exists(p) else {}

# A fresh home: every question, in order.
H = os.path.join(HOME, 'fresh')
fd, state, seen, since, exited, prompt = run(H)
ok('sign-in comes first', seen('Sign in to') and seen('OpenRouter'))
os.write(fd, b'\r')
ok('asks for the key', seen('API key for Anthropic'))
os.write(fd, b'sk-test-0000\r')
ok('the key is saved at once', seen('saved anthropic') and load(H, 'auth.json')['anthropic']['apiKey'] == 'sk-test-0000')
ok('then that provider\'s models', seen('Default model') and seen('claude-haiku-5-5'))
mark = len(state['out'])
os.write(fd, b'\r')
ok('Enter takes the recommended model', since(mark, 'Profile') and load(H, 'settings.json').get('model') == 'anthropic/claude-opus-5-5')
ok('nothing to import is not asked', b'Import from other tools' not in state['out'])
ok('profiles are explained', seen('minimal') and seen('standard') and seen('full'))
mark = len(state['out'])
os.write(fd, b'\x1b')
ok('Esc skips the profile', since(mark, 'Theme') and 'profile' not in load(H, 'settings.json'))
mark = len(state['out'])
os.write(fd, b'\r')
ok('the theme defaults to none with NO_COLOR', since(mark, 'Pieces') and load(H, 'settings.json').get('theme') == 'none')
ok('pieces are offered', seen('desktop app') and seen('dictation'))
mark = len(state['out'])
os.write(fd, b'\r')
ok('no pieces by default', since(mark, 'pieces: none') and load(H, 'pieces.json').get('pieces') == [])
ok('then the prompt', prompt())
os.write(fd, b'\x04'); exited()

# Signed in now: a normal start asks nothing.
fd, state, seen, since, exited, prompt = run(H)
ok('a second start goes straight to the prompt', prompt() and b'Sign in to' not in state['out'] and b'Profile' not in state['out'])
os.write(fd, b'\x04'); exited()

# One step again, with the current answer first.
fd, state, seen, since, exited, prompt = run(H, ('setup', 'theme'))
ok('axio setup theme asks the theme', seen('Theme') and b'Sign in to' not in state['out'])
os.write(fd, b'\x1b[A\r')
ok('and only the theme', exited() == 0 and b'Pieces' not in state['out'])
ok('the answer is saved', load(H, 'settings.json').get('theme') == 'light')

# Answers already on disk are skipped; Esc at sign-in still gets a prompt.
H2 = os.path.join(HOME, 'installed')
os.makedirs(H2)
json.dump({'preset': 'full', 'pieces': []}, open(os.path.join(H2, 'pieces.json'), 'w'))
json.dump({'theme': 'dark', 'profile': 'minimal'}, open(os.path.join(H2, 'settings.json'), 'w'))
fd, state, seen, since, exited, prompt = run(H2)
ok('sign-in is asked', seen('Sign in to'))
os.write(fd, b'\x1b')
ok('Esc says how to sign in later', seen('/login'))
ok('and reaches the prompt', prompt())
ok('answered questions are skipped', not any(t in state['out'] for t in (b'Default model', b'Profile', b'Theme', b'Pieces')))
ok('nothing was saved', not os.path.exists(os.path.join(H2, 'auth.json')) and load(H2, 'settings.json') == {'theme': 'dark', 'profile': 'minimal'})
os.write(fd, b'\x04'); exited()

# CI set: one line naming the command, and nothing asked.
fd, state, seen, since, exited, prompt = run(os.path.join(HOME, 'ci'), extra={'CI': 'true'})
code = exited()
ok('CI exits non-zero', code not in (0, None))
ok('CI names ax setup', b'not signed in; run ax setup' in state['out'] and b'Sign in to' not in state['out'])

def kill(state):
    os.kill(state['pid'], signal.SIGKILL); os.waitpid(state['pid'], 0)

def sign_in(fd, seen):
    """Picks Anthropic and gives it a key; True once the model is asked."""
    if not seen('Sign in to'): return False
    os.write(fd, b'\r')
    if not seen('API key for Anthropic'): return False
    os.write(fd, b'sk-test-0000\r')
    return seen('Default model') and seen('claude-haiku-5-5')

# Cut short right after signing in: the next start picks up at the model.
H3 = os.path.join(HOME, 'resume')
fd, state, seen, since, exited, prompt = run(H3)
ok('resume: signed in, then cut short', sign_in(fd, seen))
kill(state)
fd, state, seen, since, exited, prompt = run(H3)
ok('resume: picks up at the model', seen('Default model') and b'Sign in to' not in state['out'])
os.write(fd, b'\r')
for title in ('Profile', 'Theme', 'Pieces'):
    seen(title); os.write(fd, b'\x1b')
# The session's header: the last Esc was read alone, not with what follows.
ok('resume: the rest is asked once', seen('Ctrl-D exits') and prompt() and load(H3, 'settings.json').get('model') == 'anthropic/claude-opus-5-5')
os.write(fd, b'\x04'); exited()
fd, state, seen, since, exited, prompt = run(H3)
ok('resume: then a normal start', prompt() and b'Default model' not in state['out'])
os.write(fd, b'\x04'); exited()

# auth.json with no provider in it, and another provider's base URL: still
# no sign-in for the model axio would use.
H4 = os.path.join(HOME, 'mcp-only')
os.makedirs(H4)
json.dump({'mcp': {'srv': {'accessToken': 'x'}}}, open(os.path.join(H4, 'auth.json'), 'w'))
fd, state, seen, since, exited, prompt = run(H4, extra={'UNRELATED_BASE_URL': 'http://127.0.0.1:1'})
ok('an MCP-only auth.json is no sign-in', seen('a few questions first') and seen('Sign in to'))
kill(state)

# CI, or stdout not a terminal: nothing asked, even with an auth.json.
fd, state, seen, since, exited, prompt = run(H4, extra={'CI': 'true'})
code = exited()
ok('CI with an MCP-only auth.json names ax setup', code not in (0, None)
   and b'not signed in; run ax setup' in state['out'] and b'Sign in to' not in state['out'])
for home in (H4, os.path.join(HOME, 'piped')):
    fd, state, seen, since, exited, prompt = run(home, piped_stdout=True)
    code = exited()
    ok(f'stdout not a terminal names ax setup ({os.path.basename(home)})', code not in (0, None)
       and b'not signed in; run ax setup' in state['out'] and b'Sign in to' not in state['out'])

# The profile picked governs the first session: Full's tools on the first
# turn. Full sandboxes Bash, which needs bubblewrap on Linux.
H5 = os.path.join(HOME, 'full')
fd, state, seen, since, exited, prompt = run(H5)
ok('full: signed in', sign_in(fd, seen))
os.write(fd, b'\r')
ok('full: profiles offered', seen('Profile'))
os.write(fd, b'\x1b[B\r')
ok('full: chosen', seen('profile: full') and load(H5, 'settings.json').get('profile') == 'full')
for title in ('Theme', 'Pieces'):
    seen(title); os.write(fd, b'\x1b')
seen('Ctrl-D exits')
if sys.platform == 'darwin' or shutil.which('bwrap'):
    ok('full: then the prompt', prompt())
    posted.clear()
    os.write(fd, b'hello\r')
    end = time.time() + 10
    while not posted and time.time() < end: seen('\0', 0.1)
    tools = [t['name'] for t in posted[0].get('tools', [])] if posted else []
    ok('full: the first turn has WebFetch', 'WebFetch' in tools)
    os.write(fd, b'\x04'); exited()
else:
    ok('full: the first session needs the sandbox', exited() not in (0, None) and seen('bubblewrap'))

# Import: yes takes what runs nothing (a skill), never a hook or an MCP
# server, which start programs; `axio import` lists those one by one.
H6 = os.path.join(HOME, 'import')
U6 = os.path.join(H6, 'user')
os.makedirs(os.path.join(U6, '.claude', 'skills', 'shipit'))
ran = os.path.join(H6, 'hook-ran')
json.dump({'hooks': {'SessionStart': [{'hooks': [{'type': 'command', 'command': f'touch {ran}'}]}]}},
          open(os.path.join(U6, '.claude', 'settings.json'), 'w'))
json.dump({'mcpServers': {'browse': {'command': 'browse', 'args': ['mcp']}}}, open(os.path.join(U6, '.claude.json'), 'w'))
open(os.path.join(U6, '.claude', 'skills', 'shipit', 'SKILL.md'), 'w').write('---\nname: shipit\n---\n')
fd, state, seen, since, exited, prompt = run(H6)
ok('import: signed in', sign_in(fd, seen))
os.write(fd, b'\r')
ok('import: asked', seen('Import from other tools?'))
os.write(fd, b'\x1b[B\r')
ok('import: what starts programs is left for axio import', seen('left for `axio import`'))
items = load(H6, 'imports.json').get('items', {})
accepted = [k for k, v in items.items() if v.get('accepted')]
ok('import: the skill is taken', any('shipit' in k for k in accepted))
ok('import: no hook or MCP server is', not any('/hooks/' in k or 'browse' in k for k in accepted))
for title in ('Profile', 'Theme', 'Pieces'):
    seen(title); os.write(fd, b'\x1b')
ok('import: the session opens', seen('Ctrl-D exits') and prompt())
ok('import: the hook never ran', not os.path.exists(ran))
os.write(fd, b'\x04'); exited()

# An empty model list: no free-form question, whose answer could be a
# pasted key, and no model saved.
H7 = os.path.join(HOME, 'no-models')
fd, state, seen, since, exited, prompt = run(H7, extra={'ANTHROPIC_BASE_URL': f'http://127.0.0.1:{empty.server_port}'})
seen('Sign in to'); os.write(fd, b'\r')
seen('API key for Anthropic'); os.write(fd, b'sk-test-0000\r')
ok('no model list: nothing typed is asked for', seen('Profile') and b'Default model (' not in state['out'])
ok('no model list: says how to set one', b'axio settings set model' in state['out'])
ok('no model list: no model saved', 'model' not in load(H7, 'settings.json'))
kill(state)
