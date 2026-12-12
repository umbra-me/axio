"""`axio settings` at a terminal with no one signed in: the /settings list
opens, a change is saved as it is made, and Esc leaves."""
import json, os, pty, select, sys, time
BIN, HOME = sys.argv[1], sys.argv[2]
env = {k: v for k, v in os.environ.items()
       if not k.startswith(('ANTHROPIC_', 'AXIO_', 'OPENAI_', 'OPENROUTER_', 'OLLAMA_', 'OPENCODE_'))}
env.update(AXIO_HOME=HOME, NO_COLOR='1', TERM='xterm', COLUMNS='120')
ok = lambda name, v: print(('PASS ' if v else 'FAIL ') + name)

pid, fd = pty.fork()
if pid == 0:
    os.execve(BIN, [BIN, 'settings'], env)
out = b''
def seen(t, timeout=5):
    """Anywhere in what was printed so far, waiting for it if need be."""
    global out
    end = time.time() + timeout
    while t.encode() not in out and time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.05)
        if r:
            try: out += os.read(fd, 4096)
            except OSError: break
    return t.encode() in out

ok('opens the settings list', seen('Settings') and seen('Under the prompt') and seen('Fast mode by default'))
ok('asks for no sign-in', b'not signed in' not in out and b'Sign in to' not in out)
os.write(fd, b'fast mode by' + b'\r')
ok('says what changed', seen('Fast mode by default: on'))
path = os.path.join(HOME, 'settings.json')
ok('saved as it was made', os.path.exists(path) and json.load(open(path)) == {'fastMode': True})
mark = out.rfind(b'Fast mode by default: on')
end = time.time() + 5
while b'Under the prompt' not in out[mark:] and time.time() < end: seen('\0', 0.1)
ok('the list opens again', b'Under the prompt' in out[mark:])
os.write(fd, b'\x1b')
end, status = time.time() + 5, None
while time.time() < end and status is None:
    seen('\0', 0.1)
    done, code = os.waitpid(pid, os.WNOHANG)
    if done: status = code
ok('Esc leaves', status == 0)
