//! Terminal input without a terminal library: termios switches modes, a thread
//! reads raw bytes, and `parse` turns them into keys.

pub use axio_core::text::{char_width, clean, clean_value, text_width};
use axio_core::{front_end::InputWake, settings::Notify};
use std::collections::VecDeque;
use std::io::{self, IsTerminal, Read, Write};
use std::path::Path;
#[cfg(not(any(
    all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "x86",
            target_arch = "arm",
            target_arch = "riscv64"
        )
    ),
    target_os = "macos",
    windows
)))]
use std::process::Stdio;
use std::process::{Command, ExitStatus};
#[cfg(not(any(
    all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "x86",
            target_arch = "arm",
            target_arch = "riscv64"
        )
    ),
    target_os = "macos",
    windows
)))]
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, Thread};
use std::time::Duration;

/// How long a lone Escape waits for the rest of an escape sequence.
const ESC_WAIT: Duration = Duration::from_millis(30);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    AltEnter,
    /// Shift+Enter, told apart from Alt+Enter only under the kitty protocol.
    ShiftEnter,
    Backspace,
    AltBackspace,
    Delete,
    Left,
    Right,
    WordLeft,
    WordRight,
    Up,
    Down,
    Home,
    End,
    Esc,
    Paste(String),
    Ctrl(char),
    /// Tab, distinct from Ctrl+I when the terminal speaks the kitty protocol.
    Tab,
    /// Shift+Tab.
    BackTab,
    Focus(bool),
    /// A sequence axio has no use for, such as an F-key.
    Other,
}

/// Reads one key, pulling bytes from `next` (which waits up to the given time
/// and returns `None` when nothing arrived).
fn parse(next: &mut dyn FnMut(Option<Duration>) -> Option<u8>, esc_wait: Duration) -> Option<Key> {
    let b = next(None)?;
    Some(match b {
        0x1b => escape(next, esc_wait),
        0x00..=0x1f | 0x7f => control(b),
        _ => Key::Char(utf8(b, next)),
    })
}

/// A control byte, the way a terminal without the kitty protocol sends
/// Ctrl+letter. The kitty path maps Ctrl+letter here too, so the keys keep
/// one meaning either way.
fn control(b: u8) -> Key {
    match b {
        b'\r' | b'\n' => Key::Enter,
        0x7f | 0x08 => Key::Backspace,
        0x02 => Key::Left,
        0x06 => Key::Right,
        0x10 => Key::Up,
        0x0e => Key::Down,
        0x01 => Key::Home,
        0x05 => Key::End,
        _ => Key::Ctrl((b + b'a' - 1) as char),
    }
}

fn utf8(first: u8, next: &mut dyn FnMut(Option<Duration>) -> Option<u8>) -> char {
    let extra = match first {
        0xc0..=0xdf => 1,
        0xe0..=0xef => 2,
        0xf0..=0xf7 => 3,
        _ => 0,
    };
    let mut bytes = vec![first];
    for _ in 0..extra {
        match next(Some(ESC_WAIT)) {
            Some(b) => bytes.push(b),
            None => break,
        }
    }
    std::str::from_utf8(&bytes)
        .ok()
        .and_then(|s| s.chars().next())
        .unwrap_or('\u{fffd}')
}

fn escape(next: &mut dyn FnMut(Option<Duration>) -> Option<u8>, esc_wait: Duration) -> Key {
    let Some(b) = next(Some(esc_wait)) else {
        return Key::Esc;
    };
    match b {
        b'[' => csi(next),
        b'O' => match next(Some(ESC_WAIT)) {
            Some(b'A') => Key::Up,
            Some(b'B') => Key::Down,
            Some(b'C') => Key::Right,
            Some(b'D') => Key::Left,
            Some(b'H') => Key::Home,
            Some(b'F') => Key::End,
            _ => Key::Other,
        },
        b'\r' | b'\n' => Key::AltEnter,
        b'b' => Key::WordLeft,
        b'f' => Key::WordRight,
        0x7f => Key::AltBackspace,
        // A second Esc is still Esc; anything else (Alt+key) is not.
        0x1b => Key::Esc,
        _ => Key::Other,
    }
}

fn csi(next: &mut dyn FnMut(Option<Duration>) -> Option<u8>) -> Key {
    let mut params = String::new();
    let fin = loop {
        match next(Some(ESC_WAIT)) {
            Some(b @ 0x40..=0x7e) => break b,
            Some(b) => params.push(b as char),
            None => return Key::Other,
        }
    };
    match (params.as_str(), fin) {
        (_, b'A') => Key::Up,
        (_, b'B') => Key::Down,
        ("1;3" | "1;5", b'C') => Key::WordRight,
        ("1;3" | "1;5", b'D') => Key::WordLeft,
        (_, b'C') => Key::Right,
        (_, b'D') => Key::Left,
        (_, b'H') | ("1" | "7", b'~') => Key::Home,
        (_, b'F') | ("4" | "8", b'~') => Key::End,
        ("3", b'~') => Key::Delete,
        ("200", b'~') => paste(next),
        ("", b'Z') => Key::BackTab,
        (params, b'u') => kitty_key(params),
        ("", b'I') => Key::Focus(true),
        ("", b'O') => Key::Focus(false),
        // F-keys and the like: never a stop.
        _ => Key::Other,
    }
}

/// Kitty keyboard protocol, flags 1: `CSI <code> ; <mods> u`.
/// `mods` is `1 + shift + 2*alt + 4*ctrl`. Unmodified Enter, Tab and
/// Backspace stay legacy bytes, so only the ambiguous forms arrive here.
fn kitty_key(params: &str) -> Key {
    let mut parts = params.split(';');
    let Some(code) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
        return Key::Other;
    };
    let Some((bits, release)) = kitty_mods(parts.next()) else {
        return Key::Other;
    };
    if release {
        return Key::Other;
    }
    let shift = bits & 1 != 0;
    let alt = bits & 2 != 0;
    let ctrl = bits & 4 != 0;
    match (code, shift, alt, ctrl) {
        (27, false, false, false) => Key::Esc,
        (13, _, true, false) => Key::AltEnter,
        (13, true, false, false) => Key::ShiftEnter,
        (13, false, false, false) => Key::Enter,
        (9, true, _, false) => Key::BackTab,
        (9, false, false, false) => Key::Tab,
        (127 | 8, _, true, false) => Key::AltBackspace,
        (127 | 8, false, false, false) => Key::Backspace,
        (98, false, true, false) => Key::WordLeft,
        (102, false, true, false) => Key::WordRight,
        (n @ 97..=122, false, false, true) => control((n - 96) as u8),
        _ => Key::Other,
    }
}

/// Modifier bits (the `1 + …` value, minus one) and whether this is a key
/// release. A release is ignored so a key is not handled twice.
fn kitty_mods(field: Option<&str>) -> Option<(u32, bool)> {
    let Some(field) = field else {
        return Some((0, false));
    };
    let mut sub = field.split(':');
    let mods: u32 = match sub.next().unwrap_or("") {
        "" => 1,
        s => s.parse().ok()?,
    };
    let release = sub.next() == Some("3");
    Some((mods.saturating_sub(1), release))
}

