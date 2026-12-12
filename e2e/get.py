"""scripts/get.sh, and scripts/get.ps1 on Windows, install a release binary
only when SHA256SUMS agrees. Serves a fake release from a local folder;
downloads stay on loopback and nothing is compiled."""
import functools, hashlib, http.server, os, platform, shutil, subprocess, sys, threading
import loopback  # noqa: F401  (skips a 35 s reverse lookup on macOS)
BIN, HOME = sys.argv[1], os.path.abspath(sys.argv[2])
ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..')
WIN = sys.platform == 'win32'
install_env = dict(os.environ)
if WIN:
    # A Windows PowerShell grandchild can inherit PowerShell 7's module path.
    install_env.pop('PSMODULEPATH', None)
    asset, exe, script = 'axio-x86_64-pc-windows-msvc.exe', 'axio.exe', 'get.ps1'
    shell = ['powershell', '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File']
else:
    arch = 'aarch64' if platform.machine() in ('arm64', 'aarch64') else 'x86_64'
    target = f'{arch}-apple-darwin' if sys.platform == 'darwin' else f'{arch}-unknown-linux-musl'
    asset, exe, script, shell = f'axio-{target}', 'axio', 'get.sh', ['sh']
rel = os.path.join(HOME, 'release'); os.makedirs(rel)
shutil.copy(BIN, os.path.join(rel, asset))
digest = hashlib.sha256(open(BIN, 'rb').read()).hexdigest()
def sums(d): open(os.path.join(rel, 'SHA256SUMS'), 'w').write(f'{d}  {asset}\n')
class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *a): pass
handler = functools.partial(Quiet, directory=rel)
srv = http.server.ThreadingHTTPServer(('127.0.0.1', 0), handler)
threading.Thread(target=srv.serve_forever, daemon=True).start()
def run(dest, **more):
    env = dict(install_env, AXIO_DOWNLOAD_URL=f'http://127.0.0.1:{srv.server_port}', AXIO_INSTALL_DIR=dest, **more)
    return subprocess.run(shell + [os.path.join(ROOT, 'scripts', script)], env=env, capture_output=True, text=True, timeout=20)
def uninstall(dest, *args, without=(), **more):
    # A dead address: uninstalling downloads nothing.
    env = dict(install_env, AXIO_DOWNLOAD_URL='http://127.0.0.1:1', AXIO_INSTALL_DIR=dest, AXIO_HOME=os.path.join(HOME, 'kept'), **more)
    for name in without: env.pop(name, None)
    how = list(args) if args else ([] if WIN else ['--uninstall'])
    if WIN and not args: env['AXIO_UNINSTALL'] = '1'
    return subprocess.run(shell + [os.path.join(ROOT, 'scripts', script)] + how, env=env, capture_output=True, text=True, timeout=20)
checks = []
def ok(name, passed, result=None):
    checks.append(passed)
    print(('PASS ' if passed else 'FAIL ') + script + ' ' + name)
    if not passed and result is not None:
        print(f'exit {result.returncode}: {result.stdout}{result.stderr}')

def tool(folder, name, body):
    """An executable shell script, standing in for a program on PATH."""
    os.makedirs(folder, exist_ok=True)
    path = os.path.join(folder, name)
    open(path, 'w').write('#!/bin/sh\n' + body)
    os.chmod(path, 0o755)

sums('0' * 64)
bad = os.path.join(HOME, 'bad')
r = run(bad)
ok('refuses a wrong checksum', r.returncode != 0 and 'does not match' in r.stderr and not os.path.exists(os.path.join(bad, exe)), r)
sums(digest)
good = os.path.join(HOME, 'good')
r = run(good, PATH=good + os.pathsep + os.environ['PATH'])
ok('installs a matching binary', r.returncode == 0 and os.access(os.path.join(good, exe), os.X_OK), r)
installed = os.path.join(good, exe)
if os.path.isfile(installed):
    version = subprocess.run([installed, '--version'], capture_output=True, text=True, timeout=10)
    ok('the installed binary runs', version.returncode == 0 and version.stdout.startswith('axio '))
else:
    ok('the installed binary runs', False)
if not WIN:
    ok('adds the short names', all(os.readlink(os.path.join(good, n)) == 'axio' for n in ('ax', 'axio-full', 'axio-min')))
ok('says what to run next', 'axio --help' in r.stdout)
ok('is quiet about PATH when this copy comes first', 'on your PATH' not in r.stdout)

# Another axio earlier on PATH: the person would keep running the old one.
other = os.path.join(HOME, 'other')
if WIN:
    os.makedirs(other); shutil.copy(BIN, os.path.join(other, exe))
else:
    tool(other, 'axio', 'echo axio 0.0.1\n')
r = run(good, PATH=other + os.pathsep + good + os.pathsep + os.environ['PATH'])
ok('names another axio that comes first', r.returncode == 0 and os.path.join(other, exe) in r.stdout and 'not this copy' in r.stdout, r)

