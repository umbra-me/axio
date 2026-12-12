use std::fs::Metadata;
use std::io;
use std::path::{Component, Path, PathBuf};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod posix;
#[cfg(windows)]
mod windows;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) use posix::Directory;
#[cfg(windows)]
pub(super) use windows::Directory;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Directory,
    File,
    Link,
    Other,
}

#[derive(Clone)]
pub(crate) struct ProjectRoot(PathBuf);

impl ProjectRoot {
    pub(crate) fn new(path: &Path) -> io::Result<Self> {
        let root = Self(path.canonicalize()?);
        root.directory(Path::new(""))?;
        Ok(root)
    }

    pub(super) fn directory(&self, path: &Path) -> io::Result<Directory> {
        Directory::open(&self.0, &relative(path)?)
    }

    pub(super) fn check_directory(&self, path: &Path, opened: &Directory) -> io::Result<()> {
        if !opened.same_as(&self.directory(path)?)? {
            return Err(path_changed());
        }
        Ok(())
    }
}

pub(super) fn relative(path: &Path) -> io::Result<PathBuf> {
    let mut relative = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(name) => {
                #[cfg(windows)]
                {
                    // Alternate streams and Win32 path aliases are not directory entries.
                    let name = name.as_encoded_bytes();
                    if name.contains(&b':') || name.ends_with(b".") || name.ends_with(b" ") {
                        return Err(io::ErrorKind::InvalidInput.into());
                    }
                }
                relative.push(name);
            }
            Component::CurDir => {}
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        }
    }
    Ok(relative)
}

pub(super) fn kind(meta: &Metadata) -> Kind {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Junctions and other reparse points are leaves too.
        if meta.file_attributes() & 0x400 != 0 {
            return Kind::Link;
        }
    }
    if meta.is_symlink() {
        Kind::Link
    } else if meta.is_dir() {
        Kind::Directory
    } else if meta.is_file() {
        Kind::File
    } else {
        Kind::Other
    }
}

pub(super) fn same_file(opened: &Metadata, current: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        opened.dev() == current.dev() && opened.ino() == current.ino()
    }
    #[cfg(windows)]
    {
        opened.created().ok() == current.created().ok() && opened.len() == current.len()
    }
}

pub(super) fn path_changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::Interrupted,
        "project path changed during access",
    )
}

pub(super) fn not_file() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "expected a regular file")
}
