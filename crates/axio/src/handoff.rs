//! Hand a command off to an installed piece, `axio-<piece>`.
//!
//! The piece is the file beside the running executable, then an absolute
//! directory on `PATH`. A command declared in `~/.axio/pieces.json` uses
//! that piece's recorded absolute path when the manifest has one. On Unix
//! the process is replaced. On Windows it is spawned and the child's exit
//! code is the process exit code. Every hand-off goes through [`run`] or
//! [`run_at`], so a later proxy changes only this file.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// How large `pieces.json` may be. A larger file is ignored, so it is never
/// read into memory.
const MANIFEST_MAX: u64 = 64 * 1024;

/// A piece that declared a command.
pub struct Piece {
    pub name: String,
    /// Absolute path from the manifest, when it recorded one.
    pub path: Option<PathBuf>,
}

/// Runs `axio-<piece>` with `args`.
pub fn run(piece: &str, args: &[String]) -> Result<ExitCode, String> {
    let program = find(piece).ok_or_else(|| not_installed(piece))?;
    exec(&program, args)
}

/// Runs the program the manifest recorded for `piece`. A path that is not
/// an absolute file is not installed: `PATH` is not a fallback for it.
pub fn run_at(piece: &str, program: &Path, args: &[String]) -> Result<ExitCode, String> {
    if program.is_absolute() && program.is_file() {
        exec(program, args)
    } else {
        Err(not_installed(piece))
    }
}

/// `ax pieces add` is not built yet, so the error names it and points at the
/// README section that says how to put the piece in place by hand.
fn not_installed(piece: &str) -> String {
    format!("{piece}: not installed; run `ax pieces add {piece}` (see README.md, \"Pieces\")")
}

/// The piece that declares `command` in `~/.axio/pieces.json`.
///
/// A missing file costs one stat and returns `None`, which is today's
/// behaviour. A fifo, a symlink, a file over [`MANIFEST_MAX`], or JSON that
/// is not the manifest does too: none of those change the unknown-command
/// error. Call this only after the built-in commands and the flag path have
/// been ruled out.
pub fn piece_for(command: &str) -> Option<Piece> {
    let text = read_manifest(&pieces_path()?)?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let pieces = value.get("pieces")?.as_array()?;
    for piece in pieces {
        let Some(name) = piece.get("name").and_then(|n| n.as_str()) else {
            continue;
        };
        if !piece_name_ok(name) {
            continue;
        }
        let Some(commands) = piece.get("commands").and_then(|c| c.as_array()) else {
            continue;
        };
        // Commands are objects (`{"name", "summary"}`), as the design note
        // records them. A bare string is not a command.
        let declared = commands
            .iter()
            .any(|c| c.get("name").and_then(|n| n.as_str()) == Some(command));
        if !declared {
            continue;
        }
        let path = piece
            .get("path")
            .and_then(|p| p.as_str())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());
        return Some(Piece {
            name: name.to_string(),
            path,
        });
    }
    None
}

fn pieces_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    Some(PathBuf::from(home).join(".axio").join("pieces.json"))
}

/// The manifest only if it is a regular file, not a symlink, and small.
/// The type and the size are known from the stat, so a fifo is not opened
/// and a huge file is not read.
fn read_manifest(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    let kind = meta.file_type();
    if kind.is_symlink() || !kind.is_file() || meta.len() > MANIFEST_MAX {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    (&mut file)
        .take(MANIFEST_MAX + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() as u64 > MANIFEST_MAX {
        return None;
    }
    String::from_utf8(buf).ok()
}

/// A piece name becomes a file name, so it cannot carry a path.
fn piece_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn file_name(piece: &str) -> String {
    format!("axio-{piece}{}", std::env::consts::EXE_SUFFIX)
}

fn find(piece: &str) -> Option<PathBuf> {
    let name = file_name(piece);
    beside_exe(&name).or_else(|| on_path(&name))
}

fn beside_exe(name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let path = exe.parent()?.join(name);
    if path.is_file() { Some(path) } else { None }
}

fn on_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        // `.`, an empty component and a relative directory would run a
        // program in the working directory and hand it every key in the
        // environment. Only an absolute directory is a place we installed.
        if !dir.is_absolute() {
            continue;
        }
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(unix)]
fn exec(program: &Path, args: &[String]) -> Result<ExitCode, String> {
    use std::os::unix::process::CommandExt;
    let err = Command::new(program).args(args).exec();
    Err(format!("could not run {}: {err}", program.display()))
}

#[cfg(windows)]
fn exec(program: &Path, args: &[String]) -> Result<ExitCode, String> {
    let status = Command::new(program)
        .args(args)
        .status()
        .map_err(|e| format!("could not run {}: {e}", program.display()))?;
    // `ExitCode` only carries a u8, so a status such as 3010 would become 1.
    // The process status is the child's own code.
    std::process::exit(status.code().unwrap_or(1));
}