# Uninstalling removes what the installer put there, and nothing else.
gone = os.path.join(HOME, 'gone')
r = run(gone)
if r.returncode:
    sys.exit(f'could not prepare uninstall fixture: {r.stdout}{r.stderr}')
there = lambda name: os.path.lexists(os.path.join(gone, name))
open(os.path.join(gone, 'notes.txt'), 'w').write('mine')
os.makedirs(os.path.join(HOME, 'kept'))
if WIN:
    open(os.path.join(gone, 'axio.old'), 'w').write('left by an update')
else:
    # Something of the person's own under a short name.
    os.remove(os.path.join(gone, 'ax')); open(os.path.join(gone, 'ax'), 'w').write('mine')
r = uninstall(gone)
ok('uninstall removes axio', r.returncode == 0 and not there(exe))
if WIN:
    ok('uninstall removes what an update left', not there('axio.old'))
else:
    ok('uninstall removes its short names and no file of that name', not there('axio-full') and not there('axio-min') and open(os.path.join(gone, 'ax')).read() == 'mine')
ok('uninstall leaves other files in the folder', there('notes.txt'))
ok('uninstall says where keys and sessions stay', os.path.join(HOME, 'kept') in r.stdout)
ok('uninstall with nothing installed says so', (lambda r: r.returncode == 0 and 'no axio' in r.stdout)(uninstall(gone)))
if not WIN:
    r = uninstall(gone, '--remove-everything')
    ok('refuses an option it does not know', r.returncode != 0 and '--uninstall' in r.stderr and there('notes.txt'))
    # The whole line is read before anything is removed.
    run(gone)
    r = uninstall(gone, '--uninstall', '--remove-everything')
    ok('refuses an option it does not know after --uninstall, and removes nothing', r.returncode == 2 and there(exe))
# With no home folder, the folder it was given is enough, and it does not stop half way.
run(gone)
homes = ('HOME', 'USERPROFILE', 'AXIO_HOME')
r = uninstall(gone, without=homes)
ok('uninstalls without a home folder', r.returncode == 0 and not there(exe) and 'removed axio' in r.stdout)
# With no folder given either there is nowhere to look: it says so and does nothing.
r = uninstall(gone, without=homes + ('AXIO_INSTALL_DIR', 'LOCALAPPDATA'))
ok('without a folder or a home, says to name the folder', r.returncode != 0 and 'AXIO_INSTALL_DIR' in r.stderr)
if not WIN:
    r = uninstall(gone, without=('AXIO_INSTALL_DIR',), HOME='')
    ok('an empty HOME is not the root folder', r.returncode != 0 and 'AXIO_INSTALL_DIR' in r.stderr)

if not WIN:
    # A platform with no release binary: built with cargo, into the same folder.
    fake = os.path.join(HOME, 'fake')
    log = os.path.join(HOME, 'cargo.log')
    tool(fake, 'uname', 'case "$1" in -s) echo Plan9 ;; -m) echo mips ;; esac\n')
    built = os.path.join(HOME, 'built')
    r = run(built, PATH=fake + os.pathsep + '/usr/bin:/bin')
    ok('without a binary or cargo, says to install Rust', r.returncode != 0 and 'rustup.rs' in r.stderr and not os.path.exists(os.path.join(built, 'axio')))
    tool(fake, 'cargo', 'echo "$@" > "$CARGO_LOG"\nwhile [ "$1" != --root ]; do shift; done\n'
         'mkdir -p "$2/bin" && printf \'#!/bin/sh\\necho axio 9.9.9\\n\' > "$2/bin/axio" && chmod 755 "$2/bin/axio"\n')
    r = run(built, PATH=fake + os.pathsep + '/usr/bin:/bin', CARGO_LOG=log)
    args = open(log).read() if os.path.exists(log) else ''
    ok('without a binary, builds from source', r.returncode == 0 and 'install --git https://github.com/axio-sh/axio --locked' in args
       and 'axio 9.9.9' in r.stdout and os.path.islink(os.path.join(built, 'ax')))
    # The repository is a workspace with two binary packages (axio and axd's
    # axio-dev), so cargo refuses an install --git that names neither.
    ok('builds the axio package by name', args.split()[-1:] == ['axio'])
    r = run(built, PATH=fake + os.pathsep + '/usr/bin:/bin', CARGO_LOG=log, AXIO_VERSION='1.2.3')
    args = open(log).read()
    ok('builds the version asked for', r.returncode == 0 and '--tag v1.2.3' in args and args.split()[-1:] == ['axio'])
    tool(fake, 'uname', 'case "$1" in -s) echo MINGW64_NT-10.0 ;; -m) echo x86_64 ;; esac\n')
    r = run(built, PATH=fake + os.pathsep + '/usr/bin:/bin')
    ok('in a Windows shell, points at the PowerShell installer', r.returncode != 0 and 'install.ps1' in r.stderr)

sys.exit(0 if all(checks) else 1)
