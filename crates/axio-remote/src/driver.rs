use crate::{Client, Command, Event, Input, Output, Store};
use axio_protocol::{Frame, FrameError, decode, encode, read_line};
use std::collections::VecDeque;
use std::fmt;
use std::io::{BufReader, Read, Write};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Endpoint {
    pub computer: String,
    pub address: String,
}

pub trait Transport: Send + Sync {
    /// Connect with a bounded wait so the driver can process foreground changes.
    fn connect(&self, to: &Endpoint) -> Result<Box<dyn Conn>, String>;
}

pub trait Conn: Read + Write + Send {
    fn try_clone(&self) -> Result<Box<dyn Conn>, String>;
    /// Interrupt blocked reads on all handles for this connection.
    fn shutdown(&self);
}

enum Message {
    Command(Command),
    Frame(u64, Frame),
    ReaderDown(u64, String),
    UnsupportedVersion(u64, u32),
    Shutdown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DriverClosed;

impl fmt::Display for DriverClosed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("remote driver closed")
    }
}

impl std::error::Error for DriverClosed {}

pub struct Driver {
    send: mpsc::Sender<Message>,
    events: mpsc::Receiver<Event>,
    client: Arc<Mutex<Client>>,
    worker: Option<JoinHandle<()>>,
}

impl Driver {
    pub fn spawn(
        client: Client,
        endpoint: Endpoint,
        transport: impl Transport + 'static,
        store: Option<Store>,
    ) -> Self {
        let client = Arc::new(Mutex::new(client));
        let (send, recv) = mpsc::channel();
        let (emit, events) = mpsc::channel();
        let worker = {
            let client = Arc::clone(&client);
            let send = send.clone();
            thread::spawn(move || {
                DriverLoop {
                    endpoint,
                    transport: &transport,
                    store,
                    emit,
                    send,
                    client,
                    start: Instant::now(),
                    generation: 0,
                    link: None,
                    wake: None,
                }
                .run(recv);
            })
        };
        Self {
            send,
            events,
            client,
            worker: Some(worker),
        }
    }

    pub fn command(&self, command: Command) -> Result<(), DriverClosed> {
        self.send
            .send(Message::Command(command))
            .map_err(|_| DriverClosed)
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<Event, mpsc::RecvTimeoutError> {
        self.events.recv_timeout(timeout)
    }

    /// Read or clone the latest view while the reducer is idle.
    pub fn inspect<T>(&self, read: impl FnOnce(&Client) -> T) -> T {
        read(&self.client.lock().unwrap())
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        let _ = self.send.send(Message::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Link {
    writer: Box<dyn Conn>,
    reader: Option<JoinHandle<()>>,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.writer.shutdown();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

struct DriverLoop<'a> {
    endpoint: Endpoint,
    transport: &'a dyn Transport,
    store: Option<Store>,
    emit: mpsc::Sender<Event>,
    send: mpsc::Sender<Message>,
    client: Arc<Mutex<Client>>,
    start: Instant,
    generation: u64,
    link: Option<Link>,
    wake: Option<u64>,
}

impl DriverLoop<'_> {
    fn run(mut self, recv: mpsc::Receiver<Message>) {
        loop {
            let message = if let Some(wake) = self.wake {
                recv.recv_timeout(Duration::from_millis(wake.saturating_sub(self.now())))
            } else {
                recv.recv()
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
            };

            match message {
                Ok(Message::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.deliver(Input::Command(Command::Background));
                    return;
                }
                _ => self.deliver(Input::Tick(self.now())),
            }
            match message {
                Ok(Message::Command(command)) => {
                    if let Command::Open(session) = &command
                        && let Some(view) = self
                            .store
                            .as_ref()
                            .and_then(|store| store.thread(&self.endpoint.computer, session))
                    {
                        self.deliver(Input::Cached {
                            session: session.clone(),
                            view: Box::new(view),
                        });
                    }
                    self.deliver(Input::Command(command));
                }
                Ok(Message::Frame(generation, frame)) if self.is_current(generation) => {
                    self.deliver(Input::Frame(frame));
                }
                Ok(Message::UnsupportedVersion(generation, version))
                    if self.is_current(generation) =>
                {
                    self.deliver(Input::UnsupportedVersion(version));
                }
                Ok(Message::ReaderDown(generation, error)) if self.is_current(generation) => {
                    self.deliver(Input::TransportDown(error));
                }
                _ => {}
            }
        }
    }

    fn is_current(&self, generation: u64) -> bool {
        self.link.is_some() && generation == self.generation
    }

    fn now(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn deliver(&mut self, input: Input) {
        let outputs = self.client.lock().unwrap().handle(input);
        let mut queue = VecDeque::from(outputs);
        while let Some(output) = queue.pop_front() {
            let follow = match output {
                Output::Connect => {
                    let input = self.open();
                    queue.extend(self.client.lock().unwrap().handle(Input::Tick(self.now())));
                    Some(input)
                }
                Output::Disconnect => {
                    self.link = None;
                    None
                }
                Output::Send(frame) => {
                    if let Some(link) = &mut self.link
                        && let Err(err) = send_frame(link.writer.as_mut(), &frame)
                    {
                        queue.retain(|output| !matches!(output, Output::Send(_)));
                        Some(Input::TransportDown(err.to_string()))
                    } else {
                        None
                    }
                }
                Output::Event(event) => {
                    let _ = self.emit.send(event);
                    None
                }
                Output::WakeAt(wake) => {
                    self.wake = wake;
                    None
                }
                Output::SaveThread { session, view } => {
                    if let Some(store) = &self.store
                        && let Err(err) =
                            store.write_thread(&self.endpoint.computer, &session, &view)
                    {
                        let _ = self.emit.send(Event::Error(format!("thread cache: {err}")));
                    }
                    None
                }
            };
            if let Some(input) = follow {
                queue.extend(self.client.lock().unwrap().handle(input));
            }
        }
    }

    fn open(&mut self) -> Input {
        let writer = match self.transport.connect(&self.endpoint) {
            Ok(writer) => writer,
            Err(err) => return Input::TransportDown(err),
        };
        let reader = match writer.try_clone() {
            Ok(reader) => reader,
            Err(err) => {
                writer.shutdown();
                return Input::TransportDown(err);
            }
        };
        self.generation += 1;
        let generation = self.generation;
        let send = self.send.clone();
        let reader = thread::spawn(move || read_frames(reader, generation, &send));
        self.link = Some(Link {
            writer,
            reader: Some(reader),
        });
        Input::TransportUp
    }
}

fn send_frame(mut writer: &mut dyn Conn, frame: &Frame) -> Result<(), FrameError> {
    encode(&mut writer, frame)?;
    writer.flush().map_err(FrameError::Io)
}

fn read_frames(reader: Box<dyn Conn>, generation: u64, send: &mpsc::Sender<Message>) {
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    let reason = loop {
        match read_line(&mut reader, &mut line)
            .and_then(|more| more.then(|| decode(&line)).transpose())
        {
            Ok(Some(frame)) => {
                if send.send(Message::Frame(generation, frame)).is_err() {
                    return;
                }
            }
            Ok(None) => break "host closed the connection".into(),
            Err(FrameError::Version(version)) => {
                let _ = send.send(Message::UnsupportedVersion(generation, version));
                return;
            }
            Err(err) => break err.to_string(),
        }
    };
    let _ = send.send(Message::ReaderDown(generation, reason));
}