/// Bracketed paste: everything up to ESC [ 2 0 1 ~ is literal text.
fn paste(next: &mut dyn FnMut(Option<Duration>) -> Option<u8>) -> Key {
    const END: &[u8] = b"\x1b[201~";
    let mut bytes = Vec::new();
    while let Some(b) = next(Some(Duration::from_millis(500))) {
        bytes.push(b);
        if bytes.ends_with(END) {
            bytes.truncate(bytes.len() - END.len());
            break;
        }
    }
    Key::Paste(
        String::from_utf8_lossy(&bytes)
            .replace("\r\n", "\n")
            .replace('\r', "\n"),
    )
}

/// Recognize the legacy and kitty Ctrl-G terminators before the next read.
fn compose_in(bytes: &[u8], prefix: &mut usize) -> bool {
    const KITTY: &[u8] = b"\x1b[103;";
    let mut found = false;
    for &b in bytes {
        match (*prefix, b) {
            (_, 0x07) => {
                found = true;
                *prefix = 0;
            }
            (2, b'0' | b'+') => {}
            (i, b' '..=b'?') if i == KITTY.len() => {}
            (i, b'u') if i == KITTY.len() => {
                found = true;
                *prefix = 0;
            }
            (i, b) if KITTY.get(i) == Some(&b) => *prefix += 1,
            (_, b'\x1b') => *prefix = 1,
            _ => *prefix = 0,
        }
    }
    found
}

const READING: usize = usize::MAX;
const STOP: usize = usize::MAX - 1;

fn next_chunk(chunk: usize) -> usize {
    (chunk + 1) & (usize::MAX >> 1)
}

/// Keys from the terminal, read by a background thread so a running turn can
/// still notice Escape and Ctrl-C.
pub struct Keys {
    rx: Receiver<Vec<u8>>,
    reader: Option<(Thread, Arc<AtomicUsize>)>,
    chunk: usize,
    pending: VecDeque<u8>,
    focused: bool,
    wake: Arc<Mutex<Option<InputWake>>>,
    /// Keys typed during a turn, replayed into the next prompt.
    typed_ahead: VecDeque<Key>,
    /// Lines sent with Enter during a turn, for the model mid-turn.
    steered: Vec<String>,
    /// Lines sent with Alt+Enter during a turn, each for a turn of its own.
    follow_ups: Vec<String>,
    /// Up pressed during a turn with nothing typed: take back a follow-up.
    recalls: usize,
    /// Follow-ups taken back with Up, in queue order: the start of what is
    /// typed. Kept apart from `typed_ahead`, which Esc clears and a question
    /// reads, so the text is never lost or taken as an answer.
    recalled: Vec<String>,
    /// Follow-ups already queued, which Up can take back.
    pub queued: usize,
}

impl Keys {
    pub fn spawn() -> Keys {
        let (tx, rx) = channel();
        let wake = Arc::new(Mutex::new(None::<InputWake>));
        let reader_wake = wake.clone();
        let parked_at = Arc::new(AtomicUsize::new(READING));
        let reader_parked_at = parked_at.clone();
        let reader = thread::spawn(move || {
            let mut stdin = io::stdin();
            let mut buf = [0u8; 256];
            let mut prefix = 0;
            let mut chunk = 0;
            while let Ok(n) = stdin.read(&mut buf) {
                let bytes = &buf[..n];
                chunk = next_chunk(chunk);
                let paused = compose_in(bytes, &mut prefix);
                // Earlier chunks can still be queued. Only the consumer of
                // this chunk can hand stdin to the editor or resume the reader.
                if paused
                    && reader_parked_at
                        .compare_exchange(READING, chunk, Ordering::Relaxed, Ordering::Relaxed)
                        .is_err()
                {
                    break;
                }
                if n == 0 || tx.send(bytes.to_vec()).is_err() {
                    break;
                }
                if (paused
                    || bytes
                        .iter()
                        .any(|b| matches!(b, b'\r' | b'\n' | 0x1b | 0x03)))
                    && let Some(wake) = &*reader_wake.lock().unwrap()
                {
                    wake();
                }
                if paused {
                    loop {
                        match reader_parked_at.load(Ordering::Relaxed) {
                            STOP => return,
                            READING => break,
                            _ => thread::park(),
                        }
                    }
                }
            }
        });
        Keys {
            rx,
            reader: Some((reader.thread().clone(), parked_at)),
            chunk: 0,
            pending: VecDeque::new(),
            focused: true,
            wake,
            typed_ahead: VecDeque::new(),
            steered: Vec::new(),
            follow_ups: Vec::new(),
            recalls: 0,
            recalled: Vec::new(),
            queued: 0,
        }
    }

    pub fn set_input_waker(&mut self, wake: Option<InputWake>) {
        *self.wake.lock().unwrap() = wake;
    }

    #[inline(never)]
    fn resume_reader(&self) {
        if let Some((thread, parked_at)) = &self.reader
            && parked_at.load(Ordering::Relaxed) == self.chunk
        {
            parked_at.store(READING, Ordering::Relaxed);
            thread.unpark();
        }
    }

    pub fn can_compose(&self) -> bool {
        self.reader
            .as_ref()
            .is_some_and(|(_, parked_at)| parked_at.load(Ordering::Relaxed) == self.chunk)
    }

    fn received(&mut self, bytes: Vec<u8>) {
        self.chunk = next_chunk(self.chunk);
        self.pending = bytes.into();
    }

    fn refill(&mut self, wait: Option<Duration>) -> Option<()> {
        if self.pending.is_empty() {
            self.resume_reader();
            let bytes = match wait {
                None => self.rx.recv().ok(),
                Some(d) if d.is_zero() => self.rx.try_recv().ok(),
                Some(d) => self.rx.recv_timeout(d).ok(),
            }?;
            self.received(bytes);
        }
        Some(())
    }

    fn byte(&mut self, wait: Option<Duration>) -> Option<u8> {
        self.refill(wait)?;
        self.pending.pop_front()
    }

    fn read_key(&mut self, wait: Duration) -> Option<Key> {
        let key = parse(&mut |w| self.byte(w), wait)?;
        if let Key::Focus(focused) = key {
            self.focused = focused;
            return Some(Key::Other);
        }
        Some(key)
    }

    /// Apply focus events already queued by the reader before sending a notice.
    /// Save other input for the prompt or dialog that will receive it.
    pub fn unfocused(&mut self) -> bool {
        while self.refill(Some(Duration::ZERO)).is_some() {
            if let Some(key) = self.read_key(ESC_WAIT)
                && key != Key::Other
            {
                self.typed_ahead.push_back(key);
            }
        }
        !self.focused
    }

