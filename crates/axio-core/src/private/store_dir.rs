//! Directory-relative access to a private store. Keep directory handles open
//! so a replacement in the path cannot redirect file operations.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[cfg(all(test, unix))]
thread_local! {
    static SYNCED_DIRECTORIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) struct StoreDir {
    path: PathBuf,
    file: File,
    #[cfg(windows)]
    _parent: Option<File>,
}

impl StoreDir {
    /// Axio's configured home can be under system path aliases (such as
    /// /var on macOS). The home itself and everything opened under it
    /// must be real directories.
    pub(crate) fn home(path: &Path, create: bool) -> io::Result<Self> {
        let mut path = path.components().collect::<PathBuf>();
        if path.as_os_str().is_empty() {
            path.push(".");
        }
        let open = || -> io::Result<Self> {
            let file = platform::open_dir(&path)?;
            Ok(Self {
                path: path.clone(),
                file,
                #[cfg(windows)]
                _parent: None,
            })
        };
        match open() {
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                let mut builder = fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(super::DIR_MODE);
                }
                builder.recursive(true).create(&path)?;
                open()
            }
            result => result,
        }
    }

    pub(crate) fn child(&self, name: &str, create: bool) -> io::Result<Self> {
        let file = match platform::child(self, name) {
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                match platform::mkdir(self, name) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
                platform::child(self, name)?
            }
            result => result?,
        };
        #[cfg(unix)]
        check_mode(&file.metadata()?, super::DIR_MODE, "0700")?;
        Ok(Self {
            path: self.path.join(name),
            file,
            #[cfg(windows)]
            _parent: Some(self.file.try_clone()?),
        })
    }

    #[cfg(all(test, unix))]
    pub(crate) fn completed_directory_syncs() -> usize {
        SYNCED_DIRECTORIES.get()
    }

    pub(crate) fn read(&self, name: &str) -> io::Result<File> {
        self.regular(name, platform::Access::Read)
    }

    pub(crate) fn lock(&self) -> io::Result<File> {
        let open = || self.regular(".lock", platform::Access::Lock);
        let file = match open() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                match self.regular(".lock", platform::Access::New) {
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => open()?,
                    result => result?,
                }
            }
            result => result?,
        };
        file.lock()?;
        Ok(file)
    }

    fn regular(&self, name: &str, access: platform::Access) -> io::Result<File> {
        let file = platform::file(self, name, access)?;
        let meta = file.metadata()?;
        if !platform::is_regular(&meta) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected a regular file with one link",
            ));
        }
        #[cfg(unix)]
        check_mode(&meta, super::FILE_MODE, "0600")?;
        Ok(file)
    }

    pub(crate) fn replace(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let suffix = crate::crypto::random(12).map_err(io::Error::other)?;
        let temp = format!(".{}.tmp", crate::crypto::base64url(&suffix));
        let mut file = platform::file(self, &temp, platform::Access::New)?;
        let written = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);
        let result = written.and_then(|()| {
            match self.read(name) {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            platform::rename(self, &temp, name)?;
            #[cfg(unix)]
            self.file.sync_all()?;
            #[cfg(all(test, unix))]
            SYNCED_DIRECTORIES.set(SYNCED_DIRECTORIES.get() + 1);
            Ok(())
        });
        if result.is_err() {
            let _ = platform::unlink(self, &temp);
        }
        result
    }
}

