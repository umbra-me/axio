import os, sys, time
from terminal import launch
BIN, HOME = sys.argv[1], sys.argv[2]
env = dict(os.environ, AXIO_HOME=HOME, AXIO_MODEL='stub/x', STUB_BASE_URL='http://127.0.0.1:9', NO_COLOR='1', TERM='xterm')
term = launch(BIN, ['--no-session'], env, cwd=HOME)
out = b''
def pump(t):
    global out
    end = time.time() + t
    while time.time() < end:
        if term.ready(0.05):
            try: out += term.read(65536)
            except OSError: return
pump(1); term.send(b'/he\t'); pump(0.3); term.send(b'\r'); pump(0.8); term.send(b'\x04'); pump(0.5)
s = out.decode(errors='replace')
print('PASS tab completed /help' if '/help ' in s and 'pick or set reasoning effort' in s else 'FAIL tab\n' + s[-600:])
