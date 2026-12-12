use super::Error;
use serde_json::Value;
use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_PENDING_REQUESTS: usize = 16;
const WRITE_QUEUE_CAPACITY: usize = 2 * MAX_PENDING_REQUESTS + 1;
const WRITE_QUEUE_WAIT: Duration = Duration::from_millis(250);
const EXIT_POLL: Duration = Duration::from_millis(25);
const EXIT_DRAIN: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessExit {
    pub success: bool,
    pub code: Option<i32>,
}

pub trait AgentProcess: Send {
    fn try_wait(&mut self) -> io::Result<Option<ProcessExit>>;
    fn terminate(&mut self);
}

struct CommandProcess(Child);

impl AgentProcess for CommandProcess {
    fn try_wait(&mut self) -> io::Result<Option<ProcessExit>> {
        Ok(self.0.try_wait()?.map(|status| ProcessExit {
            success: status.success(),
            code: status.code(),
        }))
    }

    fn terminate(&mut self) {
        let tree_signalled = terminate_tree(self.0.id());
        if self.0.kill().is_ok() || tree_signalled {
            let _ = self.0.wait();
        } else {
            let _ = self.0.try_wait();
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn terminate_tree(pid: u32) -> bool {
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    let Ok(group @ 2..) = i32::try_from(pid) else {
        return false;
    };
    // The Command adapter places the owned child in its own process group.
    unsafe { kill(-group, 9) == 0 }
}

#[cfg(windows)]
fn terminate_tree(pid: u32) -> bool {
    let Some(root) = std::env::var_os("SystemRoot") else {
        return false;
    };
    // Use the system executable directly. Job Objects would also track children
    // that outlive the original process before shutdown starts.
    Command::new(
        std::path::Path::new(&root)
            .join("System32")
            .join("taskkill.exe"),
    )
    .args(["/T", "/F", "/PID", &pid.to_string()])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .status()
    .is_ok_and(|status| status.success())
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn terminate_tree(_pid: u32) -> bool {
    false
}

struct OwnedProcess(Box<dyn AgentProcess>);

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        self.0.terminate();
    }
}

pub struct SpawnedAgent {
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
    process: OwnedProcess,
}

impl SpawnedAgent {
    pub fn new(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        process: impl AgentProcess + 'static,
    ) -> Self {
        Self {
            reader: Box::new(reader),
            writer: Box::new(writer),
            process: OwnedProcess(Box::new(process)),
        }
    }
}

pub trait SpawnAgent {
    fn spawn(&mut self) -> io::Result<SpawnedAgent>;
}

/// The agent is owned as a process tree. On Linux and macOS it leads its own
/// process group, and dropping the client kills that group. On Windows,
/// dropping runs `taskkill /T /F` on the agent's PID, which misses descendants
/// that a dead intermediate process already orphaned.
impl SpawnAgent for Command {
    fn spawn(&mut self) -> io::Result<SpawnedAgent> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            use std::os::unix::process::CommandExt;
            self.process_group(0);
        }
        let mut child = CommandProcess(
            self.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?,
        );
        match (child.0.stdout.take(), child.0.stdin.take()) {
            (Some(reader), Some(writer)) => Ok(SpawnedAgent::new(reader, writer, child)),
            _ => {
                child.terminate();
                Err(io::Error::other("agent stdio unavailable"))
            }
        }
    }
}

pub(super) enum Inbound {
    Line(Vec<u8>),
    Oversized,
}

enum Input {
    Frame(Inbound),
    ReadEnded(Error),
    WriteFailed(io::Error),
}

pub(super) struct Wire {
    incoming: Receiver<Input>,
    outgoing: Arc<WriteQueue>,
    process: Option<OwnedProcess>,
    exit: Option<ProcessExit>,
    checked_exit_at: Option<Instant>,
    draining: Option<Instant>,
    write_error: Option<io::Error>,
}

impl Wire {
    pub(super) fn connect(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
    ) -> io::Result<Self> {
        Self::start(reader, writer, None)
    }

    pub(super) fn spawned(agent: SpawnedAgent) -> io::Result<Self> {
        Self::start(agent.reader, agent.writer, Some(agent.process))
    }

    fn start(
        reader: impl Read + Send + 'static,
        mut writer: impl Write + Send + 'static,
        process: Option<OwnedProcess>,
    ) -> io::Result<Self> {
        let (read_tx, incoming) = mpsc::sync_channel(4);
        let outgoing = Arc::new(WriteQueue::default());
        let queue = Arc::clone(&outgoing);
        let write_errors = read_tx.clone();
        thread::Builder::new()
            .name("acp-write".into())
            .spawn(move || {
                while let Some(frame) = queue.pop() {
                    if let Err(error) = writer.write_all(&frame).and_then(|()| writer.flush()) {
                        queue.close();
                        let _ = write_errors.send(Input::WriteFailed(error));
                        break;
                    }
                }
            })?;
        let wire = Self {
            incoming,
            outgoing,
            process,
            exit: None,
            checked_exit_at: None,
            draining: None,
            write_error: None,
        };
        thread::Builder::new()
            .name("acp-read".into())
            .spawn(move || {
                let mut reader = BufReader::new(reader);
                loop {
                    match read_frame(&mut reader) {
                        Ok(frame) => {
                            if read_tx.send(Input::Frame(frame)).is_err() {
                                break;
                            }
                        }
                        Err(error) => {
                            let _ = read_tx.send(Input::ReadEnded(error));
                            break;
                        }
                    }
                }
            })?;
        Ok(wire)
    }

