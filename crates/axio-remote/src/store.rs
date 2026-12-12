use crate::ThreadView;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Computer {
    pub id: String,
    pub name: String,
    pub address: String,
    pub pin: String,
    pub device_id: String,
}

pub type Drafts = BTreeMap<String, BTreeMap<String, String>>;

#[derive(Debug)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            root: directory.into(),
        }
    }

    pub fn computers(&self) -> Vec<Computer> {
        read(&self.root.join("computers.json")).unwrap_or_default()
    }

    pub fn write_computers(&self, computers: &[Computer]) -> io::Result<()> {
        write(&self.root.join("computers.json"), &computers)
    }

    pub fn drafts(&self) -> Drafts {
        read(&self.root.join("drafts.json")).unwrap_or_default()
    }

    pub fn write_drafts(&self, drafts: &Drafts) -> io::Result<()> {
        write(&self.root.join("drafts.json"), drafts)
    }

    pub fn thread(&self, computer: &str, session: &str) -> Option<ThreadView> {
        read(&self.thread_path(computer, session).ok()?)
    }

    pub fn write_thread(&self, computer: &str, session: &str, view: &ThreadView) -> io::Result<()> {
        write(&self.thread_path(computer, session)?, view)
    }

    fn thread_path(&self, computer: &str, session: &str) -> io::Result<PathBuf> {
        Ok(self
            .root
            .join("threads")
            .join(component(computer)?)
            .join(component(session)?)
            .with_extension("json"))
    }
}

fn component(id: &str) -> io::Result<String> {
    if id.is_empty() || id.len() > 120 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid cache key length",
        ));
    }
    // Hex keeps arbitrary IDs inside the store on case-insensitive filesystems.
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut path = String::with_capacity(2 * id.len());
    for byte in id.bytes() {
        path.push(char::from(HEX[usize::from(byte >> 4)]));
        path.push(char::from(HEX[usize::from(byte & 15)]));
    }
    Ok(path)
}

fn read<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_reader(BufReader::new(fs::File::open(path).ok()?)).ok()
}

fn write(path: &Path, value: &impl Serialize) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent)?;
    let (temp, file) = loop {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let temp = parent.join(format!(".axio-cache-{}-{seq}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => break (temp, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let result = (|| {
        let mut writer = BufWriter::new(file);
        serde_json::to_writer(&mut writer, value)?;
        writer.flush()?;
        writer.get_ref().sync_all()?;
        drop(writer);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}
