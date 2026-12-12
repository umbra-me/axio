"""Native Windows pseudoconsole, driven through synchronous UTF-8 pipes."""
import atexit
import ctypes as c
from ctypes import wintypes as w
import msvcrt
import os
import queue
import subprocess
import threading
from contextlib import ExitStack


class Coord(c.Structure):
    _fields_ = [('columns', c.c_short), ('rows', c.c_short)]


class StartupInfo(c.Structure):
    _fields_ = [
        ('cb', w.DWORD),
        ('reserved', w.LPWSTR), ('desktop', w.LPWSTR), ('title', w.LPWSTR),
        ('x', w.DWORD), ('y', w.DWORD), ('x_size', w.DWORD), ('y_size', w.DWORD),
        ('x_count', w.DWORD), ('y_count', w.DWORD), ('fill', w.DWORD), ('flags', w.DWORD),
        ('show', w.WORD), ('reserved_size', w.WORD), ('reserved_data', c.c_void_p),
        ('stdin', w.HANDLE), ('stdout', w.HANDLE), ('stderr', w.HANDLE),
    ]


class StartupInfoEx(c.Structure):
    _fields_ = [('startup', StartupInfo), ('attributes', c.c_void_p)]


class ProcessInfo(c.Structure):
    _fields_ = [('process', w.HANDLE), ('thread', w.HANDLE), ('pid', w.DWORD), ('tid', w.DWORD)]


kernel = c.WinDLL('kernel32', use_last_error=True)


def api(name, result, *args):
    function = getattr(kernel, name)
    function.restype = result
    function.argtypes = args
    return function


pointer = c.c_void_p
handle_ptr = c.POINTER(w.HANDLE)
create_console = api('CreatePseudoConsole', w.LONG, Coord, w.HANDLE, w.HANDLE, w.DWORD, handle_ptr)
close_console = api('ClosePseudoConsole', None, w.HANDLE)
initialize = api('InitializeProcThreadAttributeList', w.BOOL, pointer, w.DWORD, w.DWORD, c.POINTER(c.c_size_t))
update = api('UpdateProcThreadAttribute', w.BOOL, pointer, w.DWORD, c.c_size_t, pointer, c.c_size_t, pointer, pointer)
delete = api('DeleteProcThreadAttributeList', None, pointer)
create_process = api('CreateProcessW', w.BOOL, w.LPCWSTR, w.LPWSTR, pointer, pointer, w.BOOL,
                     w.DWORD, pointer, w.LPCWSTR, c.POINTER(StartupInfoEx), c.POINTER(ProcessInfo))
close_handle = api('CloseHandle', w.BOOL, w.HANDLE)
wait = api('WaitForSingleObject', w.DWORD, w.HANDLE, w.DWORD)
get_exit_code = api('GetExitCodeProcess', w.BOOL, w.HANDLE, c.POINTER(w.DWORD))
terminate = api('TerminateProcess', w.BOOL, w.HANDLE, w.UINT)

PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE = 0x00020016
EXTENDED_STARTUPINFO_PRESENT = 0x00080000
CREATE_UNICODE_ENVIRONMENT = 0x00000400
STARTF_USESTDHANDLES = 0x00000100
WAIT_TIMEOUT = 258


def check(result):
    if not result:
        raise c.WinError(c.get_last_error())


def check_hresult(result):
    if result < 0:
        raise OSError(f'ConPTY HRESULT 0x{result & 0xffffffff:08x}')


class Terminal:
    def __init__(self, args, env, cwd, columns, rows):
        self.output = queue.Queue()
        self.pending = None
        self.console = w.HANDLE()
        with ExitStack() as pipes:
            input_read, self.input = os.pipe()
            pipes.callback(os.close, input_read)
            output_read, output_write = os.pipe()
            pipes.callback(os.close, output_write)
            try:
                check_hresult(create_console(Coord(columns, rows), msvcrt.get_osfhandle(input_read),
                                             msvcrt.get_osfhandle(output_write), 0, c.byref(self.console)))
                # Windows may send output while starting and closing the console.
                self.reader = threading.Thread(target=self.drain, args=(output_read,), daemon=True)
                self.reader.start()
                self.process = self.launch(args, env, cwd)
            except BaseException:
                os.close(self.input)
                if self.console:
                    # Drop our copy of the writer before closing ConPTY.
                    pipes.close()
                    close_console(self.console)
                    self.reader.join(timeout=5)
                else:
                    os.close(output_read)
                raise
        atexit.register(self.close)

    def launch(self, args, env, cwd):
        size = c.c_size_t()
        initialize(None, 1, 0, c.byref(size))
        attributes = c.create_string_buffer(size.value)
        check(initialize(attributes, 1, 0, c.byref(size)))
        try:
            check(update(attributes, 0, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, self.console,
                         c.sizeof(w.HANDLE), None, None))
            info = StartupInfoEx()
            info.startup.cb = c.sizeof(info)
            # With the flag and null handles, Windows supplies ConPTY's handles
            # instead of copying the host's redirected CI pipes.
            info.startup.flags = STARTF_USESTDHANDLES
            info.attributes = c.addressof(attributes)
            process = ProcessInfo()
            command = c.create_unicode_buffer(subprocess.list2cmdline(args))
            entries = sorted(env.items(), key=lambda pair: pair[0].upper())
            environment = c.create_unicode_buffer(''.join(f'{name}={value}\0' for name, value in entries) + '\0')
            check(create_process(args[0], command, None, None, False,
                                 EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                                 environment, cwd, c.byref(info), c.byref(process)))
            close_handle(process.thread)
            return process.process
        finally:
            delete(attributes)

    def drain(self, fd):
        try:
            while chunk := os.read(fd, 65536):
                self.output.put(chunk)
        except OSError as exc:
            self.output.put(exc)
        finally:
            os.close(fd)
            self.output.put(b'')

    def ready(self, timeout):
        if self.pending is None:
            try:
                self.pending = self.output.get(timeout=timeout)
            except queue.Empty:
                return False
        return True

    def read(self, size):
        data = self.pending
        if isinstance(data, OSError):
            raise data
        if not data:
            raise OSError('pseudoconsole closed')
        self.pending = data[size:] or None
        return data[:size]

    def send(self, data):
        while data:
            data = data[os.write(self.input, data):]

    def poll(self):
        return self.wait(timeout=0)

    def wait(self, timeout=5000):
        status = wait(self.process, timeout)
        if status == WAIT_TIMEOUT:
            return None
        if status != 0:
            raise c.WinError(c.get_last_error())
        code = w.DWORD()
        check(get_exit_code(self.process, c.byref(code)))
        return code.value

    def close(self):
        atexit.unregister(self.close)
        try:
            if self.poll() is None:
                terminate(self.process, 1)
                wait(self.process, 5000)
        finally:
            close_handle(self.process)
            os.close(self.input)
            close_console(self.console)
            self.reader.join(timeout=5)
