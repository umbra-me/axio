"""Run the terminal suite on a Windows host without MSYS Python or winpty."""
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
SKIP = {
    'setup': 'requires fork, SIGKILL and a POSIX PTY with a separate stdout pipe',
    'paste': 'uses a POSIX clipboard stub and Unix mode checks',
    'turn_notify': 'asserts raw focus and notification bytes at a POSIX PTY',
    'prompt_after': 'requires a POSIX PTY to verify prompt timing',
    'hook_prompt': 'requires a POSIX PTY to check the prompt after a hook',
    'pty_check': 'uses /bin/sh and compares stty settings before and after Axio',
    'resize': 'uses TIOCSWINSZ and measures the raw spinner bytes ConPTY redraws',
    'escapes': 'asserts forbidden escapes on the raw application stream, upstream of ConPTY',
}
STANDALONE_SKIP = {
    'golden_tui': 'snapshot captures the Unix PTY byte stream; ConPTY translates screen updates',
    'cli_only': 'uses POSIX terminal-mode snapshots and executable /bin/sh sentinel scripts',
    'sandbox_linux': 'requires Linux namespaces and bubblewrap',
    'linux.sh': 'builds both binaries inside a disposable Linux container',
    'dev-release.sh': 'tests POSIX release packaging in the separate artifacts workflow',
}


def run_case(binary, root, env, case):
    timeout, name = case
    home = root / name
    home.mkdir()
    env = dict(env, HOME=str(home), USERPROFILE=str(home), XDG_CONFIG_HOME=str(home))
    args = [sys.executable, str(HERE / f'{name}.py'), str(binary), str(home)]
    if name == 'ask_check':
        args.append(str(HERE.parent / 'examples' / 'plugins'))
    started = time.monotonic()
    try:
        result = subprocess.run(args, cwd=home, env=env, stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT, timeout=timeout)
        output = result.stdout.decode('utf-8', errors='replace')
    except subprocess.TimeoutExpired as exc:
        output = (exc.stdout or b'').decode('utf-8', errors='replace')
        return False, f'{name} timed out after {timeout}s\n{output}'
    lines = [line for line in output.splitlines() if line.startswith(('PASS ', 'FAIL ', 'SKIP '))]
    # These fixtures share scenarios in Unix CI and select the same assertions.
    if name == 'progress':
        lines = [line for line in lines if 'fast toggled' not in line and '/model shows both' not in line]
    if name == 'fkey':
        lines = [line for line in lines if 'F5' in line]
    passed = not result.returncode and any(line.startswith('PASS ') for line in lines)
    passed = passed and not any(line.startswith('FAIL ') for line in lines)
    elapsed = time.monotonic() - started
    details = '\n'.join(lines) if passed else output
    return passed, f'{name} ({elapsed:.1f}s, exit {result.returncode})\n{details}'


def main():
    binary = Path(sys.argv[1]).resolve(strict=True)
    cases = []
    for entry in (HERE / 'cases.txt').read_text(encoding='utf-8').splitlines():
        if not entry or entry.startswith('#'):
            continue
        timeout, name = entry.split()
        if name != 'get' and name not in SKIP:
            cases.append((int(timeout), name))
    for name, reason in (SKIP | STANDALONE_SKIP).items():
        print(f'SKIP {name}: {reason}', flush=True)
    print('get.py runs separately under Git Bash with the installer environment', flush=True)
    cases.append((30, 'auth_console'))
    git_exec = subprocess.check_output(['git', '--exec-path'], text=True, timeout=10).strip()
    git = next(path for path in Path(git_exec).parents if (path / 'bin/bash.exe').is_file())
    env = dict(os.environ, AXIO_PERMISSION_MODE='bypassPermissions', PYTHONUTF8='1',
               AXIO_BASH=str(git / 'bin/bash.exe'))
    env['PATH'] = str(git / 'usr/bin') + os.pathsep + env['PATH']
    with tempfile.TemporaryDirectory(prefix='axio-e2e-') as tmp:
        root = Path(tmp).resolve()
        with ThreadPoolExecutor(max_workers=4) as pool:
            futures = [pool.submit(run_case, binary, root, env, case) for case in cases]
            failures = 0
            for future in futures:
                passed, details = future.result()
                failures += not passed
                print(f'{"PASS" if passed else "FAIL"} {details}', flush=True)
    print(f'{len(cases) - failures} scripts passed, {failures} failed, {len(SKIP)} suite skips', flush=True)
    return int(failures > 0 or not cases)


if __name__ == '__main__':
    sys.exit(main())
