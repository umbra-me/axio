"""Standalone axio auth must never read a key with terminal echo enabled."""
import json
import os
from pathlib import Path
import sys
import time

from terminal import launch

binary, home = sys.argv[1], Path(sys.argv[2])
empty_path = home / 'empty-path'
empty_path.mkdir()
env = dict(os.environ, AXIO_HOME=str(home), PATH=str(empty_path))

term = launch(binary, ['auth', 'set', 'fixture'], env, cwd=str(home), columns=120)
value = b'fixture-typed-value'
prompt = b'apiKey for fixture:'
output = b''
sent = False
closed = False
try:
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        if not sent and prompt in output:
            term.send(value + (b'\r' if os.name == 'nt' else b'\n'))
            sent = True
        if term.ready(0.05):
            try:
                chunk = term.read(4096)
                if not chunk:
                    closed = True
                    break
                output += chunk
            except OSError:
                closed = True
                break
        elif term.poll() is not None:
            break
    status = term.wait() if closed else term.poll()
finally:
    term.close()

assert value not in output, 'the terminal echoed the synthetic input'
if os.name == 'nt':
    assert sent and status == 0 and b'saved fixture apiKey' in output, 'console auth did not save'
    data = json.loads((home / 'auth.json').read_text(encoding='utf-8'))
    assert data['fixture']['apiKey'] == value.decode(), 'saved value differed'
    print('PASS Windows console auth saves without stty or echo')
else:
    assert not sent and status == 1, 'auth prompted without a way to turn off echo'
    assert not (home / 'auth.json').exists(), 'auth saved despite failing to disable echo'
    print('PASS terminal auth refuses input if echo cannot be disabled')
