"""CLI-only terminal admission and line prompts, without a live provider."""
import json
import os
from pathlib import Path
import pty
import re
import select
import subprocess
import sys
import tempfile
import termios
import time


def run_terminal(binary, work, env, args, reply=None):
    master, slave = pty.openpty()
    before = termios.tcgetattr(slave)
    try:
        with subprocess.Popen(
            [binary, *args], cwd=work, env=env, stdin=slave,
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        ) as proc:
            output = b""
            try:
                if reply:
                    marker, answer = reply
                    deadline = time.monotonic() + 5
                    while marker not in output:
                        if not select.select([proc.stdout], [], [], max(0, deadline - time.monotonic()))[0]:
                            raise AssertionError(f"terminal prompt timed out: {marker!r}")
                        data = os.read(proc.stdout.fileno(), 4096)
                        assert data, f"terminal closed before {marker!r}"
                        output += data
                    os.write(master, answer + b"\n")
                output += proc.communicate(timeout=5)[0]
            except BaseException:
                proc.kill()
                proc.wait()
                raise
            assert termios.tcgetattr(slave) == before, f"terminal mode changed for {args}"
            return proc.returncode, output
    finally:
        os.close(master)
        os.close(slave)


def write_json(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value), encoding="utf-8")


def main(binary):
    with tempfile.TemporaryDirectory(prefix="axio-cli-only-pty-") as tmp:
        root = Path(tmp).resolve()
        home, work, programs = (root / name for name in ("home", "work", "bin"))
        for path in (home, work, programs):
            path.mkdir()
        state = root / "axio-home"
        env = {
            "HOME": str(home), "AXIO_HOME": str(state), "TMPDIR": str(root),
            "PATH": os.pathsep.join((str(programs), os.defpath)), "NO_COLOR": "1",
        }

        for program, marker in (("mcp-fixture", "mcp"), ("bwrap", "sandbox"), ("stty", "raw")):
            path = programs / program
            path.write_text(f"#!/bin/sh\n: > '{root / marker}'\n", encoding="utf-8")
            path.chmod(0o755)
        write_json(state / "mcp.json", {"mcpServers": {"fixture": {
            "command": str(programs / "mcp-fixture"),
        }}})
        code, out = run_terminal(binary, work, env, ["--profile", "full"])
        assert code == 1 and out == b"axio: built without the terminal UI (TUI); use -p or pipe a prompt\n", (code, out)
        assert not (state / "sessions").exists(), "interactive start prepared a session"
        for marker in ("mcp", "sandbox", "raw"):
            assert not (root / marker).exists(), f"interactive start ran {marker}"
        assert not (state / "logs").exists(), "interactive start created logs"
        print("PASS CLI-only interactive start has no startup side effects")

        # The sentinel above detects raw-mode attempts. Use real stty for auth.
        (programs / "stty").unlink()
        synthetic = b"fixture-value"
        code, out = run_terminal(binary, work, env, ["auth", "set", "fixture"],
                                 (b"apiKey for fixture: ", synthetic))
        assert code == 0 and b"saved fixture apiKey" in out, "auth did not save"
        assert synthetic not in out, "auth echoed the input"
        assert json.loads((state / "auth.json").read_text())["fixture"]["apiKey"] == synthetic.decode()
        print("PASS CLI-only auth reads a line without echo")

        write_json(home / ".claude.json", {"mcpServers": {"imported": {"command": "import-fixture"}}})
        code, out = run_terminal(binary, work, env, ["import"], (b"\n> ", b"a"))
        assert code == 0 and b"1 item(s) from other harnesses in use" in out, (code, out)
        assert json.loads((state / "settings.json").read_text())["importFromOtherHarnesses"] == "ask"
        print("PASS CLI-only import accepts a line answer")

        slug = re.sub(r"[^a-zA-Z0-9]", "-", str(work))
        messages = [
            {"type": "session", "version": 1, "cwd": str(work)},
            {"type": "message", "message": {
                "role": "user", "content": [{"type": "text", "text": "fixture session"}],
            }},
        ]
        saved = state / "sessions" / f"-{slug}-" / "saved.jsonl"
        saved.parent.mkdir(parents=True)
        saved.write_text("".join(json.dumps(m) + "\n" for m in messages), encoding="utf-8")
        code, out = run_terminal(binary, work, env, ["-p", "-r", "--model", "fixture/test", "continue"],
                                 (b"Continue which? [1] ", b"2"))
        assert code == 1 and b"fixture session" in out and b"there is no session 2" in out, (code, out)
        print("PASS CLI-only numbered resume reads a line answer")


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve())
