use crate::{
    model::{AppId, LocalTime, ModelError, SCHEMA_VERSION, ScheduleConfig},
    storage::{Gate, JsonFileStore, LoadOutcome, StorageError},
};
use chrono::{DateTime, FixedOffset};
use std::{sync::Arc, time::Duration};
use thiserror::Error;

pub enum ConfigLoad {
    Loaded(ScheduleConfig),
    Missing,
    Corrupt {
        backup: Option<ScheduleConfig>,
        quarantined: std::path::PathBuf,
    },
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("configuration storage failed: {0}")]
    Storage(#[from] StorageError),
    #[error("configuration is invalid: {0}")]
    Model(#[from] ModelError),
    #[error("configuration is corrupt")]
    Corrupt,
}

pub struct ScheduleConfigStore {
    store: JsonFileStore,
    gate: Arc<dyn Gate>,
}

impl ScheduleConfigStore {
    pub fn new(store: JsonFileStore, gate: Arc<dyn Gate>) -> Self {
        Self { store, gate }
    }

    pub fn load(&self) -> Result<ConfigLoad, ConfigError> {
        match self.store.load::<ScheduleConfig>()? {
            LoadOutcome::Loaded(config) => {
                let migrated = config.schema_version < SCHEMA_VERSION;
                let config = config.migrate()?;
                if migrated {
                    self.persist_migration(&config)?;
                }
                Ok(ConfigLoad::Loaded(config))
            }
            LoadOutcome::Missing => Ok(ConfigLoad::Missing),
            LoadOutcome::Corrupt {
                quarantined,
                backup,
            } => Ok(ConfigLoad::Corrupt {
                backup,
                quarantined,
            }),
        }
    }

    pub fn load_readonly(&self) -> Result<ConfigLoad, ConfigError> {
        match self.store.peek::<ScheduleConfig>()? {
            LoadOutcome::Loaded(config) => {
                let config = config.migrate()?;
                Ok(ConfigLoad::Loaded(config))
            }
            LoadOutcome::Missing => Ok(ConfigLoad::Missing),
            LoadOutcome::Corrupt {
                quarantined,
                backup,
            } => Ok(ConfigLoad::Corrupt {
                backup,
                quarantined,
            }),
        }
    }

    pub fn backup_modified_at(&self) -> Option<std::time::SystemTime> {
        self.store.backup_modified_at()
    }

    pub fn set_schedule(
        &self,
        app: AppId,
        enabled: bool,
        time: LocalTime,
        now: DateTime<FixedOffset>,
    ) -> Result<ScheduleConfig, ConfigError> {
        let _guard = self.gate.acquire(Duration::from_secs(3))?;
        let mut config = self.load_mutable()?;
        config.upsert(app, enabled, time, now);
        self.store.save(&config)?;
        Ok(config)
    }

    pub fn clear_schedule(
        &self,
        app: AppId,
        now: DateTime<FixedOffset>,
    ) -> Result<ScheduleConfig, ConfigError> {
        let _guard = self.gate.acquire(Duration::from_secs(3))?;
        let mut config = self.load_mutable()?;
        config.clear(app, now);
        self.store.save(&config)?;
        Ok(config)
    }

    pub fn restore_backup(
        &self,
        now: DateTime<FixedOffset>,
    ) -> Result<ScheduleConfig, ConfigError> {
        let _guard = self.gate.acquire(Duration::from_secs(3))?;
        let config: ScheduleConfig = self.store.backup_value()?;
        let mut config = config.migrate()?;
        config.revision = config.revision.saturating_add(1);
        for schedule in &mut config.schedules {
            schedule.effective_from = now;
        }
        self.store.write_restored(&config)?;
        Ok(config)
    }

    fn load_mutable(&self) -> Result<ScheduleConfig, ConfigError> {
        match self.store.load::<ScheduleConfig>()? {
            LoadOutcome::Loaded(config) => Ok(config.migrate()?),
            LoadOutcome::Missing => Ok(ScheduleConfig::default()),
            LoadOutcome::Corrupt { .. } => Err(ConfigError::Corrupt),
        }
    }

    fn persist_migration(&self, config: &ScheduleConfig) -> Result<(), ConfigError> {
        let _guard = self.gate.acquire(Duration::from_secs(3))?;
        if let LoadOutcome::Loaded(current) = self.store.peek::<ScheduleConfig>()?
            && current.schema_version < SCHEMA_VERSION
        {
            self.store.save(config)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::InProcessGate;
    use std::fs;

    #[test]
    fn restore_backup_bumps_revision_and_rebases_effective_from() {
        let directory =
            std::env::temp_dir().join(format!("veyrix-remote-dev-config-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let store = ScheduleConfigStore::new(
            JsonFileStore::new(directory.join("schedules.json")),
            Arc::new(InProcessGate::default()),
        );
        let first = DateTime::parse_from_rfc3339("2026-12-13T18:00:00+08:00").unwrap();
        let second = first + chrono::TimeDelta::minutes(5);
        store
            .set_schedule(
                AppId::UuRemote,
                true,
                LocalTime::parse("23:00").unwrap(),
                first,
            )
            .unwrap();
        store
            .set_schedule(
                AppId::UuRemote,
                true,
                LocalTime::parse("23:05").unwrap(),
                second,
            )
            .unwrap();
        fs::write(directory.join("schedules.json"), b"not json").unwrap();
        assert!(matches!(store.load().unwrap(), ConfigLoad::Corrupt { .. }));

        let restored = store.restore_backup(second).unwrap();
        assert_eq!(restored.revision, 2);
        assert_eq!(restored.schedules[0].effective_from, second);
        let ConfigLoad::Loaded(loaded) = store.load().unwrap() else {
            panic!("expected restored configuration");
        };
        assert_eq!(loaded.revision, 2);
        assert!(!directory.join("schedules.json.corrupt").exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn load_migrates_a_v0_configuration_and_keeps_the_original_as_backup() {
        let directory = std::env::temp_dir().join(format!(
            "veyrix-remote-dev-config-v0-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join("schedules.json"),
            br#"{"schemaVersion":0,"revision":3,"schedules":[]}"#,
        )
        .unwrap();
        let store = ScheduleConfigStore::new(
            JsonFileStore::new(directory.join("schedules.json")),
            Arc::new(InProcessGate::default()),
        );

        let ConfigLoad::Loaded(config) = store.load().unwrap() else {
            panic!("expected migrated configuration");
        };
        assert_eq!(config.schema_version, 1);
        assert_eq!(config.revision, 3);
        let written: ScheduleConfig =
            serde_json::from_slice(&fs::read(directory.join("schedules.json")).unwrap()).unwrap();
        assert_eq!(written.schema_version, 1);
        let backup: ScheduleConfig =
            serde_json::from_slice(&fs::read(directory.join("schedules.json.bak")).unwrap())
                .unwrap();
        assert_eq!(backup.schema_version, 0);
        fs::remove_dir_all(directory).unwrap();
    }
}