    /// The next key, or `Some(None)` if none arrives within `wait`. `None`
    /// means stdin closed.
    pub fn next_for(&mut self, wait: Duration) -> Option<Option<Key>> {
        if let Some(k) = self.typed_ahead.pop_front() {
            return Some(Some(k));
        }
        if self.pending.is_empty() {
            self.resume_reader();
            match self.rx.recv_timeout(wait) {
                Ok(bytes) => self.received(bytes),
                Err(RecvTimeoutError::Timeout) => return Some(None),
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
        Some(self.read_key(ESC_WAIT))
    }

    /// Blocks for the next key, typed-ahead keys first; `None` when stdin closed.
    pub fn next(&mut self) -> Option<Key> {
        if let Some(k) = self.typed_ahead.pop_front() {
            return Some(k);
        }
        self.read_key(ESC_WAIT)
    }

    /// The next key if one arrives within `wait`.
    pub fn next_within(&mut self, wait: Duration) -> Option<Key> {
        if let Some(k) = self.typed_ahead.pop_front() {
            return Some(k);
        }
        self.refill(Some(wait))?;
        self.read_key(ESC_WAIT)
    }

    /// During a turn: whether Esc or Ctrl-C was pressed. Other keys are kept
    /// for the next prompt.
    pub fn stop_requested(&mut self) -> bool {
        // Keep the first-byte wait on consoles whose read boundaries aren't
        // covered by the PTY suite. CSI, SS3 and paste still wait for their tails.
        let esc_wait = if cfg!(unix) { Duration::ZERO } else { ESC_WAIT };
        while self.refill(Some(Duration::ZERO)).is_some() {
            match self.read_key(esc_wait) {
                Some(Key::Esc | Key::Ctrl('c')) => {
                    self.typed_ahead.clear();
                    return true;
                }
                Some(key @ (Key::Enter | Key::AltEnter)) => {
                    let start = std::mem::take(&mut self.recalled).join("\n");
                    let line = typed_text(start, self.typed_ahead.drain(..));
                    let sent = match key {
                        Key::Enter => &mut self.steered,
                        _ => &mut self.follow_ups,
                    };
                    if !line.trim().is_empty() {
                        sent.push(line.trim().to_string());
                    }
                }
                Some(Key::Up)
                    if self.typed_ahead.is_empty()
                        && self.queued + self.follow_ups.len() > self.recalls =>
                {
                    self.recalls += 1
                }
                // Once the turn polls again, a read may be in flight. Only
                // Ctrl-G pressed at the prompt can hand stdin to the editor.
                Some(Key::Ctrl('g')) => {}
                Some(k) => self.typed_ahead.push_back(k),
                None => return false,
            }
        }
        false
    }
}

impl Drop for Keys {
    fn drop(&mut self) {
        if let Some((thread, parked_at)) = &self.reader {
            parked_at.store(STOP, Ordering::Relaxed);
            thread.unpark();
        }
    }
}

impl Keys {
    /// What the user has typed so far during this turn.
    pub fn typing(&self) -> String {
        typed_text(self.recalled.join("\n"), self.typed_ahead.iter().cloned())
    }

    /// Lines the user sent with Enter while a turn ran.
    pub fn take_steered(&mut self) -> Vec<String> {
        std::mem::take(&mut self.steered)
    }

    /// Lines the user queued with Alt+Enter while a turn ran.
    pub fn take_follow_ups(&mut self) -> Vec<String> {
        std::mem::take(&mut self.follow_ups)
    }

    /// How many times Up was pressed during the turn with nothing typed.
    pub fn take_recalls(&mut self) -> usize {
        std::mem::take(&mut self.recalls)
    }

    /// A follow-up taken back with Up: it goes before what is typed, and
    /// before any taken back earlier, since those came later in the queue.
    pub fn recall(&mut self, text: String) {
        self.recalled.insert(0, text);
    }

    /// The follow-ups taken back with Up and not sent again, in queue order.
    pub fn take_recalled(&mut self) -> Vec<String> {
        std::mem::take(&mut self.recalled)
    }
}

#[cfg(test)]
impl Keys {
    /// Keys fed from a channel instead of stdin.
    pub fn for_test() -> (std::sync::mpsc::Sender<Vec<u8>>, Keys) {
        let (tx, rx) = channel();
        let keys = Keys {
            rx,
            reader: None,
            chunk: 0,
            focused: true,
            pending: VecDeque::new(),
            wake: Arc::default(),
            typed_ahead: VecDeque::new(),
            steered: Vec::new(),
            follow_ups: Vec::new(),
            recalls: 0,
            recalled: Vec::new(),
            queued: 0,
        };
        (tx, keys)
    }
}

/// The text a run of keys types after `s`, applying backspaces.
fn typed_text(mut s: String, keys: impl Iterator<Item = Key>) -> String {
    for k in keys {
        match k {
            Key::Char(c) => s.push(c),
            Key::Paste(p) => s.push_str(&p),
            Key::AltEnter | Key::ShiftEnter => s.push('\n'),
            Key::Backspace => {
                s.pop();
            }
            _ => {}
        }
    }
    s
}

/// `stty` remains only where the `termios` layout is not spelled out below.
#[cfg(not(any(
    all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "x86",
            target_arch = "arm",
            target_arch = "riscv64"
        )
    ),
    target_os = "macos",
    windows
)))]
fn stty(args: &[&str]) -> Option<String> {
    let out = Command::new("stty")
        .args(args)
        .stdin(Stdio::inherit())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(not(any(
    all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "x86",
            target_arch = "arm",
            target_arch = "riscv64"
        )
    ),
    target_os = "macos",
    windows
)))]
static SAVED: OnceLock<String> = OnceLock::new();

/// Write one terminal message and flush it while holding the same output lock.
#[inline(never)]
pub(crate) fn write_stdout(parts: &[&str]) -> io::Result<()> {
    let mut out = io::stdout().lock();
    for part in parts {
        out.write_all(part.as_bytes())?;
    }
    out.flush()
}

pub enum ProgramStatus {
    Idle,
    Ready,
    Auth,
    Working,
    Permission,
    Question,
    Running,
    Done,
    Error,
    Clear,
}

fn supports_reports(tty: bool, term: Option<&std::ffi::OsStr>) -> bool {
    tty && term != Some(std::ffi::OsStr::new("dumb"))
}

#[cfg(windows)]
use win as mode;

static RAW_ACTIVE: AtomicBool = AtomicBool::new(false);

fn program_report(status: ProgramStatus) -> &'static str {
    use ProgramStatus::*;
    match status {
        Idle => "\x1b]7501;state=idle:app=axio\x1b\\",
        Ready => "\x1b]7501;state=idle:app=axio\x1b\\\x1b]9;4;0;0\x1b\\",
        Auth => "\x1b]7501;state=blocked:app=axio:kind=auth\x1b\\",
        Working => "\x1b]7501;state=working:app=axio\x1b\\\x1b]9;4;3;0\x1b\\",
        Permission => "\x1b]7501;state=blocked:app=axio:kind=permission\x1b\\",
        Question => "\x1b]7501;state=blocked:app=axio:kind=question\x1b\\",
        Running => "\x1b]7501;state=working:app=axio\x1b\\",
        Done => concat!("\x1b]7501;state=done:app=axio\x1b\\", "\x1b]9;4;0;0\x1b\\"),
        Error => "\x1b]7501;state=error:app=axio\x1b\\\x1b]9;4;2;100\x1b\\",
        Clear => concat!("\x1b]7501;state=clear\x1b\\", "\x1b]9;4;0;0\x1b\\"),
    }
}

