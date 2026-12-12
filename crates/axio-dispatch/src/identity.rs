use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Identity {
    volume: u64,
    index: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Stamp {
    identity: Identity,
    modified_ns: i128,
}

impl Stamp {
    pub(crate) fn read(file: &File) -> io::Result<Self> {
        let time = file.metadata()?.modified()?;
        let modified_ns = match time.duration_since(UNIX_EPOCH) {
            Ok(span) => span.as_nanos() as i128,
            Err(error) => -(error.duration().as_nanos() as i128),
        };
        Ok(Self {
            identity: identity(file)?,
            modified_ns,
        })
    }
}

#[derive(Serialize)]
pub(crate) struct Pin {
    path: PathBuf,
    identity: Identity,
    directory: bool,
}

impl Pin {
    pub(crate) fn new(path: &Path, directory: bool) -> io::Result<Self> {
        let file = open(path, directory)?;
        Ok(Self {
            path: path.to_owned(),
            identity: identity(&file)?,
            directory,
        })
    }

    pub(crate) fn matches(&self) -> bool {
        open(&self.path, self.directory)
            .and_then(|file| identity(&file))
            .is_ok_and(|current| current == self.identity)
    }
}

fn open(path: &Path, directory: bool) -> io::Result<File> {
    let metadata = fs::symlink_metadata(path)?;
    if !matches_type(&metadata, directory) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected dispatch path type",
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    nonfollowing(&mut options);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_BACKUP_SEMANTICS enables directory handles;
        // FILE_FLAG_OPEN_REPARSE_POINT avoids following a replaced leaf.
        options.custom_flags(0x0220_0000);
    }
    let file = options.open(path)?;
    if !matches_type(&file.metadata()?, directory) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "dispatch path type changed",
        ));
    }
    Ok(file)
}

fn matches_type(meta: &fs::Metadata, directory: bool) -> bool {
    if directory {
        meta.is_dir()
    } else {
        meta.is_file()
    }
}

pub(crate) fn nonfollowing(options: &mut OpenOptions) {
    #[cfg(all(
        any(target_os = "linux", target_os = "macos"),
        any(target_arch = "x86_64", target_arch = "aarch64"),
        target_pointer_width = "64",
    ))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(target_os = "macos")]
        const FLAGS: i32 = 0x100 | 0x4;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        const FLAGS: i32 = 0x8000 | 0x800;
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        const FLAGS: i32 = 0x20000 | 0x800;
        options.custom_flags(FLAGS);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
}

#[cfg(unix)]
fn identity(file: &File) -> io::Result<Identity> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    Ok(Identity {
        volume: metadata.dev(),
        index: metadata.ino(),
    })
}

#[cfg(windows)]
#[repr(C)]
struct FileInformation {
    attributes: u32,
    creation_time: [u32; 2],
    last_access_time: [u32; 2],
    last_write_time: [u32; 2],
    volume_serial_number: u32,
    file_size_high: u32,
    file_size_low: u32,
    number_of_links: u32,
    file_index_high: u32,
    file_index_low: u32,
}

#[cfg(windows)]
fn identity(file: &File) -> io::Result<Identity> {
    use std::{ffi::c_void, mem::MaybeUninit, os::windows::io::AsRawHandle};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(file: *mut c_void, info: *mut FileInformation) -> i32;
    }

    let mut info = MaybeUninit::<FileInformation>::uninit();
    // Success initializes FileInformation for the open handle.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    Ok(Identity {
        volume: info.volume_serial_number.into(),
        index: (u64::from(info.file_index_high) << 32) | u64::from(info.file_index_low),
    })
}

#[cfg(all(test, windows))]
#[test]
fn windows_file_information_matches_kernel_layout() {
    use std::mem::{align_of, offset_of, size_of};
    assert_eq!(
        (size_of::<FileInformation>(), align_of::<FileInformation>()),
        (52, 4)
    );
    assert_eq!(offset_of!(FileInformation, volume_serial_number), 28);
    assert_eq!(offset_of!(FileInformation, file_index_high), 44);
    assert_eq!(offset_of!(FileInformation, file_index_low), 48);
}
