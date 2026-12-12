//! Paths shared by the tools and the modules.

use std::path::{Path, PathBuf};

/// Resolves `path` against `cwd`, expanding a leading `~/`.
pub fn resolve(cwd: &Path, path: &str) -> PathBuf {
    let expanded = match path.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME")
            .map(|h| Path::new(&h).join(rest))
            .unwrap_or_else(|| PathBuf::from(path)),
        None => PathBuf::from(path),
    };
    cwd.join(expanded)
}

/// Opens an ordinary file even if a symlink leads to it. Check the opened
/// file too, since another process can change the path after the first check.
pub(crate) fn open_regular(path: &Path) -> Result<std::fs::File, String> {
    let error = |err: std::io::Error| format!("{}: {err}", path.display());
    let not_regular = || format!("{}: not a regular file", path.display());
    if !std::fs::metadata(path).map_err(error)?.is_file() {
        return Err(not_regular());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NONBLOCK keeps a FIFO substituted after the first check from
        // blocking open. Regular files ignore this flag.
        #[cfg(target_os = "macos")]
        const NONBLOCK: i32 = 0x4;
        #[cfg(target_os = "linux")]
        const NONBLOCK: i32 = 0x800;
        options.custom_flags(NONBLOCK);
    }
    let file = options.open(path).map_err(error)?;
    if !file.metadata().map_err(error)?.is_file() {
        return Err(not_regular());
    }
    Ok(file)
}