fn write_report(out: &mut impl Write, report: &str) {
    let _ = out.write_all(b"\x1b[?2026h");
    let _ = out.write_all(report.as_bytes());
    let _ = out.write_all(b"\x1b[?2026l");
    let _ = out.flush();
}

#[inline(never)]
pub fn report_status(enabled: bool, status: ProgramStatus) {
    if enabled {
        write_report(&mut std::io::stdout().lock(), program_report(status));
    }
}

#[inline(never)]
fn sign_resume(pid: u32, time: u64, fields: &str, token: &str) -> String {
    use axio_core::crypto::sha256;
    const HEX: &[u8] = b"0123456789abcdef";
    const PREFIX: &str = "\x1b]7577;";
    let mut sequence = format!("{PREFIX}pid={pid}:time={time}:{fields}");
    let len = sequence.len();
    sequence.push(':');
    sequence.push_str(token);
    let digest = sha256(&sequence.as_bytes()[PREFIX.len()..]);
    sequence.truncate(len);
    sequence.push_str(":mac=");
    for byte in digest {
        sequence.push(HEX[(byte >> 4) as usize] as char);
        sequence.push(HEX[(byte & 15) as usize] as char);
    }
    sequence.push_str("\x1b\\");
    sequence
}

#[inline(never)]
fn resume_text(text: &str) -> Option<String> {
    if text.chars().any(char::is_control) {
        return None;
    }
    Some(axio_core::crypto::base64(text.as_bytes()))
}

fn resume_fields(
    exe: &Path,
    cwd: &Path,
    session: &Path,
    profile: &str,
    flags: &[Option<&str>],
) -> Option<String> {
    if !exe.is_absolute() || !cwd.is_absolute() {
        return None;
    }
    let mut fields = String::from("argv=");
    for arg in [
        exe.to_str()?,
        "--session",
        session.to_str()?,
        "--profile",
        profile,
    ]
    .into_iter()
    .chain(flags.iter().copied().flatten())
    {
        if fields.len() > "argv=".len() {
            fields.push(',');
        }
        fields.push_str(&resume_text(arg)?);
    }
    fields.push_str(":cwd=");
    fields.push_str(&resume_text(cwd.to_str()?)?);
    Some(fields)
}

fn report_resume(token: &str, fields: &str) {
    let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) else {
        return;
    };
    let pid = std::process::id();
    let time = now.as_secs();
    let mut sequence = sign_resume(pid, time, fields, token);
    if sequence.len() > 2048 {
        sequence = sign_resume(pid, time, "clear=1", token);
    }
    write_report(&mut std::io::stdout().lock(), &sequence);
}

/// Character-at-a-time input with signals off, so Ctrl-C reaches the editor
/// as a key. Output processing stays on, so newline still returns the carriage.
pub struct RawMode {
    pub reports: bool,
    token: Option<String>,
}

impl RawMode {
    pub fn enter(token: Option<String>) -> Option<RawMode> {
        activate()?;
        let reports = supports_reports(
            std::io::stdout().is_terminal(),
            std::env::var_os("TERM").as_deref(),
        );
        let token = token.filter(|value| reports && !value.is_empty());
        let panic_token = token.clone();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore(reports, panic_token.as_deref());
            previous(info);
        }));
        Some(RawMode { reports, token })
    }

    pub fn run_editor(&self, command: &mut Command) -> Result<Option<&'static str>, &'static str> {
        let focus = FOCUS_REPORTING.load(Ordering::Relaxed);
        deactivate();
        let error = match editor_status(command) {
            Ok(status) if status.success() => None,
            Ok(_) => Some("editor exited unsuccessfully"),
            Err(_) => Some("could not start the editor"),
        };
        activate().ok_or("could not restore raw terminal mode after the editor")?;
        if focus {
            enable_focus_reporting();
        }
        Ok(error)
    }

    #[inline(never)]
    pub fn resume(
        &self,
        session: Option<&Path>,
        cwd: &Path,
        profile: &str,
        flags: &[Option<&str>],
    ) {
        if let Some(token) = &self.token {
            let fields = session.and_then(|session| {
                resume_fields(&std::env::current_exe().ok()?, cwd, session, profile, flags)
            });
            report_resume(token, fields.as_deref().unwrap_or("clear=1"));
        }
    }
}

fn restore(reports: bool, token: Option<&str>) {
    report_status(reports, ProgramStatus::Clear);
    if let Some(token) = token {
        report_resume(token, "clear=1");
    }
    deactivate();
}

static FOCUS_REPORTING: AtomicBool = AtomicBool::new(false);

fn can_report_focus(tty: bool, term: Option<&std::ffi::OsStr>) -> bool {
    tty && term != Some(std::ffi::OsStr::new("dumb"))
}

#[inline(never)]
pub fn enable_focus_reporting() {
    if !FOCUS_REPORTING.load(Ordering::Relaxed)
        && can_report_focus(
            std::io::stdout().is_terminal(),
            std::env::var_os("TERM").as_deref(),
        )
    {
        FOCUS_REPORTING.store(true, Ordering::Relaxed);
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(b"\x1b[?1004h");
        let _ = out.flush();
    }
}

pub enum Notification {
    Done,
    Permission,
    Question,
}

fn notification(mode: Notify, event: Notification) -> &'static [u8] {
    match (mode, event) {
        (Notify::Off, _) => b"",
        (Notify::Bell, _) => b"\x07",
        (Notify::Osc, Notification::Done) => b"\x1b]777;notify;Axio;Turn finished\x1b\\",
        (Notify::Osc, Notification::Permission) => {
            b"\x1b]777;notify;Axio;Waiting for permission\x1b\\"
        }
        (Notify::Osc, Notification::Question) => {
            b"\x1b]777;notify;Axio;Waiting for an answer\x1b\\"
        }
    }
}

#[inline(never)]
pub fn notify(keys: Option<&mut Keys>, mode: Notify, event: Notification) {
    if mode != Notify::Off
        && FOCUS_REPORTING.load(Ordering::Relaxed)
        && keys.is_some_and(Keys::unfocused)
    {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(notification(mode, event));
        let _ = out.flush();
    }
}

#[inline(never)]
fn activate() -> Option<()> {
    mode::enter()?;
    RAW_ACTIVE.store(true, Ordering::Relaxed);
    let _ = write_stdout(&["\x1b[?2004h\x1b[>1u"]);
    Some(())
}

