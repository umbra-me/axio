//! The speed kit's driver inside the app (`bench/gui.py` runs it and reads
//! the marks). With `--bench`, the window marks when its first frame is up
//! and when the session is shown, scrolls a fixed distance one step per
//! frame, streams a recorded reply into the last row if one was given, then
//! marks that it is idle and asks for no more frames. The marks go to
//! stderr, in order with GPUI's own `frame duration` lines when
//! `GPUI_MEASUREMENTS=1`.

use std::path::Path;

/// How far each scrolling frame moves, in pixels.
pub const SCROLL_STEP: f32 = 48.;
/// Scrolling frames per run.
pub const SCROLL_FRAMES: usize = 240;
/// Pieces of a streamed reply added per frame.
pub const PIECES_PER_FRAME: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Nothing drawn yet.
    Start,
    /// The first frame is being drawn.
    Window,
    /// The window is up; the session is still being read.
    Loading,
    /// The session's first frame is being drawn.
    Shown,
    /// Frames of scrolling left.
    Scroll(usize),
    /// Pieces of the reply streamed so far.
    Stream(usize),
    /// The screenshot run is replaying a provider stream through the core.
    Capture { streamed: bool, asked: bool },
    /// Done: no more frames are asked for.
    Idle,
}

pub struct Bench {
    pub phase: Phase,
    pub scroll_frames: usize,
    /// A recorded reply, in the pieces it streamed in.
    pub stream: Vec<String>,
    pub capture: bool,
}

impl Bench {
    pub fn new(stream: Option<&Path>) -> Result<Bench, String> {
        let stream = match stream {
            Some(path) => read_stream(path)?,
            None => Vec::new(),
        };
        Ok(Bench {
            phase: Phase::Start,
            scroll_frames: SCROLL_FRAMES,
            stream,
            capture: false,
        })
    }

    pub fn enable_capture(&mut self) -> Result<(), String> {
        let local = std::env::var("ANTHROPIC_BASE_URL").ok().is_some_and(|url| {
            url.strip_prefix("http://127.0.0.1:")
                .and_then(|port| port.parse::<u16>().ok())
                .is_some_and(|port| port != 0)
        });
        if !local
            || std::env::var("AXIO_MODEL").as_deref() != Ok("anthropic/claude-fixture")
            || std::env::var("AXIO_PROFILE").as_deref() != Ok("minimal")
            || std::env::var("ANTHROPIC_API_KEY").as_deref() != Ok("local-test-key")
        {
            return Err("the screenshot run requires the loopback provider fixture".into());
        }
        self.capture = true;
        Ok(())
    }
}

/// A recorded reply: one JSON string per line, each a piece as it arrived.
pub fn read_stream(path: &Path) -> Result<Vec<String>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<String>(l).map_err(|e| format!("{}: {e}", path.display())))
        .collect()
}

pub fn mark(what: &str) {
    eprintln!("axio-gui-bench: {what}");
}
