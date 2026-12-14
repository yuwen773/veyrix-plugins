use crate::{
    model::{LifecycleFile, ModelError},
    storage::{Gate, GateGuard, JsonFileStore, LoadOutcome, StorageError},
};
use std::{sync::Arc, time::Duration};
use thiserror::Error;

#[cfg(test)]
use crate::model::LifecycleState;
#[cfg(test)]
use chrono::{DateTime, FixedOffset};

pub enum LifecycleLoad {
    Loaded(LifecycleFile),
    Missing,
    Corrupt { quarantined: std::path::PathBuf },
}

#[derive(Debug, Error)]
pub enum LifecycleError {
    #[error("lifecycle storage failed: {0}")]
    Storage(#[from] StorageError),
    #[error("lifecycle state is corrupt")]
    Corrupt,
    #[error("lifecycle state is invalid: {0}")]
    Model(#[from] ModelError),
    #[error("enabling or pausing requires a suppression watermark")]
    WatermarkRequired,
}

pub struct LifecycleStore {
    store: JsonFileStore,
    gate: Arc<dyn Gate>,
    foreground: Option<LifecycleFile>,
}

impl LifecycleStore {
    pub fn new(store: JsonFileStore, gate: Arc<dyn Gate>) -> Self {
        Self {
            store,
            gate,
            foreground: None,
        }
    }

    /// A foreground RPC has no persistent scheduler. Never override an existing
    /// lifecycle file (including maintenance, uninstall or recovery state).
    pub fn foreground(mut self, state: crate::LifecycleState) -> Self {
        self.foreground = Some(LifecycleFile {
            state,
            ..LifecycleFile::default()
        });
        self
    }

    pub fn read(&self) -> Result<LifecycleLoad, LifecycleError> {
        self.read_readonly()
    }

    pub fn read_readonly(&self) -> Result<LifecycleLoad, LifecycleError> {
        match self.store.peek::<LifecycleFile>()? {
            LoadOutcome::Loaded(value) => {
                value.validate()?;
                Ok(LifecycleLoad::Loaded(value))
            }
            LoadOutcome::Missing => Ok(self
                .foreground
                .clone()
                .map(LifecycleLoad::Loaded)
                .unwrap_or(LifecycleLoad::Missing)),
            LoadOutcome::Corrupt { quarantined, .. } => Ok(LifecycleLoad::Corrupt { quarantined }),
        }
    }

    pub fn acquire_gate(&self, timeout: Duration) -> Result<GateGuard, LifecycleError> {
        Ok(self.gate.acquire(timeout)?)
    }

    #[cfg(test)]
    pub fn transition(
        &self,
        state: LifecycleState,
        suppress_before: Option<DateTime<FixedOffset>>,
        pre_update_state: Option<LifecycleState>,
        update_transaction_id: Option<String>,
    ) -> Result<LifecycleFile, LifecycleError> {
        let _guard = self.gate.acquire(Duration::from_secs(5))?;
        let mut current = self.load_mutable()?;
        if matches!(state, LifecycleState::Enabled | LifecycleState::Paused)
            && suppress_before.is_none()
        {
            return Err(LifecycleError::WatermarkRequired);
        }
        current.suppress_before = max_watermark(current.suppress_before, suppress_before);
        current.state = state;
        current.lifecycle_epoch = current.lifecycle_epoch.saturating_add(1);
        current.pre_update_state = pre_update_state;
        current.update_transaction_id = update_transaction_id;
        self.store.save(&current)?;
        Ok(current)
    }

    #[cfg(test)]
    pub fn advance_watermark(
        &self,
        suppress_before: DateTime<FixedOffset>,
    ) -> Result<LifecycleFile, LifecycleError> {
        let _guard = self.gate.acquire(Duration::from_secs(5))?;
        let mut current = self.load_mutable()?;
        current.suppress_before = max_watermark(current.suppress_before, Some(suppress_before));
        current.lifecycle_epoch = current.lifecycle_epoch.saturating_add(1);
        self.store.save(&current)?;
        Ok(current)
    }

    #[cfg(test)]
    fn load_mutable(&self) -> Result<LifecycleFile, LifecycleError> {
        match self.store.load::<LifecycleFile>()? {
            LoadOutcome::Loaded(value) => {
                value.validate()?;
                Ok(value)
            }
            LoadOutcome::Missing => Ok(LifecycleFile::default()),
            LoadOutcome::Corrupt { .. } => Err(LifecycleError::Corrupt),
        }
    }
}

#[cfg(test)]
pub fn max_watermark(
    left: Option<DateTime<FixedOffset>>,
    right: Option<DateTime<FixedOffset>>,
) -> Option<DateTime<FixedOffset>> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.max(right)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::InProcessGate;
    use std::{
        fs,
        sync::atomic::{AtomicU64, Ordering},
    };

    static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    fn store() -> (LifecycleStore, std::path::PathBuf) {
        let directory = std::env::temp_dir().join(format!(
            "veyrix-remote-dev-lifecycle-{}-{}",
            std::process::id(),
            NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        (
            LifecycleStore::new(
                JsonFileStore::new(directory.join("lifecycle.json")),
                Arc::new(InProcessGate::default()),
            ),
            directory,
        )
    }

    #[test]
    fn transition_increments_epoch_and_never_moves_watermark_backwards() {
        let (store, directory) = store();
        let first = DateTime::parse_from_rfc3339("2026-12-13T18:00:00+08:00").unwrap();
        let second = DateTime::parse_from_rfc3339("2026-12-13T19:00:00+08:00").unwrap();
        let earlier = DateTime::parse_from_rfc3339("2026-12-13T17:00:00+08:00").unwrap();
        let value = store
            .transition(LifecycleState::Enabled, Some(first), None, None)
            .unwrap();
        assert_eq!(value.lifecycle_epoch, 1);
        let value = store
            .transition(LifecycleState::Paused, Some(second), None, None)
            .unwrap();
        assert_eq!(value.suppress_before, Some(second));
        let value = store
            .transition(LifecycleState::Enabled, Some(earlier), None, None)
            .unwrap();
        assert_eq!(value.suppress_before, Some(second));
        assert_eq!(value.lifecycle_epoch, 3);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn enabling_without_a_watermark_is_rejected() {
        let (store, directory) = store();
        store
            .transition(
                LifecycleState::Enabled,
                Some(DateTime::parse_from_rfc3339("2026-12-13T17:00:00+08:00").unwrap()),
                None,
                None,
            )
            .unwrap();
        assert!(matches!(
            store.transition(LifecycleState::Enabled, None, None, None),
            Err(LifecycleError::WatermarkRequired)
        ));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn reading_a_corrupt_lifecycle_does_not_quarantine_it() {
        let (store, directory) = store();
        let path = directory.join("lifecycle.json");
        fs::write(&path, b"not json").unwrap();

        assert!(matches!(
            store.read().unwrap(),
            LifecycleLoad::Corrupt { .. }
        ));
        assert!(path.exists());
        assert!(!directory.join("lifecycle.json.corrupt").exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn advancing_the_watermark_never_moves_it_backwards() {
        let (store, directory) = store();
        let later = DateTime::parse_from_rfc3339("2026-12-14T00:00:00+08:00").unwrap();
        let earlier = DateTime::parse_from_rfc3339("2026-12-13T00:00:00+08:00").unwrap();
        store.advance_watermark(later).unwrap();
        let value = store.advance_watermark(earlier).unwrap();
        assert_eq!(value.suppress_before, Some(later));
        fs::remove_dir_all(directory).unwrap();
    }
}
