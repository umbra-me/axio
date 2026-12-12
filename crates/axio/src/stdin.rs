//! Reading a prompt from stdin for `-p` and piped runs.

/// Whether stdin has input (or its end) within `wait`. A pipe nobody writes
/// to, such as an open socket from a task runner, would otherwise block a
/// read forever.
#[cfg(not(any(unix, windows)))]
pub fn input_within(_wait: std::time::Duration) -> bool {
    true
}

/// Anonymous and named Windows pipes can be peeked without consuming bytes.
#[cfg(windows)]
pub fn input_within(wait: std::time::Duration) -> bool {
    use std::ffi::c_void;
    use std::os::windows::io::{AsRawHandle, RawHandle};
    use std::ptr::null_mut;
    use std::time::{Duration, Instant};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileType(handle: RawHandle) -> u32;
        fn PeekNamedPipe(
            pipe: RawHandle,
            buffer: *mut c_void,
            buffer_size: u32,
            read: *mut u32,
            available: *mut u32,
            message_left: *mut u32,
        ) -> i32;
    }

    const FILE_TYPE_PIPE: u32 = 3;
    let stdin = std::io::stdin().lock();
    let handle = stdin.as_raw_handle();
    // SAFETY: The lock holds the standard input handle for the full probe.
    if unsafe { GetFileType(handle) } != FILE_TYPE_PIPE {
        return true;
    }
    let start = Instant::now();
    loop {
        let mut available = 0;
        // SAFETY: Only the byte count is requested; its pointer is writable.
        let ok = unsafe {
            PeekNamedPipe(
                handle,
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        };
        // A closed pipe makes the next read return EOF. Other errors belong
        // to the caller's normal read path.
        if ok == 0 || available != 0 {
            return true;
        }
        let remaining = wait.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

/// Whether stdin has input (or its end) within `wait`. A pipe nobody writes
/// to, such as an open socket from a task runner, would otherwise block a
/// read forever.
#[cfg(unix)]
pub fn input_within(wait: std::time::Duration) -> bool {
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    #[cfg(target_os = "linux")]
    type Nfds = std::ffi::c_ulong;
    #[cfg(not(target_os = "linux"))]
    type Nfds = std::ffi::c_uint;
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, nfds: Nfds, timeout: i32) -> i32;
    }
    const POLLIN: i16 = 1;
    let mut fd = PollFd {
        fd: 0,
        events: POLLIN,
        revents: 0,
    };
    let ms = i32::try_from(wait.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: one valid pollfd for the length of the call.
    unsafe { poll(&mut fd, 1, ms) > 0 }
}
