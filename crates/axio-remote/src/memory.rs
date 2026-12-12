//! A blocking duplex for the fake host and driver tests.

use crate::Conn;
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

const CAPACITY: usize = 2 * axio_protocol::MAX_FRAME;

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    write_timeout: Duration,
}

#[derive(Default)]
struct State {
    buffers: [VecDeque<u8>; 2],
    closed: bool,
}

struct End {
    shared: Arc<Shared>,
    side: usize,
}

impl End {
    fn shutdown(&self) {
        self.shared.state.lock().unwrap().closed = true;
        self.shared.changed.notify_all();
    }
}

impl Drop for End {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Clone)]
pub struct Pipe(Arc<End>);

pub fn pipe() -> (Pipe, Pipe) {
    pipe_with_timeout(Duration::from_secs(2))
}

fn pipe_with_timeout(write_timeout: Duration) -> (Pipe, Pipe) {
    let shared = Arc::new(Shared {
        state: Mutex::new(State::default()),
        changed: Condvar::new(),
        write_timeout,
    });
    (
        Pipe(Arc::new(End {
            shared: Arc::clone(&shared),
            side: 0,
        })),
        Pipe(Arc::new(End { shared, side: 1 })),
    )
}

impl Read for Pipe {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let shared = &self.0.shared;
        let side = self.0.side;
        let state = shared.state.lock().unwrap();
        let mut state = shared
            .changed
            .wait_while(state, |state| {
                state.buffers[side].is_empty() && !state.closed
            })
            .unwrap();
        let source = &mut state.buffers[side];
        let count = source.len().min(bytes.len());
        for (byte, next) in bytes.iter_mut().zip(source.drain(..count)) {
            *byte = next;
        }
        shared.changed.notify_all();
        Ok(count)
    }
}

impl Write for Pipe {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let shared = &self.0.shared;
        let peer = 1 - self.0.side;
        let state = shared.state.lock().unwrap();
        let (mut state, wait) = shared
            .changed
            .wait_timeout_while(state, shared.write_timeout, |state| {
                !state.closed && state.buffers[peer].len() == CAPACITY
            })
            .unwrap();
        if state.closed {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if wait.timed_out() && state.buffers[peer].len() == CAPACITY {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let target = &mut state.buffers[peer];
        let count = bytes.len().min(CAPACITY - target.len());
        target.extend(&bytes[..count]);
        shared.changed.notify_all();
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Conn for Pipe {
    fn try_clone(&self) -> Result<Box<dyn Conn>, String> {
        Ok(Box::new(self.clone()))
    }

    fn shutdown(&self) {
        self.0.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, thread};

    #[test]
    fn a_full_pipe_waits_for_a_reader_and_wakes_when_space_opens() {
        let (mut writer, mut reader) = pipe();
        writer.write_all(&vec![b'x'; CAPACITY]).unwrap();
        thread::scope(|scope| {
            let (started, start) = mpsc::channel();
            let (done, completed) = mpsc::channel();
            scope.spawn(move || {
                started.send(()).unwrap();
                done.send(writer.write(b"y")).unwrap();
            });
            start.recv().unwrap();
            let early = completed.recv_timeout(Duration::from_millis(50));
            let mut byte = [0];
            reader.read_exact(&mut byte).unwrap();
            assert_eq!(byte, [b'x']);
            assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
            assert_eq!(
                completed
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap()
                    .unwrap(),
                1
            );
        });
    }

    #[test]
    fn a_full_pipe_can_time_out_without_closing() {
        let (mut writer, mut reader) = pipe_with_timeout(Duration::ZERO);
        writer.write_all(&vec![b'x'; CAPACITY]).unwrap();
        assert_eq!(
            writer.write(b"y").unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        reader.read_exact(&mut [0]).unwrap();
        assert_eq!(writer.write(b"y").unwrap(), 1);
    }
}