#[inline(never)]
fn deactivate() {
    if FOCUS_REPORTING.swap(false, Ordering::Relaxed) {
        let _ = std::io::stdout().write_all(b"\x1b[?1004l");
    }
    if RAW_ACTIVE.swap(false, Ordering::Relaxed) {
        // Pop the kitty keyboard flags pushed in activate.
        let _ = write_stdout(&["\x1b[?2004l\x1b[<u"]);
        mode::restore();
    }
}

#[cfg(unix)]
fn editor_status(command: &mut Command) -> io::Result<ExitStatus> {
    unsafe extern "C" {
        fn signal(sig: i32, handler: usize) -> usize;
    }
    extern "C" fn ignore(_: i32) {}
    const SIGINT: i32 = 2;
    const SIGQUIT: i32 = 3;
    // The terminal sends these signals to the foreground process group.
    // Caught handlers are reset on exec, so only axio ignores them.
    let signals = [SIGINT, SIGQUIT];
    // SAFETY: ignore has the signal handler ABI and does no work.
    let old = signals.map(|sig| unsafe { signal(sig, ignore as *const () as usize) });
    let result = command.status();
    for (sig, handler) in signals.into_iter().zip(old) {
        if handler != usize::MAX {
            // SAFETY: signal returned this handler for the same signal.
            unsafe { signal(sig, handler) };
        }
    }
    result
}

#[cfg(windows)]
use win::editor_status;

/// The Windows console through kernel32, without a crate: virtual-terminal
/// input and output (Windows 10 and later) make the console speak the same
/// escape sequences as a Unix terminal, so the key parser and the drawing
/// code work unchanged.
#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::sync::OnceLock;

    type Handle = *mut c_void;
    const STD_INPUT_HANDLE: u32 = -10i32 as u32;
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const ENABLE_PROCESSED_INPUT: u32 = 0x1;
    const ENABLE_LINE_INPUT: u32 = 0x2;
    const ENABLE_ECHO_INPUT: u32 = 0x4;
    const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x200;
    const ENABLE_PROCESSED_OUTPUT: u32 = 0x1;
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x4;
    const CP_UTF8: u32 = 65001;

    #[repr(C)]
    #[derive(Default)]
    struct Coord {
        x: i16,
        y: i16,
    }
    #[repr(C)]
    #[derive(Default)]
    struct SmallRect {
        left: i16,
        top: i16,
        right: i16,
        bottom: i16,
    }
    #[repr(C)]
    #[derive(Default)]
    struct BufferInfo {
        size: Coord,
        cursor: Coord,
        attributes: u16,
        window: SmallRect,
        max_size: Coord,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> Handle;
        fn GetConsoleMode(console: Handle, mode: *mut u32) -> i32;
        fn SetConsoleMode(console: Handle, mode: u32) -> i32;
        fn SetConsoleCP(page: u32) -> i32;
        fn SetConsoleOutputCP(page: u32) -> i32;
        fn GetConsoleOutputCP() -> u32;
        fn GetConsoleCP() -> u32;
        fn GetConsoleScreenBufferInfo(console: Handle, info: *mut BufferInfo) -> i32;
        fn SetConsoleCtrlHandler(handler: extern "system" fn(u32) -> i32, add: i32) -> i32;
    }

    /// The modes and code pages before axio changed them.
    static SAVED: OnceLock<(u32, u32, u32, u32)> = OnceLock::new();

    fn mode(h: Handle) -> Option<u32> {
        let mut m = 0;
        // SAFETY: GetConsoleMode writes one u32 to `m`.
        (unsafe { GetConsoleMode(h, &mut m) } != 0).then_some(m)
    }

    /// Characters as typed, with Ctrl-C a key, and escape sequences both ways.
    pub fn enter() -> Option<()> {
        // SAFETY: the calls take handles from GetStdHandle and plain flags.
        unsafe {
            let (input, output) = (
                GetStdHandle(STD_INPUT_HANDLE),
                GetStdHandle(STD_OUTPUT_HANDLE),
            );
            let saved = match SAVED.get() {
                Some(saved) => *saved,
                None => (
                    mode(input)?,
                    mode(output)?,
                    GetConsoleCP(),
                    GetConsoleOutputCP(),
                ),
            };
            let (in_mode, out_mode, ..) = saved;
            let _ = SAVED.set(saved);
            let raw_in = (in_mode
                & !(ENABLE_PROCESSED_INPUT | ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT))
                | ENABLE_VIRTUAL_TERMINAL_INPUT;
            if SetConsoleMode(input, raw_in) == 0 {
                return None;
            }
            SetConsoleMode(
                output,
                out_mode | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING,
            );
            SetConsoleCP(CP_UTF8);
            SetConsoleOutputCP(CP_UTF8);
        }
        Some(())
    }

    pub fn restore() {
        if let Some(&(in_mode, out_mode, cp, out_cp)) = SAVED.get() {
            // SAFETY: as in `enter`.
            unsafe {
                SetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), in_mode);
                SetConsoleMode(GetStdHandle(STD_OUTPUT_HANDLE), out_mode);
                SetConsoleCP(cp);
                SetConsoleOutputCP(out_cp);
            }
        }
    }

    pub fn editor_status(command: &mut super::Command) -> super::io::Result<super::ExitStatus> {
        extern "system" fn ignore(event: u32) -> i32 {
            i32::from(matches!(event, 0 | 1)) // Ctrl-C and Ctrl-Break
        }
        // SAFETY: ignore has the required ABI and remains valid until removed.
        unsafe { SetConsoleCtrlHandler(ignore, 1) };
        let result = command.status();
        unsafe { SetConsoleCtrlHandler(ignore, 0) };
        result
    }

    pub fn width() -> Option<usize> {
        let mut info = BufferInfo::default();
        // SAFETY: the call writes one CONSOLE_SCREEN_BUFFER_INFO to `info`.
        let ok = unsafe { GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE), &mut info) };
        let cols = i32::from(info.window.right) - i32::from(info.window.left) + 1;
        (ok != 0 && cols > 0).then_some(cols as usize)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        restore(self.reports, self.token.as_deref());
    }
}

pub fn width() -> usize {
    ioctl_width()
        .filter(|w: &usize| *w > 0)
        .or_else(stty_columns)
        .or_else(|| std::env::var("COLUMNS").ok()?.parse().ok())
        .unwrap_or(80)
}

#[cfg(any(
    all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "x86",
            target_arch = "arm",
            target_arch = "riscv64"
        )
    ),
    target_os = "macos",
    windows
))]
fn stty_columns() -> Option<usize> {
    None
}

#[cfg(not(any(
    all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "x86",
            target_arch = "arm",
            target_arch = "riscv64"
        )
    ),
    target_os = "macos",
    windows
)))]
fn stty_columns() -> Option<usize> {
    stty(&["size"]).and_then(|s| s.split_whitespace().nth(1)?.parse().ok())
}

