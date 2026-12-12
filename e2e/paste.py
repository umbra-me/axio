"""/paste and Ctrl-V turn a clipboard image into an @ mention.

The clipboard tool is a stub on PATH. It never reads the real clipboard.
"""
import os, pty, select, sys, time
import loopback  # noqa: F401  (skips a 35 s reverse lookup on macOS)
BIN, HOME = sys.argv[1], os.path.abspath(sys.argv[2])
stub = os.path.join(HOME, "bin")
os.makedirs(stub)
png = os.path.join(HOME, "clip.png")
open(png, "wb").write(b"\x89PNG\r\n\x1a\nrest")
fail = os.path.join(HOME, "fail")
open(fail, "w").close()
name = "osascript" if sys.platform == "darwin" else "wl-paste"
tool = os.path.join(stub, name)
open(tool, "w").write("#!/bin/sh\nif [ -f \"$AXIO_PASTE_FAIL\" ]; then exit 1; fi\ncat \"$AXIO_PASTE_PNG\"\n")
os.chmod(tool, 0o755)
env = dict(os.environ, HOME=HOME, AXIO_HOME=HOME, AXIO_MODEL="stub/test", NO_COLOR="1", TERM="xterm",
           PATH=stub + os.pathsep + os.environ.get("PATH", ""),
           AXIO_PASTE_PNG=png, AXIO_PASTE_FAIL=fail)
pid, fd = pty.fork()
if pid == 0:
    os.chdir(HOME)
    os.execve(BIN, [BIN, "--no-session"], env)
out = b""
def pump(t):
    global out
    end = time.time() + t
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.05)
        if r:
            try:
                out += os.read(fd, 65536)
            except OSError:
                return
def pasted():
    found = []
    for root, _dirs, files in os.walk(HOME):
        if os.path.basename(root) != "pastes":
            continue
        found.extend(os.path.join(root, f) for f in files if f.endswith(".png"))
    return found
ok = lambda name, v: print(("PASS " if v else "FAIL ") + name)
pump(1)
os.write(fd, b"/paste\r")
pump(0.8)
text = out.decode(errors="replace")
ok("notice when the clipboard has no image", "no image on the clipboard" in text)
ok("a miss writes nothing", pasted() == [])
os.remove(fail)
os.write(fd, b"/paste\r")
pump(0.8)
text = out.decode(errors="replace")
files = pasted()
ok("slash paste inserts a mention", "@" in text and ".png" in text and len(files) == 1)
body = open(files[0], "rb").read() if files else b""
ok("the mention is the clipboard png", body == open(png, "rb").read())
mode = os.stat(files[0]).st_mode & 0o777 if files else 0
ok("the image file is private", mode == 0o600)
os.write(fd, b"\x03")  # clear the mention
pump(0.2)
os.write(fd, b"\x16")  # Ctrl-V
pump(0.8)
ok("ctrl-v pastes another image", len(pasted()) == 2)
os.write(fd, b"\x04")
pump(0.3)