    pub(super) fn send(&mut self, message: &Value, wait: Duration) -> Result<(), Error> {
        let mut frame = EncodedFrame(Vec::new());
        // Serializing a JSON value can fail here only when the bounded writer refuses it.
        serde_json::to_writer(&mut frame, message).map_err(|_| Error::LineTooLong)?;
        frame.0.push(b'\n');
        match self.outgoing.push(frame.0, wait.min(WRITE_QUEUE_WAIT)) {
            Err(Error::Closed) => Err(self.exit_error(Error::Closed)),
            result => result,
        }
    }

    pub(super) fn receive(&mut self, wait: Duration) -> Result<Option<Inbound>, Error> {
        let started = Instant::now();
        loop {
            if self.process.is_some()
                && self.exit.is_none()
                && self
                    .checked_exit_at
                    .is_none_or(|checked| checked.elapsed() >= EXIT_POLL)
            {
                self.observe_exit()?;
            }
            let remaining = wait.saturating_sub(started.elapsed());
            let grace = self.draining.map_or(Duration::MAX, |since| {
                EXIT_DRAIN.saturating_sub(since.elapsed())
            });
            if grace.is_zero() {
                return Err(self.exit_error(Error::Closed));
            }
            let mut slice = remaining.min(grace);
            if self.exit.is_none()
                && let Some(checked) = self.checked_exit_at
            {
                slice = slice.min(EXIT_POLL.saturating_sub(checked.elapsed()));
            }
            match self.incoming.recv_timeout(slice) {
                Ok(Input::Frame(frame)) => return Ok(Some(frame)),
                Ok(Input::ReadEnded(error)) => return Err(self.exit_error(error)),
                Ok(Input::WriteFailed(error)) => {
                    self.write_error = Some(error);
                    self.draining.get_or_insert_with(Instant::now);
                }
                Err(RecvTimeoutError::Disconnected) => return Err(self.exit_error(Error::Closed)),
                Err(RecvTimeoutError::Timeout) if started.elapsed() >= wait => return Ok(None),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn observe_exit(&mut self) -> io::Result<()> {
        if self.exit.is_none()
            && let Some(process) = &mut self.process
        {
            self.checked_exit_at = Some(Instant::now());
            if let Some(exit) = process.0.try_wait()? {
                self.exit = Some(exit);
                // Stdout may lag behind the process exit or remain open in a descendant.
                self.draining.get_or_insert_with(Instant::now);
            }
        }
        Ok(())
    }

    fn exit_error(&mut self, fallback: Error) -> Error {
        let _ = self.observe_exit();
        match self.exit {
            Some(exit) if !exit.success => Error::ChildCrashed(exit),
            _ => self.write_error.take().map_or(fallback, Error::Io),
        }
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        self.outgoing.close();
    }
}

#[derive(Default)]
struct WriteQueue {
    state: Mutex<WriteState>,
    changed: Condvar,
}

#[derive(Default)]
struct WriteState {
    frames: VecDeque<Vec<u8>>,
    closed: bool,
}

impl WriteQueue {
    fn push(&self, frame: Vec<u8>, wait: Duration) -> Result<(), Error> {
        let (mut state, _) = self
            .changed
            .wait_timeout_while(
                self.state.lock().expect("ACP writer queue"),
                wait,
                |state| !state.closed && state.frames.len() >= WRITE_QUEUE_CAPACITY,
            )
            .expect("ACP writer queue");
        if state.closed {
            return Err(Error::Closed);
        }
        if state.frames.len() >= WRITE_QUEUE_CAPACITY {
            return Err(Error::Backpressure);
        }
        state.frames.push_back(frame);
        self.changed.notify_all();
        Ok(())
    }

    fn pop(&self) -> Option<Vec<u8>> {
        let mut state = self
            .changed
            .wait_while(self.state.lock().expect("ACP writer queue"), |state| {
                !state.closed && state.frames.is_empty()
            })
            .expect("ACP writer queue");
        let frame = state.frames.pop_front();
        self.changed.notify_all();
        frame
    }

    fn close(&self) {
        let mut state = self.state.lock().expect("ACP writer queue");
        state.closed = true;
        state.frames.clear();
        self.changed.notify_all();
    }
}

fn read_frame(reader: &mut impl BufRead) -> Result<Inbound, Error> {
    let mut frame = Some(Vec::new());
    loop {
        let bytes = match reader.fill_buf() {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if bytes.is_empty() {
            return Err(Error::UnexpectedEof {
                partial: frame.as_ref().is_none_or(|bytes| !bytes.is_empty()),
            });
        }
        let newline = bytes.iter().position(|&b| b == b'\n');
        let len = newline.unwrap_or(bytes.len());
        if let Some(buffer) = &mut frame {
            if buffer.len() + len > MAX_LINE_BYTES {
                frame = None;
            } else {
                buffer.extend_from_slice(&bytes[..len]);
            }
        }
        reader.consume(len + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(frame.map_or(Inbound::Oversized, Inbound::Line));
        }
    }
}

struct EncodedFrame(Vec<u8>);

impl Write for EncodedFrame {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_LINE_BYTES - self.0.len() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_drain_is_bounded_even_when_frames_remain_ready() {
        let (tx, rx) = mpsc::channel();
        tx.send(Input::Frame(Inbound::Line(b"{}".to_vec())))
            .unwrap();
        let mut wire = Wire {
            incoming: rx,
            outgoing: Arc::default(),
            process: None,
            exit: Some(ProcessExit {
                success: false,
                code: Some(9),
            }),
            checked_exit_at: None,
            draining: Some(Instant::now() - EXIT_DRAIN),
            write_error: None,
        };
        assert!(matches!(
            wire.receive(Duration::ZERO),
            Err(Error::ChildCrashed(_))
        ));
    }
}
