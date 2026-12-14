use crate::{
    config_store::{ConfigError, ConfigLoad, ScheduleConfigStore},
    execution_store::{ExecutionError, ExecutionHistoryStore, ExecutionLoad},
    lifecycle::{LifecycleError, LifecycleLoad, LifecycleStore},
    model::{
        AppId, AppSnapshot, BackupPreview, HealthFlag, IdentityStatus, LifecycleState,
        RecoverySnapshot, SNAPSHOT_BYTES_LIMIT, Snapshot, incompatible_schema_version, known_app,
    },
    occurrence::OccurrenceCalculator,
    platform::{AppRuntime, Discovery, RunningState},
    time::{Clock, WallTimeZone},
};
use chrono::{DateTime, Local, TimeDelta};
use serde::Serialize;
use std::sync::Arc;
use std::time::SystemTime;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SnapshotError {
    #[error("snapshot exceeds the 256 KB limit")]
    TooLarge,
    #[error("snapshot encoding failed: {0}")]
    Encoding(#[from] serde_json::Error),
}

pub struct SnapshotService<Z, C> {
    lifecycle: Arc<LifecycleStore>,
    config: Arc<ScheduleConfigStore>,
    executions: Arc<ExecutionHistoryStore>,
    runtime: Arc<dyn AppRuntime>,
    calculator: OccurrenceCalculator<Z>,
    clock: C,
}

impl<Z: WallTimeZone, C: Clock> SnapshotService<Z, C> {
    pub fn new(
        lifecycle: Arc<LifecycleStore>,
        config: Arc<ScheduleConfigStore>,
        executions: Arc<ExecutionHistoryStore>,
        runtime: Arc<dyn AppRuntime>,
        calculator: OccurrenceCalculator<Z>,
        clock: C,
    ) -> Self {
        Self {
            lifecycle,
            config,
            executions,
            runtime,
            calculator,
            clock,
        }
    }

    pub fn snapshot(&self, mut health: Vec<HealthFlag>) -> Result<Snapshot, SnapshotError> {
        let now = self.clock.now();
        let mut diagnostics = Vec::new();
        let mut recovery = RecoverySnapshot::default();
        let lifecycle = match self.lifecycle.read_readonly() {
            Ok(LifecycleLoad::Loaded(value)) => value,
            Ok(LifecycleLoad::Missing) => crate::model::LifecycleFile::default(),
            Ok(LifecycleLoad::Corrupt { .. }) => {
                push_health(&mut health, HealthFlag::DataCorrupt);
                diagnostics.push("lifecycle_corrupt".to_owned());
                crate::model::LifecycleFile::default()
            }
            Err(LifecycleError::Model(error)) => {
                if let Some(version) = incompatible_schema_version(&error) {
                    push_health(&mut health, HealthFlag::IncompatibleData);
                    diagnostics.push(format!("lifecycle_incompatible:{version}"));
                } else {
                    push_health(&mut health, HealthFlag::DataCorrupt);
                    diagnostics.push("lifecycle_invalid".to_owned());
                }
                crate::model::LifecycleFile::default()
            }
            Err(_) => {
                push_health(&mut health, HealthFlag::DataCorrupt);
                diagnostics.push("lifecycle_unavailable".to_owned());
                crate::model::LifecycleFile::default()
            }
        };
        let config = match self.config.load_readonly() {
            Ok(ConfigLoad::Loaded(value)) => value,
            Ok(ConfigLoad::Missing) => crate::model::ScheduleConfig::default(),
            Ok(ConfigLoad::Corrupt { backup, .. }) => {
                push_health(&mut health, HealthFlag::DataCorrupt);
                diagnostics.push(if backup.is_some() {
                    "config_corrupt_backup_available".to_owned()
                } else {
                    "config_corrupt".to_owned()
                });
                if let Some(value) = &backup {
                    recovery.config_backup = Some(backup_preview(
                        self.config.backup_modified_at(),
                        format!(
                            "revision={}，计划={}",
                            value.revision,
                            value.schedules.len()
                        ),
                        value,
                    ));
                }
                crate::model::ScheduleConfig::default()
            }
            Err(ConfigError::Model(error)) => {
                if let Some(version) = incompatible_schema_version(&error) {
                    push_health(&mut health, HealthFlag::IncompatibleData);
                    diagnostics.push(format!("config_incompatible:{version}"));
                } else {
                    push_health(&mut health, HealthFlag::DataCorrupt);
                    diagnostics.push("config_invalid".to_owned());
                }
                crate::model::ScheduleConfig::default()
            }
            Err(_) => {
                push_health(&mut health, HealthFlag::DataCorrupt);
                diagnostics.push("config_unavailable".to_owned());
                crate::model::ScheduleConfig::default()
            }
        };
        let executions = match self.executions.load_readonly() {
            Ok(ExecutionLoad::Loaded(value)) => value,
            Ok(ExecutionLoad::Missing) => crate::model::ExecutionStoreData::default(),
            Ok(ExecutionLoad::Corrupt { backup, .. }) => {
                push_health(&mut health, HealthFlag::DataCorrupt);
                diagnostics.push(if backup.is_some() {
                    "executions_corrupt_backup_available".to_owned()
                } else {
                    "executions_corrupt".to_owned()
                });
                if let Some(value) = &backup {
                    recovery.executions_backup = Some(backup_preview(
                        self.executions.backup_modified_at(),
                        format!(
                            "storeRevision={}，记录={}",
                            value.store_revision,
                            value.recent.len()
                        ),
                        value,
                    ));
                }
                crate::model::ExecutionStoreData::default()
            }
            Err(ExecutionError::Model(error)) => {
                if let Some(version) = incompatible_schema_version(&error) {
                    push_health(&mut health, HealthFlag::IncompatibleData);
                    diagnostics.push(format!("executions_incompatible:{version}"));
                } else {
                    push_health(&mut health, HealthFlag::DataCorrupt);
                    diagnostics.push("executions_invalid".to_owned());
                }
                crate::model::ExecutionStoreData::default()
            }
            Err(_) => {
                push_health(&mut health, HealthFlag::DataCorrupt);
                diagnostics.push("executions_unavailable".to_owned());
                crate::model::ExecutionStoreData::default()
            }
        };

        let mut apps = Vec::new();
        for app in AppId::ALL {
            let spec = known_app(app);
            let (installed, identity, identity_reason, install_root) =
                match self.runtime.discover(app) {
                    Discovery::Installed(installation) => (
                        true,
                        IdentityStatus::Verified,
                        None,
                        Some(installation.install_root),
                    ),
                    Discovery::NotInstalled => (false, IdentityStatus::NotInstalled, None, None),
                    Discovery::IdentityUnverified {
                        install_root,
                        reason,
                    } => (
                        true,
                        IdentityStatus::Unverified,
                        Some(reason.to_string()),
                        install_root,
                    ),
                };
            let running = install_root.is_some_and(|root| {
                matches!(
                    self.runtime.running(app, &root),
                    RunningState::Running | RunningState::UnknownPath
                )
            });
            let schedule = config.schedule(app);
            let execution = executions.app(app);
            let next_run_at = schedule
                .filter(|schedule| schedule.enabled)
                .and_then(|schedule| {
                    let today = self.calculator.zone().local_date(now);
                    (0..=2).find_map(|offset| {
                        let occurrence = self
                            .calculator
                            .for_date(schedule, today + TimeDelta::days(offset))?;
                        (occurrence.scheduled_at > now
                            && occurrence.scheduled_at > schedule.effective_from
                            && !lifecycle.suppresses(occurrence.scheduled_at)
                            && !execution.is_consumed(occurrence.occurrence_date))
                        .then_some(occurrence.scheduled_at)
                    })
                });
            let pending_occurrence = if lifecycle.state == LifecycleState::Enabled {
                schedule
                    .filter(|schedule| schedule.enabled)
                    .and_then(|schedule| {
                        self.calculator
                            .pending(schedule, now)
                            .filter(|occurrence| {
                                occurrence.scheduled_at > schedule.effective_from
                                    && !lifecycle.suppresses(occurrence.scheduled_at)
                                    && !execution.is_consumed(occurrence.occurrence_date)
                            })
                            .map(|occurrence| occurrence.scheduled_at)
                    })
            } else {
                None
            };
            apps.push(AppSnapshot {
                app_id: app,
                display_name: spec.display_name.to_owned(),
                installed,
                running,
                identity,
                identity_reason,
                schedule_enabled: schedule.is_some_and(|schedule| schedule.enabled),
                time_local: schedule.map(|schedule| schedule.time_local),
                next_run_at,
                pending_occurrence,
                last_result: execution.last_result,
                last_attempt_at: execution.last_attempt_at,
                last_error_code: execution.last_error_code,
            });
        }

        diagnostics.extend(self.runtime.take_diagnostics());
        let snapshot = Snapshot {
            plugin_id: crate::model::PLUGIN_ID.to_owned(),
            state: lifecycle.state,
            lifecycle_epoch: lifecycle.lifecycle_epoch,
            health,
            diagnostics,
            recovery,
            revision: config.revision,
            apps,
            generated_at: now,
        };
        let bytes = serde_json::to_vec(&snapshot)?;
        if bytes.len() > SNAPSHOT_BYTES_LIMIT {
            return Err(SnapshotError::TooLarge);
        }
        Ok(snapshot)
    }
}

fn backup_preview<T: Serialize>(
    modified_at: Option<SystemTime>,
    summary: String,
    value: &T,
) -> BackupPreview {
    let content = serde_json::to_string(value).unwrap_or_default();
    BackupPreview {
        modified_at: modified_at.map(|value| DateTime::<Local>::from(value).fixed_offset()),
        summary,
        content: content.chars().take(4096).collect(),
    }
}

fn push_health(health: &mut Vec<HealthFlag>, flag: HealthFlag) {
    if !health.contains(&flag) {
        health.push(flag);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        identity::{IdentityError, VerifiedApp},
        platform::{AppRuntime, Discovery, Installation, LaunchError},
        storage::{InProcessGate, JsonFileStore},
        time::ManualClock,
    };
    use chrono::FixedOffset;
    use std::{fs, path::Path};

    struct MissingRuntime;

    impl AppRuntime for MissingRuntime {
        fn discover(&self, _app: AppId) -> Discovery {
            Discovery::NotInstalled
        }

        fn running(&self, _app: AppId, _install_root: &std::path::Path) -> RunningState {
            RunningState::NotRunning
        }

        fn verify(
            &self,
            _app: AppId,
            _installation: &Installation,
        ) -> Result<VerifiedApp, IdentityError> {
            Err(IdentityError::Unsupported)
        }

        fn revalidate(&self, _app: &VerifiedApp) -> Result<(), IdentityError> {
            Err(IdentityError::Unsupported)
        }

        fn launch(&self, _app: &VerifiedApp) -> Result<u32, LaunchError> {
            Err(LaunchError::ProcessCreate("unused".into()))
        }
    }

    fn service(directory: &Path) -> SnapshotService<FixedOffset, ManualClock> {
        SnapshotService::new(
            Arc::new(LifecycleStore::new(
                JsonFileStore::new(directory.join("state/lifecycle.json")),
                Arc::new(InProcessGate::default()),
            )),
            Arc::new(ScheduleConfigStore::new(
                JsonFileStore::new(directory.join("config/schedules.json")),
                Arc::new(InProcessGate::default()),
            )),
            Arc::new(ExecutionHistoryStore::new(
                JsonFileStore::new(directory.join("state/executions.json")),
                Arc::new(InProcessGate::default()),
            )),
            Arc::new(MissingRuntime),
            OccurrenceCalculator::new(FixedOffset::east_opt(8 * 3600).unwrap()),
            ManualClock::new(
                chrono::DateTime::parse_from_rfc3339("2026-12-13T23:00:00+08:00").unwrap(),
            ),
        )
    }

    #[test]
    fn corrupt_stores_return_data_corrupt_instead_of_an_unusable_snapshot() {
        let directory =
            std::env::temp_dir().join(format!("veyrix-remote-dev-snapshot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(directory.join("config")).unwrap();
        fs::create_dir_all(directory.join("state")).unwrap();
        fs::write(directory.join("config/schedules.json"), b"not json").unwrap();
        fs::write(directory.join("state/lifecycle.json"), b"not json").unwrap();
        fs::write(directory.join("state/executions.json"), b"not json").unwrap();

        let snapshot = service(&directory).snapshot(Vec::new()).unwrap();
        assert!(snapshot.health.contains(&HealthFlag::DataCorrupt));
        assert_eq!(snapshot.apps.len(), 2);
        assert_eq!(
            snapshot.state,
            crate::model::LifecycleState::InstalledDisabled
        );
        assert!(
            snapshot
                .diagnostics
                .iter()
                .any(|value| value == "config_corrupt")
        );
        assert!(
            snapshot
                .diagnostics
                .iter()
                .any(|value| value == "executions_corrupt")
        );
        assert!(
            snapshot
                .diagnostics
                .iter()
                .any(|value| value == "lifecycle_corrupt")
        );
        assert!(directory.join("config/schedules.json").exists());
        assert!(!directory.join("config/schedules.json.corrupt").exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn higher_schema_versions_report_incompatible_data() {
        let directory = std::env::temp_dir().join(format!(
            "veyrix-remote-dev-snapshot-incompatible-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(directory.join("config")).unwrap();
        fs::create_dir_all(directory.join("state")).unwrap();
        fs::write(
            directory.join("config/schedules.json"),
            br#"{"schemaVersion":2,"revision":0,"schedules":[]}"#,
        )
        .unwrap();
        fs::write(
            directory.join("state/lifecycle.json"),
            br#"{"schemaVersion":2,"state":"enabled","lifecycleEpoch":1}"#,
        )
        .unwrap();
        fs::write(
            directory.join("state/executions.json"),
            br#"{"schemaVersion":2,"storeRevision":0,"apps":{},"recent":[]}"#,
        )
        .unwrap();

        let snapshot = service(&directory).snapshot(Vec::new()).unwrap();
        assert!(snapshot.health.contains(&HealthFlag::IncompatibleData));
        for prefix in [
            "lifecycle_incompatible:",
            "config_incompatible:",
            "executions_incompatible:",
        ] {
            assert!(
                snapshot
                    .diagnostics
                    .iter()
                    .any(|value| value.starts_with(prefix)),
                "missing {prefix}"
            );
        }
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn pending_occurrence_respects_lifecycle_and_consumption() {
        let directory = std::env::temp_dir().join(format!(
            "veyrix-remote-dev-snapshot-pending-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(directory.join("config")).unwrap();
        fs::create_dir_all(directory.join("state")).unwrap();
        fs::write(
            directory.join("state/lifecycle.json"),
            br#"{"schemaVersion":1,"state":"enabled","lifecycleEpoch":1,"suppressBefore":"2026-12-13T17:00:00+08:00","preUpdateState":null,"updateTransactionId":null}"#,
        )
        .unwrap();
        fs::write(
            directory.join("config/schedules.json"),
            br#"{"schemaVersion":1,"revision":1,"schedules":[{"appId":"uu-remote","enabled":true,"timeLocal":"23:00","effectiveFrom":"2026-12-13T18:00:00+08:00"}]}"#,
        )
        .unwrap();
        fs::write(
            directory.join("state/executions.json"),
            br#"{"schemaVersion":1,"storeRevision":1,"apps":{"uu-remote":{"consumedOccurrenceDates":["2026-12-13"],"lastConsumedOccurrenceDate":"2026-12-13"}},"recent":[]}"#,
        )
        .unwrap();

        let snapshot = service(&directory).snapshot(Vec::new()).unwrap();
        assert!(
            snapshot
                .apps
                .iter()
                .find(|app| app.app_id == AppId::UuRemote)
                .unwrap()
                .pending_occurrence
                .is_none()
        );
        assert_eq!(
            snapshot
                .apps
                .iter()
                .find(|app| app.app_id == AppId::UuRemote)
                .unwrap()
                .next_run_at,
            Some(DateTime::parse_from_rfc3339("2026-12-14T23:00:00+08:00").unwrap())
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn corrupt_stores_expose_backup_previews() {
        let directory = std::env::temp_dir().join(format!(
            "veyrix-remote-dev-snapshot-recovery-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(directory.join("config")).unwrap();
        fs::create_dir_all(directory.join("state")).unwrap();
        fs::write(directory.join("config/schedules.json"), b"not json").unwrap();
        fs::write(
            directory.join("config/schedules.json.bak"),
            br#"{"schemaVersion":1,"revision":2,"schedules":[]}"#,
        )
        .unwrap();
        fs::write(directory.join("state/executions.json"), b"not json").unwrap();
        fs::write(
            directory.join("state/executions.json.bak"),
            br#"{"schemaVersion":1,"storeRevision":3,"apps":{},"recent":[]}"#,
        )
        .unwrap();

        let snapshot = service(&directory).snapshot(Vec::new()).unwrap();
        let config = snapshot.recovery.config_backup.unwrap();
        assert!(config.summary.contains("revision=2"));
        assert!(config.content.contains("\"revision\":2"));
        assert!(config.modified_at.is_some());
        let executions = snapshot.recovery.executions_backup.unwrap();
        assert!(executions.summary.contains("storeRevision=3"));
        assert!(executions.content.contains("\"storeRevision\":3"));
        fs::remove_dir_all(directory).unwrap();
    }
}
