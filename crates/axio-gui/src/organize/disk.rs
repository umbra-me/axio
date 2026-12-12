use super::{
    Category, ChangeError, Durability, InvalidFile, LoadWarning, MAX_CATEGORY_NAME_BYTES,
    MAX_ENTRIES, ProjectState, Recovery, Store, StoredThread, ThreadState, Update, UpdateError,
};
use serde::de::{self, IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const VERSION: u64 = 1;
pub(super) const MAX_BYTES: usize = 4 * 1024 * 1024;

impl Store {
    /// Opens a snapshot and discards temporary files left by an interrupted
    /// update. A newer or over-limit file remains in place and is read-only.
    pub fn load(path: &Path) -> io::Result<(Self, Option<LoadWarning>)> {
        if !parent(path).try_exists()? {
            return Ok((Self::default(), None));
        }
        let _lock = lock(path)?;
        load_locked(path)
    }

    /// Applies a change to the latest snapshot under the same file lock used
    /// for publication. An edit or write failure leaves a valid old snapshot
    /// in place. Run on a background thread because it performs blocking I/O.
    ///
    /// The temporary file is synced and renamed on every platform. Unix
    /// snapshots use mode 0600 and sync the containing directory. Windows
    /// uses inherited ACLs and retries sharing violations during rename.
    pub fn update<T>(
        path: &Path,
        change: impl FnOnce(&mut Self) -> Result<T, ChangeError>,
    ) -> Result<Update<T>, UpdateError> {
        let _lock = lock(path).map_err(UpdateError::Load)?;
        let (mut store, warning) = load_locked(path).map_err(UpdateError::Load)?;
        if let Some(LoadWarning::ReadOnly(reason)) = warning {
            return Err(UpdateError::ReadOnly(reason));
        }
        let value = change(&mut store).map_err(UpdateError::Change)?;
        let durability = save_locked(&store, path).map_err(|error| {
            if error.kind() == io::ErrorKind::FileTooLarge {
                UpdateError::TooLarge
            } else {
                UpdateError::Save(error)
            }
        })?;
        Ok(Update {
            store,
            value,
            warning,
            durability,
        })
    }
}

fn load_locked(path: &Path) -> io::Result<(Store, Option<LoadWarning>)> {
    clean_temps(path)?;
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(io::Error::other("organisation path is not a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok((Store::default(), None));
        }
        Err(error) => return Err(error),
    }
    match read(File::open(path)?)? {
        Ok(store) => Ok((store, None)),
        Err(reason)
            if matches!(reason, InvalidFile::TooLarge)
                || matches!(reason, InvalidFile::UnsupportedVersion(version) if version > VERSION) =>
        {
            Ok((Store::default(), Some(LoadWarning::ReadOnly(reason))))
        }
        Err(reason) => {
            let preserved_at = reserve_backup(path)?;
            let durability = publish(path, &preserved_at, sync_parent).inspect_err(|_| {
                let _ = fs::remove_file(&preserved_at);
            })?;
            Ok((
                Store::default(),
                Some(LoadWarning::Recovered(Recovery {
                    reason,
                    preserved_at,
                    durability,
                })),
            ))
        }
    }
}

fn save_locked(store: &Store, path: &Path) -> io::Result<Durability> {
    let temp_path = suffixed(path, ".tmp");
    let temp = private_options().create_new(true).open(&temp_path)?;
    let result = (|| {
        let mut output = BufWriter::new(Capped {
            file: temp,
            remaining: MAX_BYTES,
        });
        serde_json::to_writer(&mut output, &Snapshot::from(store))?;
        output.flush()?;
        let file = &output.get_ref().file;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.sync_all()?;
        drop(output);
        publish(&temp_path, path, sync_parent)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

fn read(file: File) -> io::Result<Result<Store, InvalidFile>> {
    if file.metadata()?.len() > MAX_BYTES as u64 {
        return Ok(Err(InvalidFile::TooLarge));
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Ok(Err(InvalidFile::TooLarge));
    }
    Ok(decode(&bytes))
}

fn lock(path: &Path) -> io::Result<File> {
    let path = suffixed(path, ".lock");
    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() => {
            return Err(io::Error::other("organisation lock is not a regular file"));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let file = private_options().create(true).truncate(false).open(path)?;
    file.lock()?;
    Ok(file)
}

fn private_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    name.into()
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn clean_temps(path: &Path) -> io::Result<()> {
    let prefix = suffixed(path, ".tmp");
    let name = prefix
        .file_name()
        .ok_or_else(|| io::Error::other("missing organisation filename"))?;
    for entry in fs::read_dir(parent(path))? {
        let entry = entry?;
        let filename = entry.file_name();
        if let Some(suffix) = filename
            .as_encoded_bytes()
            .strip_prefix(name.as_encoded_bytes())
            && (suffix.is_empty() || is_old_temp_suffix(suffix))
            && !entry.file_type()?.is_dir()
        {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn is_old_temp_suffix(suffix: &[u8]) -> bool {
    let Some(suffix) = suffix.strip_prefix(b".") else {
        return false;
    };
    let mut parts = suffix.splitn(2, |&byte| byte == b'.');
    let (Some(pid), Some(sequence)) = (parts.next(), parts.next()) else {
        return false;
    };
    !pid.is_empty()
        && !sequence.is_empty()
        && pid.iter().all(u8::is_ascii_digit)
        && sequence.iter().all(u8::is_ascii_digit)
}

fn reserve_backup(path: &Path) -> io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let suffix = format!(
            ".invalid.{}.{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let candidate = suffixed(path, &suffix);
        match private_options().create_new(true).open(&candidate) {
            Ok(_) => return Ok(candidate),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

pub(super) fn publish(
    from: &Path,
    to: &Path,
    sync_directory: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<Durability> {
    retry_rename(cfg!(windows), || fs::rename(from, to), std::thread::sleep)?;
    Ok(match sync_directory(to) {
        Ok(()) => Durability::Confirmed,
        Err(error) => Durability::Unconfirmed(error),
    })
}

pub(super) fn retry_rename(
    retry_permission: bool,
    mut rename: impl FnMut() -> io::Result<()>,
    mut wait: impl FnMut(Duration),
) -> io::Result<()> {
    const WINDOWS_SHARING_VIOLATION: i32 = 32;
    for delay in [5, 10, 20] {
        match rename() {
            Err(error)
                if retry_permission
                    && (error.kind() == io::ErrorKind::PermissionDenied
                        || error.raw_os_error() == Some(WINDOWS_SHARING_VIOLATION)) =>
            {
                wait(Duration::from_millis(delay));
            }
            result => return result,
        }
    }
    rename()
}

#[cfg(unix)]
fn sync_parent(path: &Path) -> io::Result<()> {
    File::open(parent(path))?.sync_all()
}

#[cfg(not(unix))]
fn sync_parent(_: &Path) -> io::Result<()> {
    Ok(())
}

struct Capped {
    file: File,
    remaining: usize,
}

impl Write for Capped {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.remaining {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "organisation file exceeds 4 MiB",
            ));
        }
        let written = self.file.write(bytes)?;
        self.remaining -= written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[derive(Deserialize)]
struct Version {
    version: u64,
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    version: u64,
    next_category_id: u64,
    categories: Entries<Category>,
    threads: Entries<DiskThread>,
    projects: Entries<DiskProject>,
}

#[derive(Serialize, Deserialize)]
struct DiskThread {
    #[serde(with = "native_path")]
    id: PathBuf,
    #[serde(with = "native_path")]
    path_hint: PathBuf,
    state: ThreadState,
}

#[derive(Serialize, Deserialize)]
struct DiskProject {
    #[serde(with = "native_path")]
    key: PathBuf,
    state: ProjectState,
}

impl From<&Store> for Snapshot {
    fn from(store: &Store) -> Self {
        Self {
            version: VERSION,
            next_category_id: store.next_category_id,
            categories: Entries::new(store.categories.values().cloned().collect()),
            threads: Entries::new(
                store
                    .threads
                    .iter()
                    .flat_map(|(id, entries)| {
                        entries.iter().map(move |entry| DiskThread {
                            id: PathBuf::from(id),
                            path_hint: entry.path_hint.clone(),
                            state: entry.state,
                        })
                    })
                    .collect(),
            ),
            projects: Entries::new(
                store
                    .projects
                    .iter()
                    .map(|(key, &state)| DiskProject {
                        key: key.clone(),
                        state,
                    })
                    .collect(),
            ),
        }
    }
}

fn decode(bytes: &[u8]) -> Result<Store, InvalidFile> {
    use InvalidFile::Malformed;
    // Resolve the version before validating fields specific to this schema.
    let version: Version = serde_json::from_slice(bytes).map_err(|_| Malformed)?;
    if version.version != VERSION {
        return Err(InvalidFile::UnsupportedVersion(version.version));
    }
    let snapshot: Snapshot = serde_json::from_slice(bytes).map_err(|_| Malformed)?;
    let Snapshot {
        next_category_id,
        categories,
        threads,
        projects,
        ..
    } = snapshot;
    if categories.overflow
        || threads.overflow
        || projects.overflow
        || categories.values.len() + threads.values.len() + projects.values.len() > MAX_ENTRIES
    {
        return Err(InvalidFile::TooManyEntries);
    }
    if next_category_id == 0 {
        return Err(Malformed);
    }
    let mut store = Store {
        next_category_id,
        thread_count: threads.values.len(),
        ..Store::default()
    };
    for category in categories.values {
        if category.id == 0
            || category.id >= next_category_id
            || category.name.len() > MAX_CATEGORY_NAME_BYTES
            || store.categories.insert(category.id, category).is_some()
        {
            return Err(Malformed);
        }
    }
    for category in store.categories.values() {
        store.check_parent(category.parent).map_err(|_| Malformed)?;
    }
    for DiskThread {
        id,
        path_hint,
        state,
    } in threads.values
    {
        if id.as_os_str().is_empty()
            || path_hint.as_os_str().is_empty()
            || state == ThreadState::default()
            || state
                .category
                .is_some_and(|id| !store.categories.contains_key(&id))
        {
            return Err(Malformed);
        }
        store
            .threads
            .entry(id.into_os_string())
            .or_default()
            .push(StoredThread { path_hint, state });
    }
    for entries in store.threads.values_mut() {
        entries.sort_unstable_by(|a, b| a.path_hint.cmp(&b.path_hint));
        if entries
            .windows(2)
            .any(|pair| pair[0].path_hint == pair[1].path_hint)
        {
            return Err(Malformed);
        }
    }
    for DiskProject { key, state } in projects.values {
        if state == ProjectState::default() || store.projects.insert(key, state).is_some() {
            return Err(Malformed);
        }
    }
    Ok(store)
}

#[derive(Serialize)]
#[serde(transparent)]
struct Entries<T> {
    values: Vec<T>,
    #[serde(skip)]
    overflow: bool,
}

impl<T> Entries<T> {
    fn new(values: Vec<T>) -> Self {
        Self {
            values,
            overflow: false,
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Entries<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Bounded<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for Bounded<T> {
            type Value = Entries<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an array of organisation entries")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut entries = Entries::new(Vec::new());
                while entries.values.len() < MAX_ENTRIES {
                    let Some(entry) = seq.next_element()? else {
                        return Ok(entries);
                    };
                    entries.values.push(entry);
                }
                while seq.next_element::<IgnoredAny>()?.is_some() {
                    entries.overflow = true;
                }
                Ok(entries)
            }
        }
        deserializer.deserialize_seq(Bounded(PhantomData))
    }
}

mod native_path {
    use super::*;
    use serde::Serializer;

    pub(super) fn serialize<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
        match path.to_str() {
            Some(text) => serializer.serialize_str(text),
            None => path.as_os_str().serialize(serializer),
        }
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<PathBuf, D::Error> {
        struct NativePath;
        impl<'de> Visitor<'de> for NativePath {
            type Value = PathBuf;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a Unicode or native path")
            }

            fn visit_str<E: de::Error>(self, path: &str) -> Result<PathBuf, E> {
                Ok(path.into())
            }

            fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<PathBuf, A::Error> {
                OsString::deserialize(de::value::MapAccessDeserializer::new(map)).map(PathBuf::from)
            }
        }
        deserializer.deserialize_any(NativePath)
    }
}
