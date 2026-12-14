use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("storage I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("storage JSON failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("lock could not be acquired")]
    LockTimeout,
    #[error("storage path has no parent directory")]
    InvalidPath,
}

pub enum LoadOutcome<T> {
    Loaded(T),
    Missing,
    Corrupt {
        quarantined: PathBuf,
        backup: Option<T>,
    },
}

#[derive(Clone, Debug)]
pub struct JsonFileStore {
    path: PathBuf,
    backup: PathBuf,
    corrupt_marker: PathBuf,
}

impl JsonFileStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let backup = path.with_extension(format!(
            "{}bak",
            path.extension()
                .and_then(|value| value.to_str())
                .map(|value| format!("{value}."))
                .unwrap_or_default()
        ));
        let corrupt_marker = PathBuf::from(format!("{}.corrupt", path.to_string_lossy()));
        Self {
            path,
            backup,
            corrupt_marker,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn backup_path(&self) -> &Path {
        &self.backup
    }

    pub fn backup_modified_at(&self) -> Option<SystemTime> {
        fs::metadata(&self.backup)
            .and_then(|metadata| metadata.modified())
            .ok()
    }

    pub fn peek<T: DeserializeOwned>(&self) -> Result<LoadOutcome<T>, StorageError> {
        if !self.path.exists() {
            if self.corrupt_marker.exists() {
                return Ok(LoadOutcome::Corrupt {
                    quarantined: self.corrupt_marker.clone(),
                    backup: self.read_backup(),
                });
            }
            return Ok(LoadOutcome::Missing);
        }
        match read_json(&self.path) {
            Ok(value) => Ok(LoadOutcome::Loaded(value)),
            Err(_) => Ok(LoadOutcome::Corrupt {
                quarantined: self.corrupt_marker.clone(),
                backup: self.read_backup(),
            }),
        }
    }

    pub fn load<T: DeserializeOwned>(&self) -> Result<LoadOutcome<T>, StorageError> {
        match self.peek::<T>()? {
            LoadOutcome::Corrupt { .. } if self.path.exists() => {
                let quarantined = quarantine(&self.path)?;
                self.write_marker(&quarantined)?;
                Ok(LoadOutcome::Corrupt {
                    quarantined,
                    backup: self.read_backup(),
                })
            }
            outcome => Ok(outcome),
        }
    }

    pub fn save<T: Serialize>(&self, value: &T) -> Result<(), StorageError> {
        self.write(value, true)
    }

    /// Writes restored data without rotating the existing `.bak`.
    pub fn write_restored<T: Serialize>(&self, value: &T) -> Result<(), StorageError> {
        self.write(value, false)
    }

    pub fn backup_value<T: DeserializeOwned>(&self) -> Result<T, StorageError> {
        read_json(&self.backup)
    }

    fn write<T: Serialize>(&self, value: &T, keep_backup: bool) -> Result<(), StorageError> {
        let parent = self.path.parent().ok_or(StorageError::InvalidPath)?;
        fs::create_dir_all(parent)?;
        if keep_backup && self.path.exists() {
            fs::copy(&self.path, &self.backup)?;
        }
        let bytes = serde_json::to_vec_pretty(value)?;
        let temporary = temporary_path(&self.path);
        {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }
        atomic_replace(&temporary, &self.path)?;
        let _ = fs::remove_file(&self.corrupt_marker);
        Ok(())
    }

    fn read_backup<T: DeserializeOwned>(&self) -> Option<T> {
        if self.backup.exists() {
            read_json(&self.backup).ok()
        } else {
            None
        }
    }

    fn write_marker(&self, quarantined: &Path) -> Result<(), StorageError> {
        fs::write(
            &self.corrupt_marker,
            quarantined.to_string_lossy().as_bytes(),
        )?;
        Ok(())
    }
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, StorageError> {
    let mut bytes = Vec::new();
    File::open(path)?.read_to_end(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn temporary_path(path: &Path) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or_default();
    path.with_extension(format!("tmp-{}-{nonce}", std::process::id()))
}

fn quarantine(path: &Path) -> Result<PathBuf, StorageError> {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or_default();
    let target = path.with_extension(format!("corrupt-{nonce}"));
    fs::rename(path, &target)?;
    Ok(target)
}

#[cfg(windows)]
fn atomic_replace(source: &Path, target: &Path) -> Result<(), StorageError> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    let source = source
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let target = target
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let result = unsafe {
        MoveFileExW(
            source.as_ptr(),
            target.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        return Err(StorageError::Io(io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(not(windows))]
fn atomic_replace(source: &Path, target: &Path) -> Result<(), StorageError> {
    fs::rename(source, target)?;
    Ok(())
}

pub trait Gate: Send + Sync + 'static {
    fn acquire(&self, timeout: Duration) -> Result<GateGuard, StorageError>;
}

pub struct GateGuard {
    release: Option<Box<dyn FnOnce()>>,
}

impl GateGuard {
    pub fn new(release: impl FnOnce() + 'static) -> Self {
        Self {
            release: Some(Box::new(release)),
        }
    }
}

impl Drop for GateGuard {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct InProcessGate {
    held: Arc<AtomicBool>,
}

impl Gate for InProcessGate {
    fn acquire(&self, timeout: Duration) -> Result<GateGuard, StorageError> {
        let deadline = SystemTime::now() + timeout;
        loop {
            if self
                .held
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                let held = Arc::clone(&self.held);
                return Ok(GateGuard::new(move || {
                    held.store(false, Ordering::Release);
                }));
            }
            if SystemTime::now() >= deadline {
                return Err(StorageError::LockTimeout);
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(windows)]
#[derive(Clone, Debug)]
pub struct NamedGate {
    name: Arc<Vec<u16>>,
}

#[cfg(windows)]
impl NamedGate {
    pub fn new(name: &str) -> Self {
        let mut wide = name.encode_utf16().collect::<Vec<_>>();
        wide.push(0);
        Self {
            name: Arc::new(wide),
        }
    }
}

#[cfg(windows)]
impl Gate for NamedGate {
    fn acquire(&self, timeout: Duration) -> Result<GateGuard, StorageError> {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT},
            System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject},
        };

        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, self.name.as_ptr()) };
        if handle.is_null() {
            return Err(StorageError::Io(io::Error::last_os_error()));
        }
        let timeout_ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
        let wait = unsafe { WaitForSingleObject(handle, timeout_ms) };
        match wait {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(GateGuard::new(move || unsafe {
                ReleaseMutex(handle);
                CloseHandle(handle);
            })),
            WAIT_TIMEOUT => {
                unsafe {
                    CloseHandle(handle);
                }
                Err(StorageError::LockTimeout)
            }
            _ => {
                let error = io::Error::last_os_error();
                unsafe {
                    CloseHandle(handle);
                }
                Err(StorageError::Io(error))
            }
        }
    }
}

pub fn default_gate(name: &str) -> Box<dyn Gate> {
    #[cfg(windows)]
    {
        Box::new(NamedGate::new(name))
    }
    #[cfg(not(windows))]
    {
        let _ = name;
        Box::new(InProcessGate::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, Deserialize, PartialEq, serde::Serialize)]
    struct Value {
        number: u32,
    }

    fn temp_dir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "veyrix-remote-dev-test-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn json_store_round_trips_and_keeps_a_backup() {
        let directory = temp_dir("json");
        let store = JsonFileStore::new(directory.join("value.json"));
        store.save(&Value { number: 1 }).unwrap();
        store.save(&Value { number: 2 }).unwrap();

        let LoadOutcome::Loaded(value) = store.load::<Value>().unwrap() else {
            panic!("expected loaded value");
        };
        assert_eq!(value, Value { number: 2 });
        let backup: Value =
            serde_json::from_slice(&fs::read(store.backup_path()).unwrap()).unwrap();
        assert_eq!(backup, Value { number: 1 });
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn corrupt_json_is_quarantined_and_backup_is_exposed() {
        let directory = temp_dir("corrupt");
        let store = JsonFileStore::new(directory.join("value.json"));
        store.save(&Value { number: 1 }).unwrap();
        store.save(&Value { number: 2 }).unwrap();
        fs::write(store.path(), b"not json").unwrap();

        let LoadOutcome::Corrupt { backup, .. } = store.load::<Value>().unwrap() else {
            panic!("expected corruption");
        };
        assert_eq!(backup, Some(Value { number: 1 }));
        assert!(!store.path().exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn corruption_marker_keeps_the_store_corrupt_until_restored() {
        let directory = temp_dir("corrupt-marker");
        let store = JsonFileStore::new(directory.join("value.json"));
        store.save(&Value { number: 1 }).unwrap();
        store.save(&Value { number: 2 }).unwrap();
        fs::write(store.path(), b"not json").unwrap();

        assert!(matches!(
            store.load::<Value>().unwrap(),
            LoadOutcome::Corrupt { .. }
        ));
        assert!(matches!(
            store.load::<Value>().unwrap(),
            LoadOutcome::Corrupt { .. }
        ));
        assert_eq!(store.backup_value::<Value>().unwrap(), Value { number: 1 });

        store.write_restored(&Value { number: 1 }).unwrap();
        let LoadOutcome::Loaded(value) = store.load::<Value>().unwrap() else {
            panic!("expected restored value");
        };
        assert_eq!(value, Value { number: 1 });
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn in_process_gate_serializes_and_times_out() {
        let gate = InProcessGate::default();
        let first = gate.acquire(Duration::from_millis(50)).unwrap();
        assert!(matches!(
            gate.acquire(Duration::from_millis(20)),
            Err(StorageError::LockTimeout)
        ));
        drop(first);
        assert!(gate.acquire(Duration::from_millis(50)).is_ok());
    }
}
