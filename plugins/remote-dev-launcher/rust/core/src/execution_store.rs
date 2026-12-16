use crate::{
    model::{
        AppId, AttemptRecord, AttemptState, ExecutionResult, ExecutionStoreData, ModelError,
        SCHEMA_VERSION, Trigger,
    },
    storage::{Gate, JsonFileStore, LoadOutcome, StorageError},
};
use chrono::{DateTime, FixedOffset, NaiveDate};
use std::{sync::Arc, time::Duration};
use thiserror::Error;

pub enum ExecutionLoad {
    Loaded(ExecutionStoreData),
    Missing,
    Corrupt {
        backup: Option<ExecutionStoreData>,
        quarantined: std::path::PathBuf,
    },
}

#[derive(Debug, Error)]
pub enum ExecutionError {
    #[error("execution storage failed: {0}")]
    Storage(#[from] StorageError),
    #[error("execution store is corrupt")]
    Corrupt,
    #[error("execution store is invalid: {0}")]
    Model(#[from] ModelError),
    #[error("attempt {0} was not found")]
    AttemptNotFound(String),
    #[error("an attempt is still in progress")]
    AttemptInProgress,
}

pub struct ExecutionHistoryStore {
    store: JsonFileStore,
    gate: Arc<dyn Gate>,
}

impl ExecutionHistoryStore {
    pub fn new(store: JsonFileStore, gate: Arc<dyn Gate>) -> Self {
        Self { store, gate }
    }

    pub fn load(&self) -> Result<ExecutionLoad, ExecutionError> {
        let _guard = self.gate.acquire(Duration::from_secs(3))?;
        match self.store.load::<ExecutionStoreData>()? {
            LoadOutcome::Loaded(data) => {
                let migrated = data.schema_version < SCHEMA_VERSION;
                let data = data.migrate()?;
                if migrated {
                    self.store.save(&data)?;
                }
                Ok(ExecutionLoad::Loaded(data))
            }
            LoadOutcome::Missing => Ok(ExecutionLoad::Missing),
            LoadOutcome::Corrupt {
                quarantined,
                backup,
            } => Ok(ExecutionLoad::Corrupt {
                backup,
                quarantined,
            }),
        }
    }

    pub fn load_readonly(&self) -> Result<ExecutionLoad, ExecutionError> {
        let _guard = self.gate.acquire(Duration::from_secs(3))?;
        match self.store.peek::<ExecutionStoreData>()? {
            LoadOutcome::Loaded(data) => {
                let data = data.migrate()?;
                Ok(ExecutionLoad::Loaded(data))
            }
            LoadOutcome::Missing => Ok(ExecutionLoad::Missing),
            LoadOutcome::Corrupt {
                quarantined,
                backup,
            } => Ok(ExecutionLoad::Corrupt {
                backup,
                quarantined,
            }),
        }
    }

    pub fn backup_modified_at(&self) -> Option<std::time::SystemTime> {
        self.store.backup_modified_at()
    }

    pub fn begin_attempt(&self, attempt: AttemptRecord) -> Result<(), ExecutionError> {
        let _guard = self.gate.acquire(Duration::from_secs(3))?;
        let mut data = self.load_mutable()?;
        data.recent.push(attempt);
        data.store_revision = data.store_revision.saturating_add(1);
        self.store.save(&data)?;
        Ok(())
    }

    pub fn has_launching(&self, app: AppId) -> Result<bool, ExecutionError> {
        let _guard = self.gate.acquire(Duration::from_secs(3))?;
        let data = self.load_mutable()?;
        Ok(data
            .recent
            .iter()
            .any(|record| record.app_id == app && record.state == AttemptState::Launching))
    }

    pub fn complete_attempt(
        &self,
        attempt_id: &str,
        state: AttemptState,
        pid: Option<u32>,
        error_code: Option<String>,
        now: DateTime<FixedOffset>,
    ) -> Result<AttemptRecord, ExecutionError> {
        let _guard = self.gate.acquire(Duration::from_secs(3))?;
        let mut data = self.load_mutable()?;
        let index = data
            .recent
            .iter()
            .position(|record| record.attempt_id == attempt_id)
            .ok_or_else(|| ExecutionError::AttemptNotFound(attempt_id.to_owned()))?;
        {
            let record = &mut data.recent[index];
            record.state = state;
            record.pid = pid;
            record.error_code = error_code.clone();
        }
        let record = data.recent[index].clone();
        apply_result(&mut data, &record, now);
        data.store_revision = data.store_revision.saturating_add(1);
        data.prune_recent(now);
        self.store.save(&data)?;
        Ok(record)
    }

    pub fn record_result(
        &self,
        attempt: AttemptRecord,
        now: DateTime<FixedOffset>,
    ) -> Result<(), ExecutionError> {
        let _guard = self.gate.acquire(Duration::from_secs(3))?;
        let mut data = self.load_mutable()?;
        data.recent.push(attempt.clone());
        apply_result(&mut data, &attempt, now);
        data.store_revision = data.store_revision.saturating_add(1);
        data.prune_recent(now);
        self.store.save(&data)?;
        Ok(())
    }

    pub fn recover_launching(
        &self,
        now: DateTime<FixedOffset>,
        mut is_running: impl FnMut(AppId) -> bool,
    ) -> Result<Vec<AttemptRecord>, ExecutionError> {
        let _guard = self.gate.acquire(Duration::from_secs(3))?;
        let mut data = self.load_mutable()?;
        let mut recovered = Vec::new();
        for record in &mut data.recent {
            if record.state != AttemptState::Launching {
                continue;
            }
            let running = is_running(record.app_id);
            record.state = if running {
                AttemptState::AlreadyRunning
            } else {
                AttemptState::Failed
            };
            record.error_code = if running {
                None
            } else {
                Some("interrupted_unknown".to_owned())
            };
            recovered.push(record.clone());
        }
        for record in &recovered {
            apply_result(&mut data, record, now);
        }
        if !recovered.is_empty() {
            data.store_revision = data.store_revision.saturating_add(1);
            self.store.save(&data)?;
        }
        Ok(recovered)
    }

    /// Release a single consumed occurrence date so a schedule saved later in
    /// the same day can fire at its new, still-upcoming time point. Other
    /// dates and the attempt history stay untouched.
    pub fn release_occurrence(&self, app: AppId, date: NaiveDate) -> Result<bool, ExecutionError> {
        let _guard = self.gate.acquire(Duration::from_secs(3))?;
        let mut data = self.load_mutable()?;
        let state = data.app_mut(app);
        let before = state.consumed_occurrence_dates.len();
        state
            .consumed_occurrence_dates
            .retain(|value| *value != date);
        if state.consumed_occurrence_dates.len() == before {
            return Ok(false);
        }
        state.last_consumed_occurrence_date = state.consumed_occurrence_dates.last().copied();
        data.store_revision = data.store_revision.saturating_add(1);
        self.store.save(&data)?;
        Ok(true)
    }

    pub fn restore_backup(
        &self,
        today: NaiveDate,
        now: DateTime<FixedOffset>,
    ) -> Result<ExecutionStoreData, ExecutionError> {
        let _guard = self.gate.acquire(Duration::from_secs(3))?;
        let data: ExecutionStoreData = self.store.backup_value()?;
        let mut data = data.migrate()?;
        if data
            .recent
            .iter()
            .any(|record| record.state == AttemptState::Launching)
        {
            return Err(ExecutionError::AttemptInProgress);
        }
        for app in AppId::ALL {
            data.app_mut(app).consume(today);
        }
        data.store_revision = data.store_revision.saturating_add(1);
        data.prune_recent(now);
        self.store.write_restored(&data)?;
        Ok(data)
    }

    fn load_mutable(&self) -> Result<ExecutionStoreData, ExecutionError> {
        match self.store.load::<ExecutionStoreData>()? {
            LoadOutcome::Loaded(data) => Ok(data.migrate()?),
            LoadOutcome::Missing => Ok(ExecutionStoreData::default()),
            LoadOutcome::Corrupt { .. } => Err(ExecutionError::Corrupt),
        }
    }
}

fn apply_result(data: &mut ExecutionStoreData, record: &AttemptRecord, now: DateTime<FixedOffset>) {
    let Some(result) = record.state.result() else {
        return;
    };
    let app = data.app_mut(record.app_id);
    app.last_result = Some(result);
    app.last_attempt_at = Some(now);
    app.last_error_code = record.error_code.clone();
    if result == ExecutionResult::Launched {
        app.last_successful_launch_at = Some(now);
    }
    if record.trigger == Trigger::Scheduled
        && result.consumes_occurrence()
        && let Some(date) = record.occurrence_date
    {
        app.consume(date);
    }
}

pub fn new_attempt(
    attempt_id: String,
    app: AppId,
    trigger: Trigger,
    occurrence_date: Option<NaiveDate>,
    scheduled_at: Option<DateTime<FixedOffset>>,
    now: DateTime<FixedOffset>,
) -> AttemptRecord {
    AttemptRecord {
        attempt_id,
        app_id: app,
        occurrence_date,
        scheduled_at,
        trigger,
        state: AttemptState::Launching,
        started_at: now,
        pid: None,
        error_code: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::InProcessGate;
    use std::{fs, path::PathBuf};

    fn directory(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "veyrix-remote-dev-exec-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn store(name: &str) -> (ExecutionHistoryStore, PathBuf) {
        let directory = directory(name);
        let store = ExecutionHistoryStore::new(
            JsonFileStore::new(directory.join("executions.json")),
            Arc::new(InProcessGate::default()),
        );
        (store, directory)
    }

    struct BusyGate;

    impl Gate for BusyGate {
        fn acquire(&self, _timeout: Duration) -> Result<crate::storage::GateGuard, StorageError> {
            Err(StorageError::LockTimeout)
        }
    }

    #[test]
    fn reads_respect_the_store_gate() {
        let directory = directory("busy");
        let store = ExecutionHistoryStore::new(
            JsonFileStore::new(directory.join("executions.json")),
            Arc::new(BusyGate),
        );
        assert!(matches!(
            store.load(),
            Err(ExecutionError::Storage(StorageError::LockTimeout))
        ));
        assert!(matches!(
            store.load_readonly(),
            Err(ExecutionError::Storage(StorageError::LockTimeout))
        ));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn scheduled_result_consumes_one_occurrence_date() {
        let (store, directory) = store("consume");
        let now = DateTime::parse_from_rfc3339("2026-12-13T23:00:00+08:00").unwrap();
        let date = NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
        let attempt = new_attempt(
            "attempt-1".into(),
            AppId::UuRemote,
            Trigger::Scheduled,
            Some(date),
            Some(now),
            now,
        );
        store.begin_attempt(attempt).unwrap();
        store
            .complete_attempt("attempt-1", AttemptState::Launched, Some(42), None, now)
            .unwrap();

        let ExecutionLoad::Loaded(data) = store.load().unwrap() else {
            panic!("expected data");
        };
        assert!(data.app(AppId::UuRemote).is_consumed(date));
        assert_eq!(
            data.app(AppId::UuRemote).last_result,
            Some(ExecutionResult::Launched)
        );
        assert_eq!(data.store_revision, 2);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn manual_result_does_not_consume_the_scheduled_occurrence() {
        let (store, directory) = store("manual");
        let now = DateTime::parse_from_rfc3339("2026-12-13T23:00:00+08:00").unwrap();
        let date = NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
        let attempt = new_attempt(
            "attempt-1".into(),
            AppId::UuRemote,
            Trigger::Manual,
            None,
            None,
            now,
        );
        store.record_result(attempt, now).unwrap();
        let ExecutionLoad::Loaded(data) = store.load().unwrap() else {
            panic!("expected data");
        };
        assert!(!data.app(AppId::UuRemote).is_consumed(date));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn restore_backup_consumes_today_for_every_known_app() {
        let (store, directory) = store("restore");
        let now = DateTime::parse_from_rfc3339("2026-12-13T23:00:00+08:00").unwrap();
        let yesterday = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
        let first = new_attempt(
            "attempt-1".into(),
            AppId::UuRemote,
            Trigger::Scheduled,
            Some(yesterday),
            Some(now - chrono::TimeDelta::days(1)),
            now,
        );
        store.begin_attempt(first).unwrap();
        store
            .complete_attempt("attempt-1", AttemptState::Launched, Some(42), None, now)
            .unwrap();
        store
            .record_result(
                new_attempt(
                    "attempt-2".into(),
                    AppId::T3Code,
                    Trigger::Manual,
                    None,
                    None,
                    now,
                ),
                now,
            )
            .unwrap();
        fs::write(directory.join("executions.json"), b"not json").unwrap();
        assert!(matches!(
            store.load().unwrap(),
            ExecutionLoad::Corrupt { .. }
        ));

        let restored = store.restore_backup(today, now).unwrap();
        assert!(restored.app(AppId::UuRemote).is_consumed(today));
        assert!(restored.app(AppId::T3Code).is_consumed(today));
        assert_eq!(restored.store_revision, 3);

        let ExecutionLoad::Loaded(loaded) = store.load().unwrap() else {
            panic!("expected restored data");
        };
        assert!(loaded.app(AppId::UuRemote).is_consumed(today));
        assert!(loaded.app(AppId::T3Code).is_consumed(today));
        assert!(!directory.join("executions.json.corrupt").exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn release_occurrence_only_drops_the_requested_date() {
        let (store, directory) = store("release");
        let yesterday = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let mut data = ExecutionStoreData::default();
        data.app_mut(AppId::UuRemote).consume(yesterday);
        data.app_mut(AppId::UuRemote).consume(today);
        data.app_mut(AppId::T3Code).consume(today);
        store.store.save(&data).unwrap();

        assert!(store.release_occurrence(AppId::UuRemote, today).unwrap());
        assert!(!store.release_occurrence(AppId::UuRemote, today).unwrap());

        let ExecutionLoad::Loaded(loaded) = store.load().unwrap() else {
            panic!("expected data");
        };
        let uu = loaded.app(AppId::UuRemote);
        assert!(!uu.is_consumed(today));
        assert!(uu.is_consumed(yesterday));
        assert_eq!(uu.last_consumed_occurrence_date, Some(yesterday));
        assert!(loaded.app(AppId::T3Code).is_consumed(today));
        assert_eq!(loaded.store_revision, 1);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn restore_backup_refuses_an_unfinished_launching_record() {
        let (store, directory) = store("restore-launching");
        let now = DateTime::parse_from_rfc3339("2026-12-13T23:00:00+08:00").unwrap();
        let mut data = ExecutionStoreData::default();
        data.recent.push(new_attempt(
            "attempt-launching".into(),
            AppId::UuRemote,
            Trigger::Scheduled,
            Some(NaiveDate::from_ymd_opt(2026, 12, 13).unwrap()),
            Some(now),
            now,
        ));
        store.store.save(&data).unwrap();
        store.store.save(&data).unwrap();

        assert!(matches!(
            store.restore_backup(now.date_naive(), now),
            Err(ExecutionError::AttemptInProgress)
        ));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn load_migrates_v0_execution_records_and_keeps_the_original_as_backup() {
        let (store, directory) = store("migrate-v0");
        fs::write(
            directory.join("executions.json"),
            br#"{"schemaVersion":0,"storeRevision":4,"apps":{},"recent":[]}"#,
        )
        .unwrap();

        let ExecutionLoad::Loaded(data) = store.load().unwrap() else {
            panic!("expected migrated execution data");
        };
        assert_eq!(data.schema_version, 1);
        assert_eq!(data.store_revision, 4);
        let written: ExecutionStoreData =
            serde_json::from_slice(&fs::read(directory.join("executions.json")).unwrap()).unwrap();
        assert_eq!(written.schema_version, 1);
        let backup: ExecutionStoreData =
            serde_json::from_slice(&fs::read(directory.join("executions.json.bak")).unwrap())
                .unwrap();
        assert_eq!(backup.schema_version, 0);
        fs::remove_dir_all(directory).unwrap();
    }
}
