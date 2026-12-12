//! Running and ending the processes the tools, the hooks and credential
//! commands start.

use std::io::{Read, Write};
use std::process::Child;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// What a finished program left: its exit code (none when a signal ended
/// it), stdout and stderr.
pub(crate) type Output = (Option<i32>, String, String);

/// Runs `cmd` in its own process group with `input` on stdin. The pipes are
/// read and written on threads, so a program that ignores stdin or floods
/// stdout cannot block the other. `None` when it outlives `limit`: it and
/// everything it started are then killed.
pub(crate) fn output(
    mut cmd: Command,
    input: &str,
    limit: Duration,
) -> std::io::Result<Option<Output>> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn()?;
    let mut stdin = child.stdin.take().expect("piped");
    let data = input.to_string();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(data.as_bytes());
    });
    let read = |mut pipe: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = pipe.read_to_string(&mut s);
            s
        })
    };
    let out = read(Box::new(child.stdout.take().expect("piped")));
    let err = read(Box::new(child.stderr.take().expect("piped")));
    let started = Instant::now();
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) if started.elapsed() < limit => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                #[cfg(unix)]
                let _ = Command::new("kill")
                    .args(["-KILL", "--", &format!("-{}", child.id())])
                    .stderr(Stdio::null())
                    .status();
                #[cfg(windows)]
                kill_tree(child.id());
                let _ = child.kill();
                let _ = child.wait();
                return Ok(None);
            }
        }
    };
    let _ = writer.join();
    Ok(Some((
        code,
        out.join().unwrap_or_default(),
        err.join().unwrap_or_default(),
    )))
}

/// SIGTERM to the whole process group, then SIGKILL after a second, so
/// programs get a chance to clean up.
pub fn kill(child: &mut Child) {
    #[cfg(unix)]
    {
        let group = format!("-{}", child.id());
        let signal = |sig: &str| {
            let _ = Command::new("kill")
                .args([sig, "--", &group])
                .stderr(Stdio::null())
                .status();
        };
        signal("-TERM");
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline && !matches!(child.try_wait(), Ok(Some(_))) {
            std::thread::sleep(Duration::from_millis(20));
        }
        // Children that ignored TERM, or outlived the shell, still hold the group.
        signal("-KILL");
    }
    #[cfg(windows)]
    kill_tree(child.id());
    let _ = child.kill();
}

/// Windows: ends a process and everything it started.
#[cfg(windows)]
pub(crate) fn kill_tree(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}