#[cfg(unix)]
fn check_mode(meta: &fs::Metadata, expected: u32, description: &str) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o7777 != expected {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("expected permissions {description}"),
        ));
    }
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod platform {
    use super::*;
    use std::ffi::{CString, c_char, c_int};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    #[cfg(target_os = "macos")]
    const DIRECTORY: c_int = 0x100000 | NOFOLLOW;
    #[cfg(all(target_os = "linux", any(target_arch = "arm", target_arch = "aarch64")))]
    const DIRECTORY: c_int = 0x4000 | NOFOLLOW;
    #[cfg(all(
        target_os = "linux",
        not(any(target_arch = "arm", target_arch = "aarch64"))
    ))]
    const DIRECTORY: c_int = 0x10000 | NOFOLLOW;

    // O_NONBLOCK keeps a substituted FIFO from blocking before fstat.
    #[cfg(target_os = "macos")]
    const NOFOLLOW: c_int = 0x100;
    #[cfg(all(target_os = "linux", any(target_arch = "arm", target_arch = "aarch64")))]
    const NOFOLLOW: c_int = 0x8000;
    #[cfg(all(
        target_os = "linux",
        not(any(target_arch = "arm", target_arch = "aarch64"))
    ))]
    const NOFOLLOW: c_int = 0x20000;

    #[cfg(target_os = "macos")]
    const FLAGS: [c_int; 4] = [0x4, 0x1000000, 0x200, 0x800];
    #[cfg(target_os = "linux")]
    const FLAGS: [c_int; 4] = [0x800, 0x80000, 0x40, 0x80];
    const NONBLOCK: c_int = FLAGS[0];
    const CLOEXEC: c_int = FLAGS[1];
    const CREATE: c_int = FLAGS[2];
    const EXCLUSIVE: c_int = FLAGS[3];

    #[cfg(target_os = "macos")]
    type Mode = u16;
    #[cfg(target_os = "linux")]
    type Mode = u32;

    unsafe extern "C" {
        fn openat(dir: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
        fn mkdirat(dir: c_int, path: *const c_char, mode: Mode) -> c_int;
        fn renameat(
            from_dir: c_int,
            from: *const c_char,
            to_dir: c_int,
            to: *const c_char,
        ) -> c_int;
        fn unlinkat(dir: c_int, path: *const c_char, flags: c_int) -> c_int;
    }

    pub(super) enum Access {
        Read,
        Lock,
        New,
    }

    pub(super) fn open_dir(path: &Path) -> io::Result<File> {
        File::options()
            .read(true)
            .custom_flags(DIRECTORY)
            .open(path)
    }

    pub(super) fn child(dir: &StoreDir, name: &str) -> io::Result<File> {
        open(dir, name, DIRECTORY)
    }

    pub(super) fn file(dir: &StoreDir, name: &str, access: Access) -> io::Result<File> {
        let flags = match access {
            Access::Read => 0,
            Access::Lock => 2, // O_RDWR for the lock.
            Access::New => 2 | CREATE | EXCLUSIVE,
        };
        open(dir, name, flags | NOFOLLOW | NONBLOCK)
    }

    fn component(name: &str) -> CString {
        debug_assert!(!name.contains('/') && !matches!(name, "." | ".."));
        CString::new(name).expect("store filenames contain no NUL")
    }

    fn open(dir: &StoreDir, name: &str, flags: c_int) -> io::Result<File> {
        let name = component(name);
        // SAFETY: the directory fd and NUL-terminated component stay live.
        let fd = unsafe {
            openat(
                dir.file.as_raw_fd(),
                name.as_ptr(),
                flags | CLOEXEC,
                super::super::FILE_MODE,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat returned a new owned fd.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub(super) fn mkdir(dir: &StoreDir, name: &str) -> io::Result<()> {
        let name = component(name);
        // SAFETY: the directory fd and NUL-terminated component stay live.
        #[cfg(target_os = "macos")]
        let mode = super::super::DIR_MODE as Mode;
        #[cfg(target_os = "linux")]
        let mode = super::super::DIR_MODE;
        status(unsafe { mkdirat(dir.file.as_raw_fd(), name.as_ptr(), mode) })
    }

    pub(super) fn rename(dir: &StoreDir, from: &str, to: &str) -> io::Result<()> {
        let (from, to) = (component(from), component(to));
        let fd = dir.file.as_raw_fd();
        // SAFETY: the directory fd and NUL-terminated components stay live.
        status(unsafe { renameat(fd, from.as_ptr(), fd, to.as_ptr()) })
    }

    pub(super) fn unlink(dir: &StoreDir, name: &str) -> io::Result<()> {
        let name = component(name);
        // SAFETY: the directory fd and NUL-terminated component stay live.
        status(unsafe { unlinkat(dir.file.as_raw_fd(), name.as_ptr(), 0) })
    }

    fn status(status: c_int) -> io::Result<()> {
        if status == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) fn is_regular(meta: &fs::Metadata) -> bool {
        meta.is_file() && meta.nlink() == 1
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

    const REPARSE_POINT: u32 = 0x0020_0000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const REPARSE_ATTRIBUTE: u32 = 0x400;

    pub(super) enum Access {
        Read,
        Lock,
        New,
    }

    pub(super) fn open_dir(path: &Path) -> io::Result<File> {
        // Omit FILE_SHARE_DELETE while the directory is in use.
        let file = File::options()
            .read(true)
            .share_mode(3)
            .custom_flags(REPARSE_POINT | BACKUP_SEMANTICS)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & REPARSE_ATTRIBUTE != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected a real directory",
            ));
        }
        Ok(file)
    }

    pub(super) fn child(dir: &StoreDir, name: &str) -> io::Result<File> {
        open_dir(&dir.path.join(name))
    }

    pub(super) fn file(dir: &StoreDir, name: &str, access: Access) -> io::Result<File> {
        let mut options = super::super::options();
        match access {
            Access::Read => {
                options.read(true);
            }
            Access::Lock => {
                options.read(true).write(true);
            }
            Access::New => {
                options.read(true).write(true).create_new(true);
            }
        }
        options
            .custom_flags(REPARSE_POINT)
            .open(dir.path.join(name))
    }

    pub(super) fn mkdir(dir: &StoreDir, name: &str) -> io::Result<()> {
        fs::create_dir(dir.path.join(name))
    }

    pub(super) fn rename(dir: &StoreDir, from: &str, to: &str) -> io::Result<()> {
        fs::rename(dir.path.join(from), dir.path.join(to))
    }

    pub(super) fn unlink(dir: &StoreDir, name: &str) -> io::Result<()> {
        fs::remove_file(dir.path.join(name))
    }

    pub(super) fn is_regular(meta: &fs::Metadata) -> bool {
        meta.is_file() && meta.file_attributes() & REPARSE_ATTRIBUTE == 0
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod platform {
    use super::*;

    pub(super) enum Access {
        Read,
        Lock,
        New,
    }

    fn unsupported<T>() -> io::Result<T> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "private memory storage is unavailable on this platform",
        ))
    }

    pub(super) fn open_dir(_: &Path) -> io::Result<File> {
        unsupported()
    }
    pub(super) fn child(dir: &StoreDir, _: &str) -> io::Result<File> {
        let _ = &dir.file;
        unsupported()
    }
    pub(super) fn file(_: &StoreDir, _: &str, _: Access) -> io::Result<File> {
        unsupported()
    }
    pub(super) fn mkdir(_: &StoreDir, _: &str) -> io::Result<()> {
        unsupported()
    }
    pub(super) fn rename(_: &StoreDir, _: &str, _: &str) -> io::Result<()> {
        unsupported()
    }
    pub(super) fn unlink(_: &StoreDir, _: &str) -> io::Result<()> {
        unsupported()
    }
    pub(super) fn is_regular(_: &fs::Metadata) -> bool {
        false
    }
}