/// The terminal's columns straight from the kernel: cheap enough to ask on
/// every spinner frame, so a resized window is noticed at once.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn ioctl_width() -> Option<usize> {
    #[repr(C)]
    #[derive(Default)]
    struct WinSize {
        rows: u16,
        cols: u16,
        x_pixels: u16,
        y_pixels: u16,
    }
    unsafe extern "C" {
        fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
    }
    #[cfg(target_os = "macos")]
    const TIOCGWINSZ: std::ffi::c_ulong = 0x4008_7468;
    #[cfg(target_os = "linux")]
    const TIOCGWINSZ: std::ffi::c_ulong = 0x5413;
    for fd in [2, 1, 0] {
        let mut size = WinSize::default();
        // SAFETY: TIOCGWINSZ only writes one `struct winsize`, which `size` is.
        if unsafe { ioctl(fd, TIOCGWINSZ, &mut size) } == 0 && size.cols > 0 {
            return Some(size.cols.into());
        }
    }
    None
}

#[cfg(windows)]
fn ioctl_width() -> Option<usize> {
    win::width()
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn ioctl_width() -> Option<usize> {
    None
}

/// Linux on the common architectures, and macOS: the same flags `stty -icanon -echo -isig -ixon -iexten
/// min 1 time 0` sets, through `tcgetattr` / `tcsetattr`. The `termios`
/// layout is not the same on the two, so each has its own struct. Linux on
/// PowerPC, MIPS, SPARC and Alpha uses other flag values and layouts, so it
/// keeps `stty`.
#[cfg(any(
    all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "x86",
            target_arch = "arm",
            target_arch = "riscv64"
        )
    ),
    target_os = "macos"
))]
mod mode {
    use std::sync::OnceLock;

    #[cfg(target_os = "linux")]
    const IXON: u32 = 0x400;
    #[cfg(target_os = "linux")]
    const ISIG: u32 = 0x1;
    #[cfg(target_os = "linux")]
    const ICANON: u32 = 0x2;
    #[cfg(target_os = "linux")]
    const ECHO: u32 = 0x8;
    #[cfg(target_os = "linux")]
    const IEXTEN: u32 = 0x8000;
    #[cfg(target_os = "linux")]
    const VMIN: usize = 6;
    #[cfg(target_os = "linux")]
    const VTIME: usize = 5;

    #[cfg(target_os = "macos")]
    const IXON: u64 = 0x200;
    #[cfg(target_os = "macos")]
    const ISIG: u64 = 0x80;
    #[cfg(target_os = "macos")]
    const ICANON: u64 = 0x100;
    #[cfg(target_os = "macos")]
    const ECHO: u64 = 0x8;
    #[cfg(target_os = "macos")]
    const IEXTEN: u64 = 0x400;
    #[cfg(target_os = "macos")]
    const VMIN: usize = 16;
    #[cfg(target_os = "macos")]
    const VTIME: usize = 17;

    #[cfg(all(test, target_os = "linux"))]
    const PENDIN: u32 = 0x4000;
    #[cfg(all(test, target_os = "macos"))]
    const PENDIN: u64 = 0x2000_0000;

    /// `TCSADRAIN`, what `stty` uses: wait for output, then apply.
    const TCSADRAIN: i32 = 1;

    /// glibc's `struct termios` on Linux: `c_line` then 32 control
    /// characters, then the speeds. `tcflag_t` is an unsigned int.
    #[cfg(target_os = "linux")]
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct Termios {
        c_iflag: u32,
        c_oflag: u32,
        c_cflag: u32,
        c_lflag: u32,
        c_line: u8,
        c_cc: [u8; 32],
        c_ispeed: u32,
        c_ospeed: u32,
    }

    /// Darwin's `struct termios`: no `c_line`, 20 control characters, and
    /// `tcflag_t` / `speed_t` are `unsigned long` (8 bytes on 64-bit).
    #[cfg(target_os = "macos")]
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct Termios {
        c_iflag: u64,
        c_oflag: u64,
        c_cflag: u64,
        c_lflag: u64,
        c_cc: [u8; 20],
        c_ispeed: u64,
        c_ospeed: u64,
    }

    unsafe extern "C" {
        fn tcgetattr(fd: i32, termios_p: *mut Termios) -> i32;
        fn tcsetattr(fd: i32, actions: i32, termios_p: *const Termios) -> i32;
    }

    fn get(fd: i32) -> Option<Termios> {
        let mut term = Termios::default();
        // SAFETY: `term` is a `struct termios` for this OS, and `fd` is a
        // file descriptor the caller owns. `tcgetattr` only writes that one
        // struct.
        (unsafe { tcgetattr(fd, &mut term) } == 0).then_some(term)
    }

    fn set(fd: i32, term: &Termios) -> bool {
        // SAFETY: `term` is a live `struct termios` for this OS. `TCSADRAIN`
        // waits for output, then installs it on `fd`.
        unsafe { tcsetattr(fd, TCSADRAIN, term) == 0 }
    }

    fn apply_raw(term: &mut Termios) {
        term.c_iflag &= !IXON;
        term.c_lflag &= !(ISIG | ICANON | ECHO | IEXTEN);
        term.c_cc[VMIN] = 1;
        term.c_cc[VTIME] = 0;
    }

    static SAVED: OnceLock<Termios> = OnceLock::new();

    pub fn enter() -> Option<()> {
        let original = SAVED.get().copied().or_else(|| get(0))?;
        let mut raw = original;
        apply_raw(&mut raw);
        if !set(0, &raw) {
            return None;
        }
        let _ = SAVED.set(original);
        Some(())
    }

    pub fn restore() {
        if let Some(saved) = SAVED.get() {
            let _ = set(0, saved);
        }
    }

    #[cfg(test)]
    pub fn round_trip(fd: i32) -> bool {
        let Some(original) = get(fd) else {
            return false;
        };
        let mut raw = original;
        apply_raw(&mut raw);
        if !set(fd, &raw) {
            return false;
        }
        let Some(got) = get(fd) else {
            return false;
        };
        let raw_ok = (got.c_iflag & IXON) == 0
            && (got.c_lflag & (ISIG | ICANON | ECHO | IEXTEN)) == 0
            && got.c_cc[VMIN] == 1
            && got.c_cc[VTIME] == 0
            && got.c_oflag == original.c_oflag
            && got.c_cflag == original.c_cflag;
        if !set(fd, &original) {
            return false;
        }
        let Some(back) = get(fd) else {
            return false;
        };
        // The kernel may set PENDIN (retype pending input) on its own when a
        // terminal returns to canonical mode; macOS does. It is state, not a
        // setting `restore` chose, so the comparison leaves that bit out.
        let settled = |t: Termios| Termios {
            c_lflag: t.c_lflag & !PENDIN,
            ..t
        };
        raw_ok && settled(back) == settled(original)
    }
}

/// Other Unix: `stty`, because its `termios` layout is not declared here.
#[cfg(all(
    unix,
    not(any(
        all(
            target_os = "linux",
            any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "x86",
                target_arch = "arm",
                target_arch = "riscv64"
            )
        ),
        target_os = "macos"
    ))
))]
mod mode {
    use super::{SAVED, stty};

