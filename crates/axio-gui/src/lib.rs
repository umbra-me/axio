//! The desktop front end of axio, in GPUI, over axio-core. It reaches the
//! core only through the interface the terminal front end uses: saved
//! sessions (`session`), messages, and the turn events of `front_end`.
//!
//! It opens one saved session and continues it (`axio gui`, in a build
//! with the `gui` feature).
//!
//! # Sub-agents
//!
//! Sub-agents run as `axio agent` child processes,
//! as they do from the terminal, of a CLI-only `axio` of the same version
//! that ships beside the app, not in the app's own process. A child's crash
//! or `panic = "abort"` cannot take the window down, the core stays
//! blocking with no async runtime, each child starts without loading GPUI,
//! and the parent and child always speak the same version of the child
//! protocol. A `--features gui` build run as `axio gui` is its own helper.

// Not called at startup. The settings screen is a later slice, so this
// stays unused until then; the model is still tested.
#[allow(dead_code)]
mod appearance;
pub mod diff;
pub mod highlight;

pub mod keys;
pub mod palette;
pub mod text_field;

pub mod bench;
pub mod components;
mod markdown;
mod prompt;
pub mod theme;

pub mod sidebar;

pub mod tools;

// Not wired to a screen yet.
#[allow(dead_code)]
mod composer;

pub mod transcript;
mod turn;
mod usage;

#[allow(dead_code)]
mod git;

mod window;

pub mod foreign;

// Window routing will consume these models.
#[allow(dead_code)]
mod layout;

#[allow(dead_code)]
mod files;

#[allow(dead_code)]
mod links;
#[allow(dead_code)]
mod organize;
mod thread_id;

// Not shown yet: the file view that uses it is a later slice.
#[allow(dead_code)]
mod render;

use axio_core::session;
use std::path::Path;

#[allow(dead_code)]
mod acp;

#[allow(dead_code)]
pub mod projects;

pub const USAGE: &str = "Usage: axio gui [-s <session>] [--theme light|dark]

Opens an Axio-managed session in the desktop app by its file or its id,
or the latest in this directory. In development.";

/// `axio gui`: which session, then the window until it closes.
pub fn main(args: &[String], home: &Path, cwd: &Path) -> Result<(), String> {
    let (mut given, mut chosen, mut bench, mut stream, mut capture) =
        (None, None, false, None, false);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-s" | "--session" => given = Some(it.next().ok_or("--session needs a value")?),
            "--theme" => {
                let name = it.next().ok_or("--theme needs light or dark")?;
                chosen = Some(theme::Mode::parse(name).ok_or("--theme needs light or dark")?);
            }
            // The speed kit's runs (bench/gui.py).
            "--bench" => bench = true,
            "--bench-capture-turn" => {
                bench = true;
                capture = true;
            }
            "--bench-stream" => {
                bench = true;
                stream = Some(it.next().ok_or("--bench-stream needs a file")?);
            }
            _ => return Err(USAGE.into()),
        }
    }
    let path = match given {
        Some(given) => session::named(home, Path::new(given))?,
        None => session::latest(&session::dir_for(home, cwd))
            .ok_or("no saved sessions in this directory; name one with -s")?,
    };
    let bench = if bench {
        let mut bench = bench::Bench::new(stream.map(Path::new))?;
        if capture {
            bench.enable_capture()?;
        }
        Some(bench)
    } else {
        None
    };
    window::run(path, home.to_path_buf(), chosen, bench);
    Ok(())
}
