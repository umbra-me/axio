use super::{Kind, kind, not_file};
use std::ffi::OsStr;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub(crate) struct Directory {
    path: PathBuf,
    _handles: Vec<File>,
}

const OPEN_REPARSE_POINT: u32 = 0x0020_0000;

impl Directory {
    pub(in crate::files) fn open(root: &Path, relative: &Path) -> io::Result<Self> {
        let path = if relative.as_os_str().is_empty() {
            root.to_path_buf()
        } else {
            root.join(relative)
        };
        let ancestors: Vec<_> = path.ancestors().filter(|path| path.has_root()).collect();
        let mut handles = Vec::new();
        for ancestor in ancestors.into_iter().rev() {
            // Keep each ancestor open without FILE_SHARE_DELETE so it cannot be
            // replaced while a child is opened or the directory is enumerated.
            let handle = OpenOptions::new()
                .read(true)
                .share_mode(3) // FILE_SHARE_READ | FILE_SHARE_WRITE
                .custom_flags(OPEN_REPARSE_POINT | 0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS
                .open(ancestor)?;
            if kind(&handle.metadata()?) != Kind::Directory {
                return Err(io::ErrorKind::NotADirectory.into());
            }
            handles.push(handle);
        }
        Ok(Self {
            path,
            _handles: handles,
        })
    }

    pub(in crate::files) fn same_as(&self, other: &Self) -> io::Result<bool> {
        Ok(self.path == other.path)
    }

    pub(in crate::files) fn open_file(&self, name: &OsStr) -> io::Result<File> {
        self.file_metadata(name)?;
        let path = self.path.join(name);
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(OPEN_REPARSE_POINT)
            .open(path)?;
        if kind(&file.metadata()?) != Kind::File {
            return Err(not_file());
        }
        Ok(file)
    }

    pub(in crate::files) fn file_metadata(&self, name: &OsStr) -> io::Result<Metadata> {
        let meta = fs::symlink_metadata(self.path.join(name))?;
        if kind(&meta) != Kind::File {
            return Err(not_file());
        }
        Ok(meta)
    }

    pub(in crate::files) fn create_file(&self, name: &OsStr) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.path.join(name))
    }

    pub(in crate::files) fn rename(&self, from: &OsStr, to: &OsStr) -> io::Result<()> {
        fs::rename(self.path.join(from), self.path.join(to))
    }

    pub(in crate::files) fn remove_file(&self, name: &OsStr) -> io::Result<()> {
        fs::remove_file(self.path.join(name))
    }

    pub(in crate::files) fn visit(&self, mut entry: impl FnMut(&OsStr, Kind)) -> io::Result<()> {
        for child in self.path.read_dir()? {
            let child = child?;
            entry(&child.file_name(), kind(&child.metadata()?));
        }
        Ok(())
    }
}