    pub fn enter() -> Option<()> {
        let saved = match SAVED.get() {
            Some(saved) => {
                stty(&[saved])?;
                None
            }
            None => Some(stty(&["-g"])?),
        };
        stty(&[
            "-icanon", "-echo", "-isig", "-ixon", "-iexten", "min", "1", "time", "0",
        ])?;
        if let Some(saved) = saved {
            let _ = SAVED.set(saved);
        }
        Some(())
    }

    pub fn restore() {
        if let Some(saved) = SAVED.get() {
            let _ = stty(&[saved]);
        }
    }
}

/// Get, set the same flags `stty -icanon -echo -isig -ixon -iexten min 1 time 0`
/// sets, get, restore the saved state, get. Used by the pty test.
#[cfg(test)]
#[cfg(any(
    all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "x86",
            target_arch = "arm",
            target_arch = "riscv64"
        )
    ),
    target_os = "macos"
))]
pub(crate) fn raw_mode_round_trip(fd: i32) -> bool {
    mode::round_trip(fd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_frames_are_byte_exact() {
        let mut frame = Vec::new();
        write_report(&mut frame, program_report(ProgramStatus::Working));
        assert_eq!(
            frame,
            b"\x1b[?2026h\x1b]7501;state=working:app=axio\x1b\\\x1b]9;4;3;0\x1b\\\x1b[?2026l",
        );
        assert_eq!(
            program_report(ProgramStatus::Clear).as_bytes(),
            b"\x1b]7501;state=clear\x1b\\\x1b]9;4;0;0\x1b\\",
        );
    }

    #[test]
    fn resume_clear_is_signed_without_exposing_the_token() {
        assert_eq!(
            sign_resume(42, 123, "clear=1", "fixture-token").as_bytes(),
            b"\x1b]7577;pid=42:time=123:clear=1:mac=7dbea4915ed1c543a94fb74e05da24f1d534bcd57196c06774b5857372595a7c\x1b\\",
        );
    }

    #[test]
    fn reports_require_a_tty_and_skip_dumb_term() {
        assert!(supports_reports(true, None));
        assert!(!supports_reports(false, None));
        assert!(!supports_reports(true, Some(std::ffi::OsStr::new("dumb"))));
    }

    #[test]
    fn notification_bytes_and_terminal_gate() {
        assert_eq!(notification(Notify::Off, Notification::Done), b"");
        assert_eq!(notification(Notify::Bell, Notification::Done), b"\x07");
        assert_eq!(
            notification(Notify::Osc, Notification::Done),
            b"\x1b]777;notify;Axio;Turn finished\x1b\\"
        );
        assert_eq!(
            notification(Notify::Osc, Notification::Permission),
            b"\x1b]777;notify;Axio;Waiting for permission\x1b\\"
        );
        assert_eq!(
            notification(Notify::Osc, Notification::Question),
            b"\x1b]777;notify;Axio;Waiting for an answer\x1b\\"
        );
        assert!(can_report_focus(true, None));
        assert!(!can_report_focus(false, None));
        assert!(!can_report_focus(true, Some(std::ffi::OsStr::new("dumb"))));
    }

    #[test]
    fn focus_reports_update_state_without_eating_text() {
        let (tx, mut keys) = input();
        assert!(!keys.unfocused());
        tx.send(b"\x1b".to_vec()).unwrap();
        tx.send(b"[Oa".to_vec()).unwrap();
        assert!(keys.unfocused());
        assert_eq!(keys.next(), Some(Key::Char('a')));
        tx.send(b"\x1b[Ib".to_vec()).unwrap();
        assert!(!keys.stop_requested());
        assert!(!keys.unfocused());
        assert_eq!(keys.next(), Some(Key::Other));
        assert_eq!(keys.next(), Some(Key::Char('b')));
    }

    fn keys(input: &[u8]) -> Vec<Key> {
        let mut bytes: VecDeque<u8> = input.iter().copied().collect();
        let mut out = Vec::new();
        while let Some(k) = parse(&mut |_| bytes.pop_front(), ESC_WAIT) {
            out.push(k);
        }
        out
    }

    /// With the protocol on, Ctrl and Alt keys arrive as CSI u. They must
    /// mean what the same keys mean on a terminal without it.
    #[test]
    fn kitty_ctrl_and_alt_keys_keep_their_legacy_meaning() {
        for b in 0x01u8..=0x1a {
            let letter = b + b'a' - 1;
            let csi = format!("\x1b[{letter};5u");
            assert_eq!(
                keys(csi.as_bytes()),
                keys(&[b]),
                "Ctrl+{} under the kitty protocol",
                letter as char
            );
        }
        assert_eq!(keys(b"\x1b[13;3u"), keys(b"\x1b\r"), "Alt+Enter");
    }

    #[test]
    fn kitty_keyboard_tells_shift_enter_tab_and_esc_apart() {
        // A terminal that does not speak the protocol still sends a bare tab.
        assert_eq!(keys(b"\t"), [Key::Ctrl('i')]);
        // CSI u with flags 1: Shift+Enter is a newline, Tab is not Ctrl+I,
        // and a lone Escape is not the start of a sequence.
        assert_eq!(keys(b"\x1b[13;2u"), [Key::ShiftEnter]);
        assert_eq!(keys(b"\x1b[9u"), [Key::Tab]);
        assert_eq!(keys(b"\x1b[105;5u"), [Key::Ctrl('i')]);
        assert_eq!(keys(b"\x1b[27u"), [Key::Esc]);
        // ctrl and alt letters move to CSI u when the protocol is on.
        assert_eq!(keys(b"\x1b[99;5u"), [Key::Ctrl('c')]);
        assert_eq!(keys(b"\x1b[98;3u"), [Key::WordLeft]);
        assert_eq!(keys(b"\x1b[102;3u"), [Key::WordRight]);
    }

    fn input() -> (std::sync::mpsc::Sender<Vec<u8>>, Keys) {
        Keys::for_test()
    }

    #[test]
    fn shift_enter_during_a_turn_is_a_new_line_not_a_follow_up() {
        let (tx, mut keys) = input();
        tx.send(b"one\x1b[13;2utwo".to_vec()).unwrap();
        assert!(!keys.stop_requested());
        assert!(keys.take_follow_ups().is_empty());
        assert_eq!(keys.typing(), "one\ntwo");
        tx.send(b"\x1b[13;3u".to_vec()).unwrap();
        assert!(!keys.stop_requested());
        assert_eq!(
            keys.take_follow_ups(),
            ["one\ntwo"],
            "Alt+Enter still queues"
        );
    }

    #[test]
    fn only_potential_compose_keys_park_the_reader() {
        let mut prefix = 0;
        assert!(!compose_in(b"up\x1b[100;5u", &mut prefix));
        assert!(!compose_in(b"\x1b[10", &mut prefix));
        assert!(!compose_in(b"3;5", &mut prefix));
        assert!(compose_in(b"u", &mut prefix));
        assert!(compose_in(b"draft\x07", &mut prefix));
    }

    #[test]
    fn the_editor_only_takes_stdin_on_the_parked_chunk() {
        let (tx, mut keys) = input();
        let parked_at = Arc::new(AtomicUsize::new(2));
        keys.reader = Some((thread::current(), parked_at.clone()));
        tx.send(b"queued".to_vec()).unwrap();
        tx.send(vec![7]).unwrap();
        tx.send(b"x".to_vec()).unwrap();

        for ch in "queued".chars() {
            assert_eq!(keys.next(), Some(Key::Char(ch)));
            assert!(!keys.can_compose());
        }
        assert_eq!(keys.next(), Some(Key::Ctrl('g')));
        assert!(keys.can_compose());
        assert_eq!(keys.next(), Some(Key::Char('x')));
        assert!(!keys.can_compose());
        assert_eq!(parked_at.load(Ordering::Relaxed), READING);
    }

    #[test]
    fn parses_text_controls_and_sequences() {
        assert_eq!(
            keys("hé\r\x7f\x03\x1b[A\x1b[D\x1bOC\x1b[3~\x1b\r\x1b[1;5D".as_bytes()),
            [
                Key::Char('h'),
                Key::Char('é'),
                Key::Enter,
                Key::Backspace,
                Key::Ctrl('c'),
                Key::Up,
                Key::Left,
                Key::Right,
                Key::Delete,
                Key::AltEnter,
                Key::WordLeft,
            ]
        );
    }

    #[test]
    fn lone_escape_is_a_key() {
        assert_eq!(keys(b"\x1b"), [Key::Esc]);
        assert_eq!(
            keys(b"\x1b[Z\x1b[15~\x1bd\x1b[I\x1bOP"),
            [
                Key::BackTab,
                Key::Other,
                Key::Other,
                Key::Focus(true),
                Key::Other
            ],
            "Shift-Tab, F5, Alt-d, focus-in and F1 are not Esc"
        );
    }

    #[test]
    #[cfg(unix)]
    fn lone_escape_stops_without_waiting_for_more_input() {
        let (tx, mut keys) = input();
        tx.send(vec![0x1b]).unwrap();
        let start = std::time::Instant::now();
        assert!(keys.stop_requested());
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(25),
            "Esc waited {elapsed:?}"
        );
    }

    #[test]
    fn turn_input_keeps_sequences_split_across_buffered_reads() {
        let (tx, mut keys) = input();
        for chunk in [b"\x1b".as_slice(), b"[A\x1b[1", b"5~\x1b[", b"Z"] {
            tx.send(chunk.to_vec()).unwrap();
        }
        assert!(!keys.stop_requested());
        assert_eq!(keys.next(), Some(Key::Up));
        assert_eq!(keys.next(), Some(Key::Other));
        assert_eq!(keys.next(), Some(Key::BackTab));

        tx.send(b"reply\r".to_vec()).unwrap();
        assert!(!keys.stop_requested());
        assert_eq!(keys.take_steered(), ["reply"]);
    }

    #[test]
    fn alt_enter_during_a_turn_queues_a_follow_up_apart_from_steering() {
        let (tx, mut keys) = input();
        tx.send(b"steer\rlater\x1b\r".to_vec()).unwrap();
        assert!(!keys.stop_requested());
        assert_eq!(keys.take_steered(), ["steer"]);
        assert_eq!(keys.take_follow_ups(), ["later"]);

        keys.queued = 1;
        tx.send(b"\x1b[A\x1b[Ax\x1b[A".to_vec()).unwrap();
        assert!(!keys.stop_requested());
        assert_eq!(keys.take_recalls(), 1, "one follow-up to take back");
        assert_eq!(keys.typing(), "x");
        assert_eq!(keys.next(), Some(Key::Up), "the rest go to the next prompt");
    }

    #[test]
    fn bracketed_paste_keeps_newlines_literal() {
        assert_eq!(
            keys(b"\x1b[200~a\r\nb\x1b[201~x"),
            [Key::Paste("a\nb".into()), Key::Char('x')]
        );
    }

    /// A pty's mode survives get → raw → get → restore → get. No pty (a
    /// test run with no `/dev/ptmx`) skips; CI has one.
    #[cfg(any(
        all(
            target_os = "linux",
            any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "x86",
                target_arch = "arm",
                target_arch = "riscv64"
            )
        ),
        target_os = "macos"
    ))]
    #[test]
    fn raw_mode_round_trips_on_a_pty() {
        let Some((master, slave)) = open_pty() else {
            eprintln!("no pty; skipping raw-mode round trip");
            return;
        };
        struct Close(i32);
        impl Drop for Close {
            fn drop(&mut self) {
                unsafe extern "C" {
                    fn close(fd: i32) -> i32;
                }
                unsafe { close(self.0) };
            }
        }
        let _master = Close(master);
        let _slave = Close(slave);
        assert!(
            super::raw_mode_round_trip(slave),
            "tcgetattr, the raw flags, tcsetattr, and the saved state"
        );
    }

    #[cfg(any(
        all(
            target_os = "linux",
            any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "x86",
                target_arch = "arm",
                target_arch = "riscv64"
            )
        ),
        target_os = "macos"
    ))]
    fn open_pty() -> Option<(i32, i32)> {
        use std::ffi::c_char;
        unsafe extern "C" {
            fn open(path: *const c_char, flags: i32) -> i32;
            fn grantpt(fd: i32) -> i32;
            fn unlockpt(fd: i32) -> i32;
            fn ptsname(fd: i32) -> *mut c_char;
        }
        const O_RDWR: i32 = 2;
        #[cfg(target_os = "linux")]
        const O_NOCTTY: i32 = 0x100;
        #[cfg(target_os = "macos")]
        const O_NOCTTY: i32 = 0x20000;
        // SAFETY: the path is a C string; grantpt/unlockpt/ptsname/open take
        // the master fd we just opened, and ptsname's pointer is only read
        // before the next call that would overwrite it.
        unsafe {
            let master = open(c"/dev/ptmx".as_ptr(), O_RDWR | O_NOCTTY);
            if master < 0 || grantpt(master) != 0 || unlockpt(master) != 0 {
                if master >= 0 {
                    close_fd(master);
                }
                return None;
            }
            let name = ptsname(master);
            if name.is_null() {
                close_fd(master);
                return None;
            }
            let slave = open(name, O_RDWR | O_NOCTTY);
            if slave < 0 {
                close_fd(master);
                return None;
            }
            Some((master, slave))
        }
    }

    #[cfg(any(
        all(
            target_os = "linux",
            any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "x86",
                target_arch = "arm",
                target_arch = "riscv64"
            )
        ),
        target_os = "macos"
    ))]
    fn close_fd(fd: i32) {
        unsafe extern "C" {
            fn close(fd: i32) -> i32;
        }
        unsafe { close(fd) };
    }
}
