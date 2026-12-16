use crate::{
    config_store::{ConfigError, ConfigLoad, ScheduleConfigStore},
    execution_store::{ExecutionError, ExecutionHistoryStore, ExecutionLoad, new_attempt},
    launch::{LaunchOutcome, LaunchRequest, LaunchService},
    lifecycle::{LifecycleError, LifecycleLoad, LifecycleStore},
    log::{LogEntry, SafeLogger},
    model::{
        AppId, AttemptState, CLAIM_RETRY_SECONDS, ExecutionResult, HealthFlag, LifecycleState,
        Schedule, Trigger, incompatible_schema_version,
    },
    occurrence::{Occurrence, OccurrenceCalculator},
    platform::{AppRuntime, Discovery, RunningState},
    storage::StorageError,
    time::{Clock, WallTimeZone},
};
use chrono::{DateTime, FixedOffset, TimeDelta};
use std::{collections::HashMap, sync::Arc, time::Duration};

pub struct Scheduler<Z, C> {
    lifecycle: Arc<LifecycleStore>,
    config: Arc<ScheduleConfigStore>,
    executions: Arc<ExecutionHistoryStore>,
    runtime: Arc<dyn AppRuntime>,
    launcher: Arc<LaunchService>,
    calculator: OccurrenceCalculator<Z>,
    clock: C,
    blocked: HashMap<(AppId, chrono::NaiveDate), (String, DateTime<FixedOffset>)>,
    last_epoch: u64,
    last_revision: u64,
    last_tick: Option<DateTime<FixedOffset>>,
    health: Vec<HealthFlag>,
    logger: Option<SafeLogger>,
}

