use super::{Kind, kind, not_file, path_changed, same_file};
use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_uint, c_void};
use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path};
use std::ptr::NonNull;

pub(crate) struct Directory(File);

impl Directory {
    pub(in crate::files) fn open(root: &Path, relative: &Path) -> io::Result<Self> {
        let mut directory = Self(
            OpenOptions::new()
                .read(true)
                .custom_flags(DIRECTORY)
                .open("/")?,
        );
        for part in root.components().chain(relative.components()) {
            if let Component::Normal(name) = part {
                directory = Self(directory.open_at(name, DIRECTORY | NOFOLLOW, 0)?);
            }
        }
        Ok(directory)
    }

    pub(in crate::files) fn same_as(&self, other: &Self) -> io::Result<bool> {
        Ok(same_file(&self.0.metadata()?, &other.0.metadata()?))
    }

    pub(in crate::files) fn open_file(&self, name: &OsStr) -> io::Result<File> {
        let before = self.file_metadata(name)?;
        let file = self.open_at(name, NOFOLLOW | NONBLOCK, 0)?;
        if !same_file(&before, &file.metadata()?) {
            return Err(path_changed());
        }
        Ok(file)
    }

    pub(in crate::files) fn file_metadata(&self, name: &OsStr) -> io::Result<Metadata> {
        let meta = self.open_at(name, METADATA, 0)?.metadata()?;
        if kind(&meta) != Kind::File {
            return Err(not_file());
        }
        Ok(meta)
    }

    pub(in crate::files) fn create_file(&self, name: &OsStr) -> io::Result<File> {
        self.open_at(name, 1 | CREATE | EXCLUSIVE, 0o600)
    }

    pub(in crate::files) fn rename(&self, from: &OsStr, to: &OsStr) -> io::Result<()> {
        let from = CString::new(from.as_bytes())?;
        let to = CString::new(to.as_bytes())?;
        let dir = self.0.as_raw_fd();
        // Both names are single components below the same open directory.
        let result = unsafe { renameat(dir, from.as_ptr(), dir, to.as_ptr()) };
        status(result)
    }

    pub(in crate::files) fn remove_file(&self, name: &OsStr) -> io::Result<()> {
        let name = CString::new(name.as_bytes())?;
        // unlinkat removes the entry itself, including for a symbolic link.
        let result = unsafe { unlinkat(self.0.as_raw_fd(), name.as_ptr(), 0) };
        status(result)
    }

    pub(in crate::files) fn visit(&self, mut entry: impl FnMut(&OsStr, Kind)) -> io::Result<()> {
        let file = self.open_at(OsStr::new("."), DIRECTORY | NOFOLLOW, 0)?;
        let fd = file.into_raw_fd();
        // fdopendir takes ownership on success only.
        let Some(stream) = NonNull::new(unsafe { fdopendir(fd) }) else {
            let error = io::Error::last_os_error();
            drop(unsafe { File::from_raw_fd(fd) });
            return Err(error);
        };
        let stream = Entries(stream);
        loop {
            // The pointer from readdir belongs to this stream and lasts until its next call.
            let next = unsafe {
                *errno() = 0;
                readdir(stream.0.as_ptr())
            };
            if next.is_null() {
                let error = unsafe { *errno() };
                return if error == 0 {
                    Ok(())
                } else {
                    Err(io::Error::from_raw_os_error(error))
                };
            }
            let name = unsafe { CStr::from_ptr((&raw const (*next).name).cast()) }.to_bytes();
            if matches!(name, b"." | b"..") {
                continue;
            }
            let name = OsStr::from_bytes(name);
            let file_kind = match unsafe { (*next).kind } {
                4 => Kind::Directory,
                8 => Kind::File,
                10 => Kind::Link,
                0 => match self
                    .open_at(name, METADATA, 0)
                    .and_then(|file| file.metadata())
                {
                    Ok(meta) => kind(&meta),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                    Err(err) => return Err(err),
                },
                _ => Kind::Other,
            };
            entry(name, file_kind);
        }
    }

    fn open_at(&self, name: &OsStr, flags: c_int, mode: c_uint) -> io::Result<File> {
        let name = CString::new(name.as_bytes())?;
        // The directory and CString outlive openat. Each successful call owns a new fd.
        let fd = unsafe {
            openat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                flags | CLOSE_ON_EXEC,
                mode,
            )
        };
        status(fd)?;
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

fn status(result: c_int) -> io::Result<()> {
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

struct Entries(NonNull<c_void>);

impl Drop for Entries {
    fn drop(&mut self) {
        // This stream was transferred to us by fdopendir.
        unsafe { closedir(self.0.as_ptr()) };
    }
}

// Linux ARM and PowerPC use different directory and no-follow flags.
#[cfg(target_os = "linux")]
mod flags {
    use std::ffi::c_int;
    const ALT: bool = cfg!(any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    ));
    pub(super) const DIRECTORY: c_int = if ALT { 0x4000 } else { 0x10000 };
    pub(super) const NOFOLLOW: c_int = if ALT { 0x8000 } else { 0x20000 };
    pub(super) const NONBLOCK: c_int = 0x800;
    pub(super) const CREATE: c_int = 0x40;
    pub(super) const EXCLUSIVE: c_int = 0x80;
    pub(super) const CLOSE_ON_EXEC: c_int = 0x80000;
    pub(super) const METADATA: c_int = 0x200000 | NOFOLLOW; // O_PATH | O_NOFOLLOW
}

#[cfg(target_os = "macos")]
mod flags {
    use std::ffi::c_int;
    pub(super) const DIRECTORY: c_int = 0x100000;
    pub(super) const NOFOLLOW: c_int = 0x100;
    pub(super) const NONBLOCK: c_int = 4;
    pub(super) const CREATE: c_int = 0x200;
    pub(super) const EXCLUSIVE: c_int = 0x800;
    pub(super) const CLOSE_ON_EXEC: c_int = 0x1000000;
    pub(super) const METADATA: c_int = 0x8000 | 0x200000 | NONBLOCK; // O_EVTONLY | O_SYMLINK
}

use flags::{CLOSE_ON_EXEC, CREATE, DIRECTORY, EXCLUSIVE, METADATA, NOFOLLOW, NONBLOCK};

// Only the fixed header is needed. d_name is a nul-terminated tail
// whose length is specific to each returned directory record.
#[repr(C)]
struct Dirent {
    inode: u64,
    offset: u64,
    record_len: u16,
    #[cfg(target_os = "macos")]
    name_len: u16,
    kind: u8,
    name: [c_char; 0],
}

unsafe extern "C" {
    fn openat(dir: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
    fn renameat(from_dir: c_int, from: *const c_char, to_dir: c_int, to: *const c_char) -> c_int;
    fn unlinkat(dir: c_int, path: *const c_char, flags: c_int) -> c_int;
    fn fdopendir(fd: c_int) -> *mut c_void;
    #[cfg_attr(
        all(target_os = "macos", target_arch = "x86_64"),
        link_name = "readdir$INODE64"
    )]
    #[cfg_attr(
        all(target_os = "linux", target_env = "gnu", target_pointer_width = "32"),
        link_name = "readdir64"
    )]
    fn readdir(dir: *mut c_void) -> *const Dirent;
    fn closedir(dir: *mut c_void) -> c_int;
    #[cfg_attr(target_os = "macos", link_name = "__error")]
    #[cfg_attr(target_os = "linux", link_name = "__errno_location")]
    fn errno() -> *mut c_int;
}
