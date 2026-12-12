use super::handlers::RpcError;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

pub(super) struct Target {
    path: PathBuf,
    access: Access,
}

#[derive(Clone, Copy)]
enum Access {
    Read,
    Write,
    Create,
}

pub(super) struct Opened {
    pub path: PathBuf,
    pub file: File,
    pub created: bool,
}

impl Target {
    pub(super) fn resolve(path: &Path, root: &Path, write: bool) -> Result<Self, RpcError> {
        if !path.is_absolute() {
            return Err(RpcError::invalid_params());
        }
        #[cfg(windows)]
        if path.components().any(|component| {
            matches!(component, std::path::Component::Normal(name) if name.to_string_lossy().contains(':'))
        }) {
            return Err(RpcError::invalid_params());
        }
        match path.canonicalize() {
            Ok(target) => Ok(Self {
                path: within(target, root)?,
                access: if write { Access::Write } else { Access::Read },
            }),
            Err(error) if write && error.kind() == io::ErrorKind::NotFound => {
                let parent = path
                    .parent()
                    .ok_or_else(unavailable)?
                    .canonicalize()
                    .map_err(|_| unavailable())?;
                let target = within(parent, root)?.join(path.file_name().ok_or_else(unavailable)?);
                Ok(Self {
                    path: target,
                    access: Access::Create,
                })
            }
            Err(_) => Err(unavailable()),
        }
    }

    pub(super) fn open(self, root: &Path) -> Result<Opened, RpcError> {
        let created = matches!(self.access, Access::Create);
        let file = if created {
            platform::create_new(&self.path, root)?
        } else {
            platform::open_existing(&self.path, self.access).map_err(|_| unavailable())?
        };
        let path = verified_path(&file, root, false)?;
        Ok(Opened {
            path,
            file,
            created,
        })
    }
}

fn within(path: PathBuf, root: &Path) -> Result<PathBuf, RpcError> {
    if !path.starts_with(root) {
        return Err(RpcError::new(
            -1,
            "file access outside the session directory",
        ));
    }
    Ok(path)
}

pub(super) fn unavailable() -> RpcError {
    RpcError::new(-32002, "file unavailable")
}

fn verified_path(file: &File, root: &Path, directory: bool) -> Result<PathBuf, RpcError> {
    let metadata = file.metadata().map_err(|_| unavailable())?;
    if (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
        return Err(unavailable());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(unavailable());
        }
    }
    within(
        platform::path_from_handle(file).map_err(|_| unavailable())?,
        root,
    )
}

#[cfg(any(
    target_os = "macos",
    all(
        target_os = "linux",
        any(
            target_arch = "arm",
            target_arch = "aarch64",
            target_arch = "x86",
            target_arch = "x86_64",
            target_arch = "riscv64"
        )
    )
))]
mod platform {
    use super::*;
    use std::ffi::{CString, c_char};
    use std::fs::OpenOptions;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;