impl<Z, C> Scheduler<Z, C>
where
    Z: WallTimeZone,
    C: Clock,
{
    pub fn new(
        lifecycle: Arc<LifecycleStore>,
        config: Arc<ScheduleConfigStore>,
        executions: Arc<ExecutionHistoryStore>,
        runtime: Arc<dyn AppRuntime>,
        launcher: Arc<LaunchService>,
        calculator: OccurrenceCalculator<Z>,
        clock: C,
    ) -> Self {
        Self {
            lifecycle,
            config,
            executions,
            runtime,
            launcher,
            calculator,
            clock,
            blocked: HashMap::new(),
            last_epoch: u64::MAX,
            last_revision: u64::MAX,
            last_tick: None,
            health: Vec::new(),
            logger: None,
        }
    }

    pub fn with_logger(mut self, logger: SafeLogger) -> Self {
        self.logger = Some(logger);
        self
    }

    pub fn health(&self) -> &[HealthFlag] {
        &self.health
    }

    pub fn recover(&mut self) -> Vec<crate::model::AttemptRecord> {
        let now = self.clock.now();
        let runtime = Arc::clone(&self.runtime);
        self.executions
            .recover_launching(now, move |app| {
                let install_root = match runtime.discover(app) {
                    Discovery::Installed(installation) => Some(installation.install_root),
                    Discovery::IdentityUnverified { install_root, .. } => install_root,
                    Discovery::NotInstalled => None,
                };
                install_root.is_some_and(|root| {
                    matches!(
                        runtime.running(app, &root),
                        RunningState::Running | RunningState::UnknownPath
                    )
                })
            })
            .unwrap_or_default()
    }

    pub fn tick(&mut self) -> Vec<LaunchOutcome> {
        self.health.clear();
        let now = self.clock.now();
        if let Some(last) = self.last_tick
            && (now < last || now - last > TimeDelta::minutes(5))
        {
            self.blocked.clear();
        }
        self.last_tick = Some(now);
        let lifecycle = match self.lifecycle.read() {
            Ok(LifecycleLoad::Loaded(value)) => value,
            Ok(LifecycleLoad::Missing) => return Vec::new(),
            Ok(LifecycleLoad::Corrupt { .. }) => {
                self.health.push(HealthFlag::DataCorrupt);
                return Vec::new();
            }
            Err(LifecycleError::Model(error)) => {
                self.health
                    .push(if incompatible_schema_version(&error).is_some() {
                        HealthFlag::IncompatibleData
                    } else {
                        HealthFlag::DataCorrupt
                    });
                return Vec::new();
            }
            Err(_) => {
                self.health.push(HealthFlag::SupervisorUnavailable);
                return Vec::new();
            }
        };
        if lifecycle.state != LifecycleState::Enabled {
            return Vec::new();
        }
        if lifecycle.lifecycle_epoch != self.last_epoch {
            self.last_epoch = lifecycle.lifecycle_epoch;
            self.blocked.clear();
        }
        let config = match self.config.load() {
            Ok(ConfigLoad::Loaded(value)) => value,
            Ok(ConfigLoad::Missing) => return Vec::new(),
            Ok(ConfigLoad::Corrupt { .. }) => {
                self.health.push(HealthFlag::DataCorrupt);
                return Vec::new();
            }
            Err(ConfigError::Model(error)) => {
                self.health
                    .push(if incompatible_schema_version(&error).is_some() {
                        HealthFlag::IncompatibleData
                    } else {
                        HealthFlag::DataCorrupt
                    });
                return Vec::new();
            }
            Err(_) => {
                self.health.push(HealthFlag::DataCorrupt);
                return Vec::new();
            }
        };
        if config.revision != self.last_revision {
            self.last_revision = config.revision;
            self.blocked.clear();
        }

        let mut outcomes = Vec::new();
        for schedule in config.schedules.iter().filter(|schedule| schedule.enabled) {
            let Some(occurrence) = self.calculator.latest_due(schedule, now) else {
                continue;
            };
            if occurrence.scheduled_at <= schedule.effective_from
                || lifecycle.suppresses(occurrence.scheduled_at)
            {
                continue;
            }
            let key = (schedule.app_id, occurrence.occurrence_date);
            if let Some((reason, blocked_at)) = self.blocked.get(&key).cloned() {
                if occurrence.is_past_catch_up(now) {
                    self.blocked.remove(&key);
                } else {
                    let retry = reason == "claim_busy"
                        && now - blocked_at >= TimeDelta::seconds(CLAIM_RETRY_SECONDS as i64);
                    if !retry {
                        continue;
                    }
                    self.blocked.remove(&key);
                }
            }
            match self.executions.load() {
                Ok(ExecutionLoad::Loaded(data))
                    if data
                        .app(schedule.app_id)
                        .is_consumed(occurrence.occurrence_date) =>
                {
                    continue;
                }
                Ok(ExecutionLoad::Loaded(_) | ExecutionLoad::Missing) => {}
                Ok(ExecutionLoad::Corrupt { .. }) => {
                    self.health.push(HealthFlag::DataCorrupt);
                    return outcomes;
                }
                Err(ExecutionError::Model(error)) => {
                    self.health
                        .push(if incompatible_schema_version(&error).is_some() {
                            HealthFlag::IncompatibleData
                        } else {
                            HealthFlag::DataCorrupt
                        });
                    return outcomes;
                }
                Err(_) => {
                    self.health.push(HealthFlag::DataCorrupt);
                    return outcomes;
                }
            }
            if occurrence.is_within_catch_up(now) {
                let started = std::time::Instant::now();
                let outcome = self.launcher.launch(
                    &LaunchRequest {
                        app: schedule.app_id,
                        trigger: Trigger::Scheduled,
                        occurrence: Some(occurrence.clone()),
                        expected_epoch: lifecycle.lifecycle_epoch,
                        expected_revision: config.revision,
                    },
                    now,
                );
                if outcome.result == ExecutionResult::Blocked {
                    self.blocked
                        .insert(key, (outcome.error_code.clone().unwrap_or_default(), now));
                } else {
                    self.blocked.remove(&key);
                }
                self.log_outcome(now, schedule.app_id, Some(&occurrence), &outcome, started);
                outcomes.push(outcome);
            } else if occurrence.is_past_catch_up(now)
                && let Some(outcome) = self.record_missed(
                    schedule,
                    &occurrence,
                    lifecycle.lifecycle_epoch,
                    config.revision,
                )
            {
                self.log_outcome(
                    now,
                    schedule.app_id,
                    Some(&occurrence),
                    &outcome,
                    std::time::Instant::now(),
                );
                outcomes.push(outcome);
            }
        }
        outcomes
    }

    pub fn next_wake(&self) -> Duration {
        let now = self.clock.now();
        let Ok(ConfigLoad::Loaded(config)) = self.config.load() else {
            return Duration::from_secs(15);
        };
        let next = config
            .schedules
            .iter()
            .filter(|schedule| schedule.enabled)
            .filter_map(|schedule| self.calculator.next_after(schedule, now))
            .map(|occurrence| occurrence.scheduled_at)
            .min();
        let Some(next) = next else {
            return Duration::from_secs(15);
        };
        let delta = next - now;
        if delta <= TimeDelta::zero() {
            Duration::ZERO
        } else {
            Duration::from_millis(delta.num_milliseconds().clamp(0, 15_000) as u64)
        }
    }

    fn record_missed(
        &self,
        schedule: &Schedule,
        occurrence: &Occurrence,
        expected_epoch: u64,
        expected_revision: u64,
    ) -> Option<LaunchOutcome> {
        let _guard = match self.lifecycle.acquire_gate(Duration::from_secs(5)) {
            Ok(value) => value,
            Err(LifecycleError::Storage(StorageError::LockTimeout)) => return None,
            Err(_) => return None,
        };
        let now = self.clock.now();
        if !occurrence.is_past_catch_up(now) {
            return None;
        }
        let lifecycle = match self.lifecycle.read() {
            Ok(LifecycleLoad::Loaded(value)) => value,
            _ => return None,
        };
        if lifecycle.state != LifecycleState::Enabled
            || lifecycle.lifecycle_epoch != expected_epoch
            || lifecycle.suppresses(occurrence.scheduled_at)
        {
            return None;
        }
        let config = match self.config.load() {
            Ok(ConfigLoad::Loaded(value)) => value,
            _ => return None,
        };
        if config.revision != expected_revision {
            return None;
        }
        let current = config.schedule(schedule.app_id)?;
        if !current.enabled || current.time_local != occurrence.time_local {
            return None;
        }
        let attempt = new_attempt(
            format!(
                "missed-{}-{}-{}",
                schedule.app_id,
                occurrence.occurrence_date,
                now.timestamp_millis()
            ),
            schedule.app_id,
            Trigger::Scheduled,
            Some(occurrence.occurrence_date),
            Some(occurrence.scheduled_at),
            now,
        );
        let attempt_id = attempt.attempt_id.clone();
        if self
            .executions
            .record_result(
                crate::model::AttemptRecord {
                    state: AttemptState::Missed,
                    ..attempt
                },
                now,
            )
            .is_err()
        {
            return None;
        }
        Some(LaunchOutcome {
            result: ExecutionResult::Missed,
            error_code: None,
            pid: None,
            attempt_id,
        })
    }

    fn log_outcome(
        &self,
        now: DateTime<FixedOffset>,
        app: AppId,
        occurrence: Option<&Occurrence>,
        outcome: &LaunchOutcome,
        started: std::time::Instant,
    ) {
        let Some(logger) = &self.logger else {
            return;
        };
        let _ = logger.log(&LogEntry {
            at: now,
            app,
            occurrence_date: occurrence.map(|value| value.occurrence_date),
            scheduled_at: occurrence.map(|value| value.scheduled_at),
            trigger: Trigger::Scheduled,
            result: outcome.result,
            error_code: outcome.error_code.as_deref(),
            duration_ms: started.elapsed().as_millis(),
        });
    }
}

