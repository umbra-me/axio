"""The terminal byte stream shared by the interactive fixtures."""
import os
import re

if os.name == 'nt':
    from conpty import Terminal
else:
    import atexit
    import fcntl
    import pty
    import select
    import signal
    import struct
    import termios

    class Terminal:
        def __init__(self, args, env, cwd, columns, rows):
            self.status = None
            self.pid, self.fd = pty.fork()
            if self.pid == 0:
                try:
                    if columns:
                        fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack('HHHH', rows, columns, 0, 0))
                    if cwd:
                        os.chdir(cwd)
                    os.execve(args[0], args, env)
                finally:
                    os._exit(127)
            atexit.register(self.close)

        def ready(self, timeout):
            return bool(select.select([self.fd], [], [], timeout)[0])

        def read(self, size):
            return os.read(self.fd, size)

        def send(self, data):
            os.write(self.fd, data)

        def poll(self):
            if self.status is None:
                done, status = os.waitpid(self.pid, os.WNOHANG)
                if done:
                    self.status = os.waitstatus_to_exitcode(status)
            return self.status

        def wait(self):
            if self.status is None:
                _, status = os.waitpid(self.pid, 0)
                self.status = os.waitstatus_to_exitcode(status)
            return self.status

        def close(self):
            atexit.unregister(self.close)
            try:
                if self.poll() is None:
                    try:
                        os.kill(self.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    os.waitpid(self.pid, 0)
            finally:
                os.close(self.fd)


def conpty_text(data):
    """ConPTY repaints a trailing blank prompt cell with erase-to-end-of-line."""
    data = data.replace('›\x1b[K'.encode(), '› '.encode())
    return re.sub(rb'\x1b\[(?:K|\?(?:25|2026)[hl])', b'', data)


def conpty_rows(data):
    """Read the ASCII reply across ConPTY absolute cursor moves and blank lines."""
    rows = {}
    row, col = 1, 1
    for match in re.finditer(rb'\x1b\[(\d+);(\d+)H|(\r\n|\r|\n)|([ -~]+)', data):
        if match[1]:
            row, col = int(match[1]), int(match[2])
        elif match[3]:
            row += int(b'\n' in match[3])
            col = 1
        else:
            cells = rows.setdefault(row, bytearray(b' ' * 100))
            for char in match[4]:
                if 1 <= col <= len(cells):
                    cells[col - 1] = char
                col += 1
    return [bytes(cells).rstrip() for cells in rows.values()]


def displayed(data):
    return conpty_text(data) if os.name == 'nt' else data


def launch(binary, args, env, cwd=None, columns=None, rows=30):
    if os.name == 'nt' and columns is None:
        columns = int(env.get('COLUMNS', '100'))
    return Terminal([os.path.abspath(binary), *args], env, cwd, columns, rows)