    #[cfg(target_os = "macos")]
    const NOFOLLOW_NONBLOCK: i32 = 0x100 | 0x4;
    #[cfg(all(target_os = "linux", any(target_arch = "arm", target_arch = "aarch64")))]
    const NOFOLLOW_NONBLOCK: i32 = 0x8000 | 0x800;
    #[cfg(all(
        target_os = "linux",
        not(any(target_arch = "arm", target_arch = "aarch64"))
    ))]
    const NOFOLLOW_NONBLOCK: i32 = 0x20000 | 0x800;

    pub(super) fn open_existing(path: &Path, access: Access) -> io::Result<File> {
        let write = matches!(access, Access::Write);
        OpenOptions::new()
            .read(!write)
            .write(write)
            .custom_flags(NOFOLLOW_NONBLOCK)
            .open(path)
    }

    pub(super) fn create_new(path: &Path, root: &Path) -> Result<File, RpcError> {
        let parent = path.parent().ok_or_else(unavailable)?;
        let directory = open_existing(parent, Access::Read).map_err(|_| unavailable())?;
        verified_path(&directory, root, true)?;
        let name = path.file_name().ok_or_else(unavailable)?;
        let name = CString::new(name.as_bytes()).map_err(|_| RpcError::invalid_params())?;

        unsafe extern "C" {
            fn openat(directory: i32, path: *const c_char, flags: i32, ...) -> i32;
        }
        const WRONLY: i32 = 1;
        #[cfg(target_os = "macos")]
        const EXCLUSIVE_CREATE_CLOEXEC: i32 = 0x200 | 0x800 | 0x0100_0000;
        #[cfg(target_os = "linux")]
        const EXCLUSIVE_CREATE_CLOEXEC: i32 = 0o100 | 0o200 | 0o2_000_000;

        // Open relative to the checked directory handle. O_EXCL refuses a
        // symlink or regular file planted after resolution.
        let flags = WRONLY | EXCLUSIVE_CREATE_CLOEXEC | NOFOLLOW_NONBLOCK;
        let fd = unsafe { openat(directory.as_raw_fd(), name.as_ptr(), flags, 0o600_i32) };
        if fd < 0 {
            return Err(unavailable());
        }
        // A successful openat returns a new descriptor owned by this call.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    #[cfg(target_os = "linux")]
    pub(super) fn path_from_handle(file: &File) -> io::Result<PathBuf> {
        std::fs::read_link(Path::new("/proc/self/fd").join(file.as_raw_fd().to_string()))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn path_from_handle(file: &File) -> io::Result<PathBuf> {
        use std::os::unix::ffi::OsStringExt;
        unsafe extern "C" {
            fn fcntl(fd: i32, command: i32, ...) -> i32;
        }
        const F_GETPATH: i32 = 50;
        const MAXPATHLEN: usize = 1024;
        let mut path = vec![0_u8; MAXPATHLEN];
        // F_GETPATH writes at most MAXPATHLEN bytes including the terminator.
        if unsafe { fcntl(file.as_raw_fd(), F_GETPATH, path.as_mut_ptr()) } == -1 {
            return Err(io::Error::last_os_error());
        }
        let n = path
            .iter()
            .position(|&byte| byte == 0)
            .ok_or(io::ErrorKind::InvalidData)?;
        path.truncate(n);
        Ok(std::ffi::OsString::from_vec(path).into())
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::{OsString, c_void};
    use std::fs::OpenOptions;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_SHARE_READ_WRITE: u32 = 0x3;

    pub(super) fn open_existing(path: &Path, access: Access) -> io::Result<File> {
        let write = matches!(access, Access::Write);
        OpenOptions::new()
            .read(!write)
            .write(write)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }

    pub(super) fn create_new(path: &Path, root: &Path) -> Result<File, RpcError> {
        let parent = path.parent().ok_or_else(unavailable)?;
        // Hold the verified directory without delete sharing during creation.
        let directory = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(parent)
            .map_err(|_| unavailable())?;
        let parent = verified_path(&directory, root, true)?;
        let name = path.file_name().ok_or_else(unavailable)?;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(parent.join(name))
            .map_err(|_| unavailable())
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFinalPathNameByHandleW(
            handle: *mut c_void,
            path: *mut u16,
            size: u32,
            flags: u32,
        ) -> u32;
    }

    pub(super) fn path_from_handle(file: &File) -> io::Result<PathBuf> {
        // The extended Windows path limit is 32,767 UTF-16 units.
        let mut path = vec![0_u16; 32_768];
        let size = path.len() as u32;
        // Zero selects the normalized path and DOS volume form used by canonicalize.
        let len =
            unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), path.as_mut_ptr(), size, 0) };
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        if len >= size {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(OsString::from_wide(&path[..len as usize]).into())
    }
}

#[cfg(not(any(
    target_os = "macos",
    windows,
    all(
        target_os = "linux",
        any(
            target_arch = "arm",
            target_arch = "aarch64",
            target_arch = "x86",
            target_arch = "x86_64",
            target_arch = "riscv64"
        )
    )
)))]
mod platform {
    use super::*;

    pub(super) fn open_existing(_path: &Path, _access: Access) -> io::Result<File> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn create_new(_path: &Path, _root: &Path) -> Result<File, RpcError> {
        Err(unavailable())
    }

    pub(super) fn path_from_handle(_file: &File) -> io::Result<PathBuf> {
        Err(io::ErrorKind::Unsupported.into())
    }
}