pub fn worker_loop<Z, C>(mut scheduler: Scheduler<Z, C>, mut stop: impl FnMut() -> bool)
where
    Z: WallTimeZone,
    C: Clock,
{
    scheduler.recover();
    while !stop() {
        let _ = scheduler.tick();
        let wake = scheduler.next_wake();
        if wake.is_zero() {
            continue;
        }
        std::thread::sleep(wake.min(Duration::from_secs(15)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        execution_store::ExecutionLoad,
        identity::{FileIdentity, SignatureIdentity, VerifiedApp},
        model::{LocalTime, ScheduleConfig},
        platform::{DiscoverySource, Installation, LaunchError},
        storage::{InProcessGate, JsonFileStore},
        time::ManualClock,
    };
    use chrono::{FixedOffset, NaiveDate};
    use std::{fs, path::PathBuf, sync::atomic::AtomicU32};

    struct FakeRuntime {
        running: RunningState,
        launches: AtomicU32,
    }

    impl AppRuntime for FakeRuntime {
        fn discover(&self, app: AppId) -> Discovery {
            Discovery::Installed(Installation {
                app_id: app,
                install_root: PathBuf::from(r"D:\Apps\GameViewer"),
                executable: PathBuf::from(r"D:\Apps\GameViewer\GameViewer.exe"),
                source: DiscoverySource::UuNative,
            })
        }

        fn running(&self, _app: AppId, _install_root: &std::path::Path) -> RunningState {
            self.running
        }

        fn verify(
            &self,
            app: AppId,
            installation: &Installation,
        ) -> Result<VerifiedApp, crate::identity::IdentityError> {
            Ok(VerifiedApp {
                app_id: app,
                executable: installation.executable.clone(),
                install_root: installation.install_root.clone(),
                file: FileIdentity {
                    canonical_path: installation.executable.clone(),
                    volume_serial: 1,
                    file_id: 2,
                    size: 3,
                    last_write_time: 4,
                },
                signature: SignatureIdentity {
                    subject: "CN=NetEase".into(),
                    thumbprint: "ABC".into(),
                },
            })
        }

        fn revalidate(&self, _app: &VerifiedApp) -> Result<(), crate::identity::IdentityError> {
            Ok(())
        }

        fn launch(&self, _app: &VerifiedApp) -> Result<u32, LaunchError> {
            self.launches
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(100)
        }
    }

    struct Fixture {
        lifecycle: Arc<LifecycleStore>,
        config: Arc<ScheduleConfigStore>,
        executions: Arc<ExecutionHistoryStore>,
        launcher: Arc<LaunchService>,
        clock: ManualClock,
        directory: PathBuf,
    }

    fn fixture(name: &str) -> Fixture {
        let directory = std::env::temp_dir().join(format!(
            "veyrix-remote-dev-scheduler-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let lifecycle = Arc::new(LifecycleStore::new(
            JsonFileStore::new(directory.join("state/lifecycle.json")),
            Arc::new(InProcessGate::default()),
        ));
        let config = Arc::new(ScheduleConfigStore::new(
            JsonFileStore::new(directory.join("config/schedules.json")),
            Arc::new(InProcessGate::default()),
        ));
        let executions = Arc::new(ExecutionHistoryStore::new(
            JsonFileStore::new(directory.join("state/executions.json")),
            Arc::new(InProcessGate::default()),
        ));
        let runtime = Arc::new(FakeRuntime {
            running: RunningState::NotRunning,
            launches: AtomicU32::new(0),
        });
        let clock =
            ManualClock::new(DateTime::parse_from_rfc3339("2026-12-13T23:10:00+08:00").unwrap());
        let launcher = Arc::new(LaunchService::new(
            Arc::clone(&lifecycle),
            Arc::clone(&config),
            Arc::clone(&executions),
            runtime,
            Arc::new(InProcessGate::default()),
            Arc::new(InProcessGate::default()),
            Arc::new(clock.clone()),
        ));
        Fixture {
            lifecycle,
            config,
            executions,
            launcher,
            clock,
            directory,
        }
    }

    fn prepare(fixture: &Fixture, time: &str) -> ScheduleConfig {
        fixture
            .lifecycle
            .transition(
                LifecycleState::Enabled,
                Some(DateTime::parse_from_rfc3339("2026-12-13T17:00:00+08:00").unwrap()),
                None,
                None,
            )
            .unwrap();
        fixture
            .config
            .set_schedule(
                AppId::UuRemote,
                true,
                LocalTime::parse(time).unwrap(),
                DateTime::parse_from_rfc3339("2026-12-13T18:00:00+08:00").unwrap(),
            )
            .unwrap()
    }

    fn scheduler(fixture: &Fixture) -> Scheduler<FixedOffset, ManualClock> {
        let runtime = fixture.launcher_runtime();
        Scheduler::new(
            Arc::clone(&fixture.lifecycle),
            Arc::clone(&fixture.config),
            Arc::clone(&fixture.executions),
            runtime,
            Arc::clone(&fixture.launcher),
            OccurrenceCalculator::new(FixedOffset::east_opt(8 * 3600).unwrap()),
            fixture.clock.clone(),
        )
    }

    fn prime(scheduler: &mut Scheduler<FixedOffset, ManualClock>, fixture: &Fixture) {
        let epoch = match fixture.lifecycle.read().unwrap() {
            LifecycleLoad::Loaded(value) => value.lifecycle_epoch,
            _ => panic!("expected lifecycle state"),
        };
        let revision = match fixture.config.load().unwrap() {
            ConfigLoad::Loaded(value) => value.revision,
            _ => panic!("expected configuration"),
        };
        scheduler.last_epoch = epoch;
        scheduler.last_revision = revision;
    }

    impl Fixture {
        fn launcher_runtime(&self) -> Arc<dyn AppRuntime> {
            // The launcher already holds a runtime; this helper only needs a
            // deterministic running probe for recovery and snapshots.
            Arc::new(FakeRuntime {
                running: RunningState::NotRunning,
                launches: AtomicU32::new(0),
            })
        }
    }

    #[test]
    fn tick_launches_a_due_occurrence_once() {
        let fixture = fixture("due");
        prepare(&fixture, "23:00");
        let mut scheduler = scheduler(&fixture);
        let outcomes = scheduler.tick();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].result, ExecutionResult::Launched);
        assert!(scheduler.tick().is_empty());
        fs::remove_dir_all(fixture.directory).unwrap();
    }

    #[test]
    fn a_later_time_point_saved_today_fires_after_releasing_today() {
        let fixture = fixture("rearm-same-day");
        prepare(&fixture, "11:49");
        fixture
            .clock
            .set(DateTime::parse_from_rfc3339("2026-12-15T11:49:00+08:00").unwrap());
        let mut scheduler = scheduler(&fixture);
        let first = scheduler.tick();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].result, ExecutionResult::Launched);

        let saved_at = DateTime::parse_from_rfc3339("2026-12-15T22:13:00+08:00").unwrap();
        fixture.clock.set(saved_at);
        let config = fixture
            .config
            .set_schedule(
                AppId::UuRemote,
                true,
                LocalTime::parse("23:00").unwrap(),
                saved_at,
            )
            .unwrap();
        let calculator = OccurrenceCalculator::new(FixedOffset::east_opt(8 * 3600).unwrap());
        let occurrence = calculator
            .today_upcoming(config.schedule(AppId::UuRemote).unwrap(), saved_at)
            .unwrap();
        assert_eq!(
            occurrence.occurrence_date,
            NaiveDate::from_ymd_opt(2026, 12, 15).unwrap()
        );
        assert!(
            fixture
                .executions
                .release_occurrence(AppId::UuRemote, occurrence.occurrence_date)
                .unwrap()
        );

        fixture
            .clock
            .set(DateTime::parse_from_rfc3339("2026-12-15T23:00:05+08:00").unwrap());
        let second = scheduler.tick();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].result, ExecutionResult::Launched);
        assert!(scheduler.tick().is_empty());
        fs::remove_dir_all(fixture.directory).unwrap();
    }

    #[test]
    fn tick_records_missed_after_the_catch_up_window() {
        let fixture = fixture("missed");
        prepare(&fixture, "23:00");
        fixture
            .clock
            .set(DateTime::parse_from_rfc3339("2026-12-13T23:45:00+08:00").unwrap());
        let mut scheduler = scheduler(&fixture);
        let outcomes = scheduler.tick();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].result, ExecutionResult::Missed);
        let ExecutionLoad::Loaded(data) = fixture.executions.load().unwrap() else {
            panic!("expected execution data");
        };
        assert!(
            data.app(AppId::UuRemote)
                .is_consumed(NaiveDate::from_ymd_opt(2026, 12, 13).unwrap())
        );
        fs::remove_dir_all(fixture.directory).unwrap();
    }

    #[test]
    fn cross_midnight_catch_up_keeps_yesterdays_occurrence_date() {
        let fixture = fixture("midnight");
        prepare(&fixture, "23:50");
        fixture
            .clock
            .set(DateTime::parse_from_rfc3339("2026-12-14T00:10:00+08:00").unwrap());
        let mut scheduler = scheduler(&fixture);
        let outcomes = scheduler.tick();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].result, ExecutionResult::Launched);
        let ExecutionLoad::Loaded(data) = fixture.executions.load().unwrap() else {
            panic!("expected execution data");
        };
        assert!(
            data.app(AppId::UuRemote)
                .is_consumed(NaiveDate::from_ymd_opt(2026, 12, 13).unwrap())
        );
        assert!(
            !data
                .app(AppId::UuRemote)
                .is_consumed(NaiveDate::from_ymd_opt(2026, 12, 14).unwrap())
        );
        fs::remove_dir_all(fixture.directory).unwrap();
    }

    #[test]
    fn non_claim_blocked_occurrence_waits_for_a_state_change() {
        let fixture = fixture("blocked-nonclaim");
        prepare(&fixture, "23:00");
        let mut scheduler = scheduler(&fixture);
        prime(&mut scheduler, &fixture);
        let date = NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
        scheduler.blocked.insert(
            (AppId::UuRemote, date),
            (
                "config_changed".into(),
                fixture.clock.now() - TimeDelta::seconds(120),
            ),
        );

        assert!(scheduler.tick().is_empty());
        if let ExecutionLoad::Loaded(data) = fixture.executions.load().unwrap() {
            assert!(!data.app(AppId::UuRemote).is_consumed(date));
        }
        fs::remove_dir_all(fixture.directory).unwrap();
    }

    #[test]
    fn non_claim_blocked_occurrence_records_missed_after_the_window() {
        let fixture = fixture("blocked-nonclaim-missed");
        prepare(&fixture, "23:00");
        fixture
            .clock
            .set(DateTime::parse_from_rfc3339("2026-12-13T23:45:00+08:00").unwrap());
        let mut scheduler = scheduler(&fixture);
        prime(&mut scheduler, &fixture);
        let date = NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
        scheduler.blocked.insert(
            (AppId::UuRemote, date),
            (
                "config_changed".into(),
                DateTime::parse_from_rfc3339("2026-12-13T23:10:00+08:00").unwrap(),
            ),
        );

        let outcomes = scheduler.tick();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].result, ExecutionResult::Missed);
        let ExecutionLoad::Loaded(data) = fixture.executions.load().unwrap() else {
            panic!("expected execution data");
        };
        assert!(data.app(AppId::UuRemote).is_consumed(date));
        fs::remove_dir_all(fixture.directory).unwrap();
    }

    #[test]
    fn claim_busy_retries_after_the_backoff() {
        let fixture = fixture("blocked-claim");
        prepare(&fixture, "23:00");
        let mut scheduler = scheduler(&fixture);
        prime(&mut scheduler, &fixture);
        let date = NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
        scheduler.blocked.insert(
            (AppId::UuRemote, date),
            (
                "claim_busy".into(),
                fixture.clock.now() - TimeDelta::seconds(CLAIM_RETRY_SECONDS as i64 + 1),
            ),
        );

        let outcomes = scheduler.tick();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].result, ExecutionResult::Launched);
        fs::remove_dir_all(fixture.directory).unwrap();
    }

    #[test]
    fn incompatible_config_reports_incompatible_data() {
        let fixture = fixture("incompatible");
        prepare(&fixture, "23:00");
        fs::write(
            fixture.directory.join("config/schedules.json"),
            br#"{"schemaVersion":2,"revision":0,"schedules":[]}"#,
        )
        .unwrap();

        let mut scheduler = scheduler(&fixture);
        assert!(scheduler.tick().is_empty());
        assert!(scheduler.health().contains(&HealthFlag::IncompatibleData));
        fs::remove_dir_all(fixture.directory).unwrap();
    }

    #[test]
    fn a_clock_moved_backwards_never_relaunches_a_finished_occurrence() {
        let fixture = fixture("clock-backwards");
        prepare(&fixture, "23:00");
        let mut scheduler = scheduler(&fixture);
        let outcomes = scheduler.tick();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].result, ExecutionResult::Launched);

        // The system clock jumps back before the occurrence. It is not due
        // again, and replaying the original time must not launch a second copy.
        fixture
            .clock
            .set(DateTime::parse_from_rfc3339("2026-12-13T22:40:00+08:00").unwrap());
        assert!(scheduler.tick().is_empty());
        fixture
            .clock
            .set(DateTime::parse_from_rfc3339("2026-12-13T23:10:00+08:00").unwrap());
        assert!(scheduler.tick().is_empty());
        fs::remove_dir_all(fixture.directory).unwrap();
    }

    #[test]
    fn a_large_forward_clock_jump_records_the_missed_occurrence() {
        let fixture = fixture("clock-forward");
        prepare(&fixture, "23:00");
        // Waking from sleep the next morning: the occurrence is well past the
        // catch-up window and must be recorded as missed exactly once.
        fixture
            .clock
            .set(DateTime::parse_from_rfc3339("2026-12-14T08:00:00+08:00").unwrap());
        let mut scheduler = scheduler(&fixture);
        let outcomes = scheduler.tick();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].result, ExecutionResult::Missed);
        let ExecutionLoad::Loaded(data) = fixture.executions.load().unwrap() else {
            panic!("expected execution data");
        };
        assert!(
            data.app(AppId::UuRemote)
                .is_consumed(NaiveDate::from_ymd_opt(2026, 12, 13).unwrap())
        );
        assert!(
            !data
                .app(AppId::UuRemote)
                .is_consumed(NaiveDate::from_ymd_opt(2026, 12, 14).unwrap())
        );
        assert!(scheduler.tick().is_empty());
        fs::remove_dir_all(fixture.directory).unwrap();
    }
}
