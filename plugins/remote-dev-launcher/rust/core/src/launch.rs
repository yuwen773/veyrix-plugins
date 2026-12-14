use crate::{
    config_store::{ConfigError, ConfigLoad, ScheduleConfigStore},
    execution_store::{ExecutionError, ExecutionHistoryStore, ExecutionLoad, new_attempt},
    identity::{IdentityError, VerifiedApp},
    lifecycle::{LifecycleError, LifecycleLoad, LifecycleStore},
    model::{
        AppId, AttemptState, ExecutionResult, LifecycleState, SUCCESS_DEDUPE_SECONDS, Trigger,
        incompatible_schema_version,
    },
    occurrence::Occurrence,
    platform::{AppRuntime, Discovery, RunningState},
    storage::{Gate, StorageError},
    time::Clock,
};
use chrono::{DateTime, FixedOffset, TimeDelta};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

#[derive(Clone, Debug)]
pub struct LaunchRequest {
    pub app: AppId,
    pub trigger: Trigger,
    pub occurrence: Option<Occurrence>,
    pub expected_epoch: u64,
    pub expected_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchOutcome {
    pub result: ExecutionResult,
    pub error_code: Option<String>,
    pub pid: Option<u32>,
    pub attempt_id: String,
}

impl LaunchOutcome {
    fn blocked(attempt_id: String, reason: &str) -> Self {
        Self {
            result: ExecutionResult::Blocked,
            error_code: Some(reason.to_owned()),
            pid: None,
            attempt_id,
        }
    }
}

enum Prepared {
    Ready(VerifiedApp),
    Failure(AttemptState, &'static str),
}

pub struct LaunchService {
    lifecycle: Arc<LifecycleStore>,
    config: Arc<ScheduleConfigStore>,
    executions: Arc<ExecutionHistoryStore>,
    runtime: Arc<dyn AppRuntime>,
    uu_claim: Arc<dyn Gate>,
    t3_claim: Arc<dyn Gate>,
    clock: Arc<dyn Clock>,
    sequence: AtomicU64,
}

impl LaunchService {
    pub fn new(
        lifecycle: Arc<LifecycleStore>,
        config: Arc<ScheduleConfigStore>,
        executions: Arc<ExecutionHistoryStore>,
        runtime: Arc<dyn AppRuntime>,
        uu_claim: Arc<dyn Gate>,
        t3_claim: Arc<dyn Gate>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            lifecycle,
            config,
            executions,
            runtime,
            uu_claim,
            t3_claim,
            clock,
            sequence: AtomicU64::new(1),
        }
    }

    fn claim(&self, app: AppId) -> &Arc<dyn Gate> {
        match app {
            AppId::UuRemote => &self.uu_claim,
            AppId::T3Code => &self.t3_claim,
        }
    }

    pub fn launch(&self, request: &LaunchRequest, now: DateTime<FixedOffset>) -> LaunchOutcome {
        let attempt_id = self.next_attempt_id(now);
        if let Err(reason) = self.evaluate_request(request) {
            let outcome = LaunchOutcome::blocked(attempt_id.clone(), reason);
            let _ = self.record_blocked(request, &outcome, now);
            return outcome;
        }

        let prepared = self.prepare(request);

        let _claim = match self.claim(request.app).acquire(Duration::from_secs(10)) {
            Ok(value) => value,
            Err(StorageError::LockTimeout) => {
                let outcome = LaunchOutcome::blocked(attempt_id.clone(), "claim_busy");
                let _ = self.record_blocked(request, &outcome, now);
                return outcome;
            }
            Err(_) => {
                let outcome = LaunchOutcome::blocked(attempt_id.clone(), "claim_unavailable");
                let _ = self.record_blocked(request, &outcome, now);
                return outcome;
            }
        };
        let commit_now = self.clock.now();

        let verified = match prepared {
            Prepared::Ready(value) => value,
            Prepared::Failure(state, error) => {
                return self.finish_without_process(request, attempt_id, state, error, commit_now);
            }
        };

        match self.runtime.running(request.app, &verified.install_root) {
            RunningState::Running | RunningState::UnknownPath => {
                return self.finish_without_process(
                    request,
                    attempt_id,
                    AttemptState::AlreadyRunning,
                    "",
                    commit_now,
                );
            }
            RunningState::NotRunning => {}
        }
        match self.executions.load() {
            Ok(ExecutionLoad::Loaded(data)) => {
                if let Some(last) = data.app(request.app).last_successful_launch_at
                    && commit_now >= last
                    && commit_now - last <= TimeDelta::seconds(SUCCESS_DEDUPE_SECONDS)
                {
                    return self.finish_without_process(
                        request,
                        attempt_id,
                        AttemptState::AlreadyRunning,
                        "",
                        commit_now,
                    );
                }
            }
            Ok(ExecutionLoad::Missing) => {}
            Ok(ExecutionLoad::Corrupt { .. }) => {
                return LaunchOutcome::blocked(attempt_id, "data_corrupt");
            }
            Err(ExecutionError::Model(error)) => {
                return LaunchOutcome::blocked(
                    attempt_id,
                    if incompatible_schema_version(&error).is_some() {
                        "incompatible_data"
                    } else {
                        "store_invalid"
                    },
                );
            }
            Err(_) => return LaunchOutcome::blocked(attempt_id, "store_unavailable"),
        }
        if let Err(reason) = self.runtime.revalidate(&verified) {
            return self.finish_without_process(
                request,
                attempt_id,
                AttemptState::IdentityUnverified,
                reason_code(&reason),
                commit_now,
            );
        }

        let gate = match self.lifecycle.acquire_gate(Duration::from_secs(5)) {
            Ok(value) => value,
            Err(crate::lifecycle::LifecycleError::Storage(StorageError::LockTimeout)) => {
                return LaunchOutcome::blocked(attempt_id, "lifecycle_gate_busy");
            }
            Err(_) => return LaunchOutcome::blocked(attempt_id, "lifecycle_gate_unavailable"),
        };
        if let Err(reason) = self.evaluate_request(request) {
            drop(gate);
            let outcome = LaunchOutcome::blocked(attempt_id.clone(), reason);
            let _ = self.record_blocked(request, &outcome, commit_now);
            return outcome;
        }
        let final_now = self.clock.now();
        if let Some(occurrence) = &request.occurrence {
            if final_now < occurrence.scheduled_at {
                drop(gate);
                let outcome = LaunchOutcome::blocked(attempt_id.clone(), "clock_moved_backwards");
                let _ = self.record_blocked(request, &outcome, final_now);
                return outcome;
            }
            if occurrence.is_past_catch_up(final_now) {
                drop(gate);
                return self.finish_without_process(
                    request,
                    attempt_id,
                    AttemptState::Missed,
                    "",
                    final_now,
                );
            }
        }

        let attempt = new_attempt(
            attempt_id.clone(),
            request.app,
            request.trigger,
            request
                .occurrence
                .as_ref()
                .map(|value| value.occurrence_date),
            request.occurrence.as_ref().map(|value| value.scheduled_at),
            final_now,
        );
        if self.executions.begin_attempt(attempt.clone()).is_err() {
            let _ = self.executions.record_result(
                crate::model::AttemptRecord {
                    state: AttemptState::Failed,
                    error_code: Some("storage_write_failed".to_owned()),
                    ..attempt
                },
                final_now,
            );
            drop(gate);
            return LaunchOutcome {
                result: ExecutionResult::Failed,
                error_code: Some("storage_write_failed".to_owned()),
                pid: None,
                attempt_id,
            };
        }

        let launched = self.runtime.launch(&verified);
        drop(gate);
        let (state, pid, error) = match launched {
            Ok(pid) => (AttemptState::Launched, Some(pid), None),
            Err(error) => {
                let (state, code) = match error {
                    crate::platform::LaunchError::ProcessCreate(_) => {
                        (AttemptState::Failed, "process_create_failed".to_owned())
                    }
                    crate::platform::LaunchError::Identity(reason) => (
                        AttemptState::IdentityUnverified,
                        reason_code(&reason).to_owned(),
                    ),
                };
                (state, None, Some(code))
            }
        };
        if let Err(error) =
            self.executions
                .complete_attempt(&attempt_id, state, pid, error.clone(), final_now)
        {
            return LaunchOutcome {
                result: state.result().unwrap_or(ExecutionResult::Failed),
                error_code: Some(format!("result_write_failed:{}", error)),
                pid,
                attempt_id,
            };
        }
        LaunchOutcome {
            result: state.result().unwrap_or(ExecutionResult::Failed),
            error_code: error,
            pid,
            attempt_id,
        }
    }

    fn evaluate_request(&self, request: &LaunchRequest) -> Result<(), &'static str> {
        let lifecycle = match self.lifecycle.read() {
            Ok(LifecycleLoad::Loaded(value)) => value,
            Ok(LifecycleLoad::Missing) => crate::model::LifecycleFile::default(),
            Ok(LifecycleLoad::Corrupt { .. }) => return Err("data_corrupt"),
            Err(LifecycleError::Model(error)) => {
                return Err(if incompatible_schema_version(&error).is_some() {
                    "incompatible_data"
                } else {
                    "lifecycle_invalid"
                });
            }
            Err(_) => return Err("lifecycle_unavailable"),
        };
        if lifecycle.state != LifecycleState::Enabled {
            return Err(lifecycle_reason(lifecycle.state));
        }
        if lifecycle.lifecycle_epoch != request.expected_epoch {
            return Err("lifecycle_epoch_changed");
        }
        match self.executions.has_launching(request.app) {
            Ok(true) => return Err("attempt_in_progress"),
            Ok(false) => {}
            Err(ExecutionError::Model(error)) => {
                return Err(if incompatible_schema_version(&error).is_some() {
                    "incompatible_data"
                } else {
                    "store_invalid"
                });
            }
            Err(ExecutionError::Corrupt) => return Err("data_corrupt"),
            Err(_) => return Err("store_unavailable"),
        }
        if let Some(occurrence) = &request.occurrence {
            let config = match self.config.load() {
                Ok(ConfigLoad::Loaded(value)) => value,
                Ok(ConfigLoad::Missing) => crate::model::ScheduleConfig::default(),
                Ok(ConfigLoad::Corrupt { .. }) => return Err("data_corrupt"),
                Err(ConfigError::Model(error)) => {
                    return Err(if incompatible_schema_version(&error).is_some() {
                        "incompatible_data"
                    } else {
                        "config_invalid"
                    });
                }
                Err(_) => return Err("config_unavailable"),
            };
            if config.revision != request.expected_revision {
                return Err("config_changed");
            }
            let Some(schedule) = config.schedule(request.app) else {
                return Err("config_changed");
            };
            if !schedule.enabled
                || schedule.time_local != occurrence.time_local
                || occurrence.scheduled_at <= schedule.effective_from
                || lifecycle.suppresses(occurrence.scheduled_at)
            {
                return Err("config_changed");
            }
            match self.executions.load() {
                Ok(ExecutionLoad::Loaded(data))
                    if data
                        .app(request.app)
                        .is_consumed(occurrence.occurrence_date) =>
                {
                    return Err("occurrence_consumed");
                }
                Ok(ExecutionLoad::Loaded(_) | ExecutionLoad::Missing) => {}
                Ok(ExecutionLoad::Corrupt { .. }) => return Err("data_corrupt"),
                Err(ExecutionError::Model(error)) => {
                    return Err(if incompatible_schema_version(&error).is_some() {
                        "incompatible_data"
                    } else {
                        "store_invalid"
                    });
                }
                Err(_) => return Err("store_unavailable"),
            }
        }
        Ok(())
    }

    fn prepare(&self, request: &LaunchRequest) -> Prepared {
        let discovery = self.runtime.discover(request.app);
        let installation = match discovery {
            Discovery::Installed(value) => value,
            Discovery::NotInstalled => {
                return Prepared::Failure(AttemptState::Failed, "app_not_installed");
            }
            Discovery::IdentityUnverified { reason, .. } => {
                return Prepared::Failure(AttemptState::IdentityUnverified, reason_code(&reason));
            }
        };
        match self.runtime.verify(request.app, &installation) {
            Ok(value) => Prepared::Ready(value),
            Err(reason) => {
                Prepared::Failure(AttemptState::IdentityUnverified, reason_code(&reason))
            }
        }
    }

    fn finish_without_process(
        &self,
        request: &LaunchRequest,
        attempt_id: String,
        state: AttemptState,
        error_code: &str,
        now: DateTime<FixedOffset>,
    ) -> LaunchOutcome {
        let gate = match self.lifecycle.acquire_gate(Duration::from_secs(5)) {
            Ok(value) => value,
            Err(_) => {
                let outcome = LaunchOutcome::blocked(attempt_id, "lifecycle_gate_unavailable");
                let _ = self.record_blocked(request, &outcome, now);
                return outcome;
            }
        };
        let now = self.clock.now();
        if let Err(reason) = self.evaluate_request(request) {
            drop(gate);
            let outcome = LaunchOutcome::blocked(attempt_id.clone(), reason);
            let _ = self.record_blocked(request, &outcome, now);
            return outcome;
        }
        let (state, error_code) = match &request.occurrence {
            Some(occurrence) if now < occurrence.scheduled_at => {
                drop(gate);
                let outcome = LaunchOutcome::blocked(attempt_id.clone(), "clock_moved_backwards");
                let _ = self.record_blocked(request, &outcome, now);
                return outcome;
            }
            Some(occurrence) if occurrence.is_past_catch_up(now) => {
                (AttemptState::Missed, String::new())
            }
            Some(_) if state == AttemptState::Missed => {
                drop(gate);
                let outcome = LaunchOutcome::blocked(attempt_id.clone(), "config_changed");
                let _ = self.record_blocked(request, &outcome, now);
                return outcome;
            }
            _ => (state, error_code.to_owned()),
        };
        let attempt = new_attempt(
            attempt_id.clone(),
            request.app,
            request.trigger,
            request
                .occurrence
                .as_ref()
                .map(|value| value.occurrence_date),
            request.occurrence.as_ref().map(|value| value.scheduled_at),
            now,
        );
        let result = state.result().unwrap_or(ExecutionResult::Failed);
        if self
            .executions
            .record_result(
                crate::model::AttemptRecord {
                    state,
                    error_code: (!error_code.is_empty()).then(|| error_code.to_owned()),
                    ..attempt
                },
                now,
            )
            .is_err()
        {
            drop(gate);
            return LaunchOutcome {
                result,
                error_code: Some("storage_write_failed".to_owned()),
                pid: None,
                attempt_id,
            };
        }
        drop(gate);
        LaunchOutcome {
            result,
            error_code: (!error_code.is_empty()).then(|| error_code.to_owned()),
            pid: None,
            attempt_id,
        }
    }

    fn record_blocked(
        &self,
        request: &LaunchRequest,
        outcome: &LaunchOutcome,
        now: DateTime<FixedOffset>,
    ) -> Result<(), crate::execution_store::ExecutionError> {
        let attempt = new_attempt(
            outcome.attempt_id.clone(),
            request.app,
            request.trigger,
            request
                .occurrence
                .as_ref()
                .map(|value| value.occurrence_date),
            request.occurrence.as_ref().map(|value| value.scheduled_at),
            now,
        );
        self.executions.record_result(
            crate::model::AttemptRecord {
                state: AttemptState::Blocked,
                error_code: outcome.error_code.clone(),
                ..attempt
            },
            now,
        )
    }

    fn next_attempt_id(&self, now: DateTime<FixedOffset>) -> String {
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
        format!(
            "attempt-{}-{}-{sequence}",
            now.timestamp_millis(),
            std::process::id()
        )
    }
}

fn lifecycle_reason(state: LifecycleState) -> &'static str {
    match state {
        LifecycleState::InstalledDisabled => "lifecycle_disabled",
        LifecycleState::Paused => "lifecycle_paused",
        LifecycleState::Updating => "lifecycle_updating",
        LifecycleState::Uninstalling => "lifecycle_uninstalling",
        LifecycleState::Incompatible => "lifecycle_incompatible",
        LifecycleState::Enabled => "lifecycle_enabled",
    }
}

pub fn reason_code(error: &IdentityError) -> &'static str {
    match error {
        IdentityError::PathOutsideInstallRoot => "path_outside_install_root",
        IdentityError::PathReparsePoint => "path_reparse_point",
        IdentityError::FileNameMismatch => "file_name_mismatch",
        IdentityError::FileNotFound => "file_not_found",
        IdentityError::FileIdentityChanged => "file_identity_changed",
        IdentityError::SignatureUntrusted => "signature_untrusted",
        IdentityError::SignerMismatch => "signer_mismatch",
        IdentityError::Unsupported => "identity_unsupported",
        IdentityError::Io(_) => "identity_io_failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        execution_store::ExecutionLoad,
        identity::{FileIdentity, SignatureIdentity, VerifiedApp},
        model::{LocalTime, ScheduleConfig},
        occurrence::OccurrenceCalculator,
        platform::{Discovery, Installation, LaunchError, RunningState},
        storage::{GateGuard, InProcessGate, JsonFileStore, StorageError},
        time::{Clock, ManualClock},
    };
    use chrono::TimeDelta;
    use std::{
        fs,
        path::PathBuf,
        sync::{
            Arc,
            atomic::{AtomicU32, AtomicUsize, Ordering},
        },
    };

    struct FailingGate {
        calls: AtomicUsize,
        fail_at: usize,
    }

    impl Gate for FailingGate {
        fn acquire(&self, _timeout: Duration) -> Result<GateGuard, StorageError> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if call == self.fail_at {
                return Err(StorageError::LockTimeout);
            }
            Ok(GateGuard::new(|| {}))
        }
    }

    struct FakeRuntime {
        discovery: Discovery,
        running: RunningState,
        verify_error: Option<IdentityError>,
        revalidate_error: Option<IdentityError>,
        advance_on_revalidate: Option<(ManualClock, TimeDelta)>,
        launch_result: Result<u32, LaunchError>,
        launches: AtomicU32,
    }

    impl FakeRuntime {
        fn installed() -> Self {
            Self {
                discovery: Discovery::Installed(Installation {
                    app_id: AppId::UuRemote,
                    install_root: PathBuf::from(r"D:\Apps\GameViewer"),
                    executable: PathBuf::from(r"D:\Apps\GameViewer\GameViewer.exe"),
                    source: crate::platform::DiscoverySource::UuNative,
                }),
                running: RunningState::NotRunning,
                verify_error: None,
                revalidate_error: None,
                advance_on_revalidate: None,
                launch_result: Ok(4242),
                launches: AtomicU32::new(0),
            }
        }
    }

    impl AppRuntime for FakeRuntime {
        fn discover(&self, _app: AppId) -> Discovery {
            self.discovery.clone()
        }

        fn running(&self, _app: AppId, _install_root: &std::path::Path) -> RunningState {
            self.running
        }

        fn verify(
            &self,
            app: AppId,
            installation: &Installation,
        ) -> Result<VerifiedApp, IdentityError> {
            if let Some(error) = &self.verify_error {
                return Err(error.clone());
            }
            Ok(verified(app, installation))
        }

        fn revalidate(&self, _app: &VerifiedApp) -> Result<(), IdentityError> {
            if let Some(error) = &self.revalidate_error {
                return Err(error.clone());
            }
            if let Some((clock, delta)) = &self.advance_on_revalidate {
                clock.advance(*delta);
            }
            Ok(())
        }

        fn launch(&self, _app: &VerifiedApp) -> Result<u32, LaunchError> {
            self.launches.fetch_add(1, Ordering::Relaxed);
            match &self.launch_result {
                Ok(pid) => Ok(*pid),
                Err(error) => Err(error.clone()),
            }
        }
    }

    fn verified(app: AppId, installation: &Installation) -> VerifiedApp {
        VerifiedApp {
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
        }
    }

    struct Fixture {
        lifecycle: Arc<LifecycleStore>,
        config: Arc<ScheduleConfigStore>,
        executions: Arc<ExecutionHistoryStore>,
        launcher: LaunchService,
        runtime: Arc<FakeRuntime>,
        clock: ManualClock,
        directory: PathBuf,
    }

    fn fixture(name: &str) -> Fixture {
        fixture_with(name, FakeRuntime::installed())
    }

    fn fixture_with(name: &str, runtime: FakeRuntime) -> Fixture {
        fixture_with_clock(
            name,
            runtime,
            ManualClock::new(DateTime::parse_from_rfc3339("2026-12-13T23:00:02+08:00").unwrap()),
        )
    }

    fn fixture_with_clock(name: &str, runtime: FakeRuntime, clock: ManualClock) -> Fixture {
        fixture_with_execution_gate(name, runtime, clock, Arc::new(InProcessGate::default()))
    }

    fn fixture_with_execution_gate(
        name: &str,
        runtime: FakeRuntime,
        clock: ManualClock,
        execution_gate: Arc<dyn Gate>,
    ) -> Fixture {
        let directory = std::env::temp_dir().join(format!(
            "veyrix-remote-dev-launch-{}-{name}",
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
            execution_gate,
        ));
        let runtime = Arc::new(runtime);
        let launcher = LaunchService::new(
            Arc::clone(&lifecycle),
            Arc::clone(&config),
            Arc::clone(&executions),
            Arc::clone(&runtime) as Arc<dyn AppRuntime>,
            Arc::new(InProcessGate::default()),
            Arc::new(InProcessGate::default()),
            Arc::new(clock.clone()),
        );
        Fixture {
            lifecycle,
            config,
            executions,
            launcher,
            runtime,
            clock,
            directory,
        }
    }

    fn enable(fixture: &Fixture) {
        fixture
            .lifecycle
            .transition(
                LifecycleState::Enabled,
                Some(DateTime::parse_from_rfc3339("2026-12-13T17:00:00+08:00").unwrap()),
                None,
                None,
            )
            .unwrap();
    }

    fn schedule(fixture: &Fixture) -> ScheduleConfig {
        fixture
            .config
            .set_schedule(
                AppId::UuRemote,
                true,
                LocalTime::parse("23:00").unwrap(),
                DateTime::parse_from_rfc3339("2026-12-13T18:00:00+08:00").unwrap(),
            )
            .unwrap()
    }

    fn occurrence_from(config: &ScheduleConfig) -> Occurrence {
        OccurrenceCalculator::new(chrono::FixedOffset::east_opt(8 * 3600).unwrap())
            .for_date(
                config.schedule(AppId::UuRemote).unwrap(),
                chrono::NaiveDate::from_ymd_opt(2026, 12, 13).unwrap(),
            )
            .unwrap()
    }

    #[test]
    fn scheduled_launch_commits_once_and_consumes_the_occurrence() {
        let fixture = fixture("scheduled");
        enable(&fixture);
        let config = schedule(&fixture);
        let occurrence = occurrence_from(&config);
        let outcome = fixture.launcher.launch(
            &LaunchRequest {
                app: AppId::UuRemote,
                trigger: Trigger::Scheduled,
                occurrence: Some(occurrence),
                expected_epoch: 1,
                expected_revision: config.revision,
            },
            fixture.clock.now(),
        );
        assert_eq!(outcome.result, ExecutionResult::Launched);
        let ExecutionLoad::Loaded(data) = fixture.executions.load().unwrap() else {
            panic!("expected execution data");
        };
        assert!(
            data.app(AppId::UuRemote)
                .is_consumed(chrono::NaiveDate::from_ymd_opt(2026, 12, 13).unwrap())
        );
        fs::remove_dir_all(fixture.directory).unwrap();
    }

    #[test]
    fn launching_write_failure_is_reported_without_creating_a_process() {
        let fixture = fixture_with_execution_gate(
            "launching-write-failed",
            FakeRuntime::installed(),
            ManualClock::new(DateTime::parse_from_rfc3339("2026-12-13T23:00:02+08:00").unwrap()),
            Arc::new(FailingGate {
                calls: AtomicUsize::new(0),
                fail_at: 6,
            }),
        );
        enable(&fixture);
        let config = schedule(&fixture);
        let occurrence = occurrence_from(&config);
        let outcome = fixture.launcher.launch(
            &LaunchRequest {
                app: AppId::UuRemote,
                trigger: Trigger::Scheduled,
                occurrence: Some(occurrence),
                expected_epoch: 1,
                expected_revision: config.revision,
            },
            fixture.clock.now(),
        );
        assert_eq!(
            outcome.result,
            ExecutionResult::Failed,
            "error_code={:?}",
            outcome.error_code
        );
        assert_eq!(outcome.error_code.as_deref(), Some("storage_write_failed"));
        assert_eq!(fixture.runtime.launches.load(Ordering::Relaxed), 0);
        let ExecutionLoad::Loaded(data) = fixture.executions.load().unwrap() else {
            panic!("expected execution data");
        };
        let record = data.recent.last().expect("failed attempt record");
        assert_eq!(record.state, AttemptState::Failed);
        assert!(
            data.app(AppId::UuRemote)
                .is_consumed(chrono::NaiveDate::from_ymd_opt(2026, 12, 13).unwrap())
        );
        fs::remove_dir_all(fixture.directory).unwrap();
    }

    #[test]
    fn paused_lifecycle_blocks_without_consuming() {
        let fixture = fixture("paused");
        fixture
            .lifecycle
            .transition(
                LifecycleState::Paused,
                Some(DateTime::parse_from_rfc3339("2026-12-13T17:00:00+08:00").unwrap()),
                None,
                None,
            )
            .unwrap();
        let config = schedule(&fixture);
        let occurrence = occurrence_from(&config);
        let outcome = fixture.launcher.launch(
            &LaunchRequest {
                app: AppId::UuRemote,
                trigger: Trigger::Scheduled,
                occurrence: Some(occurrence),
                expected_epoch: 1,
                expected_revision: config.revision,
            },
            fixture.clock.now(),
        );
        assert_eq!(outcome.result, ExecutionResult::Blocked);
        assert_eq!(outcome.error_code.as_deref(), Some("lifecycle_paused"));
        let ExecutionLoad::Loaded(data) = fixture.executions.load().unwrap() else {
            panic!("expected execution data");
        };
        assert!(
            !data
                .app(AppId::UuRemote)
                .is_consumed(chrono::NaiveDate::from_ymd_opt(2026, 12, 13).unwrap())
        );
        fs::remove_dir_all(fixture.directory).unwrap();
    }

    #[test]
    fn manual_launch_does_not_require_a_schedule_or_consume_one() {
        let fixture = fixture("manual");
        enable(&fixture);
        let outcome = fixture.launcher.launch(
            &LaunchRequest {
                app: AppId::UuRemote,
                trigger: Trigger::Manual,
                occurrence: None,
                expected_epoch: 1,
                expected_revision: 0,
            },
            fixture.clock.now(),
        );
        assert_eq!(outcome.result, ExecutionResult::Launched);
        let ExecutionLoad::Loaded(data) = fixture.executions.load().unwrap() else {
            panic!("expected execution data");
        };
        assert!(
            data.app(AppId::UuRemote)
                .consumed_occurrence_dates
                .is_empty()
        );
        fs::remove_dir_all(fixture.directory).unwrap();
    }

    #[test]
    fn recent_successful_launch_deduplicates_concurrent_requests() {
        let fixture = fixture("dedupe");
        enable(&fixture);
        let outcome = fixture.launcher.launch(
            &LaunchRequest {
                app: AppId::UuRemote,
                trigger: Trigger::Manual,
                occurrence: None,
                expected_epoch: 1,
                expected_revision: 0,
            },
            fixture.clock.now(),
        );
        assert_eq!(outcome.result, ExecutionResult::Launched);
        fixture.clock.advance(TimeDelta::seconds(10));
        let outcome = fixture.launcher.launch(
            &LaunchRequest {
                app: AppId::UuRemote,
                trigger: Trigger::Manual,
                occurrence: None,
                expected_epoch: 1,
                expected_revision: 0,
            },
            fixture.clock.now(),
        );
        assert_eq!(outcome.result, ExecutionResult::AlreadyRunning);
        fs::remove_dir_all(fixture.directory).unwrap();
    }

    #[test]
    fn identity_failure_at_launch_is_recorded_as_identity_unverified() {
        let runtime = FakeRuntime {
            launch_result: Err(LaunchError::Identity(IdentityError::FileIdentityChanged)),
            ..FakeRuntime::installed()
        };
        let fixture = fixture_with("launch-identity", runtime);
        enable(&fixture);
        let outcome = fixture.launcher.launch(
            &LaunchRequest {
                app: AppId::UuRemote,
                trigger: Trigger::Manual,
                occurrence: None,
                expected_epoch: 1,
                expected_revision: 0,
            },
            fixture.clock.now(),
        );
        assert_eq!(outcome.result, ExecutionResult::IdentityUnverified);
        assert_eq!(outcome.error_code.as_deref(), Some("file_identity_changed"));
        let ExecutionLoad::Loaded(data) = fixture.executions.load().unwrap() else {
            panic!("expected execution data");
        };
        assert_eq!(
            data.app(AppId::UuRemote).last_result,
            Some(ExecutionResult::IdentityUnverified)
        );
        fs::remove_dir_all(fixture.directory).unwrap();
    }

    #[test]
    fn final_commit_time_marks_a_late_attempt_as_missed() {
        let clock =
            ManualClock::new(DateTime::parse_from_rfc3339("2026-12-13T23:00:02+08:00").unwrap());
        let runtime = FakeRuntime {
            advance_on_revalidate: Some((clock.clone(), TimeDelta::minutes(31))),
            ..FakeRuntime::installed()
        };
        let fixture = fixture_with_clock("late-final-commit", runtime, clock);
        enable(&fixture);
        let config = schedule(&fixture);
        let occurrence = occurrence_from(&config);
        let outcome = fixture.launcher.launch(
            &LaunchRequest {
                app: AppId::UuRemote,
                trigger: Trigger::Scheduled,
                occurrence: Some(occurrence),
                expected_epoch: 1,
                expected_revision: config.revision,
            },
            fixture.clock.now(),
        );
        assert_eq!(outcome.result, ExecutionResult::Missed);
        let ExecutionLoad::Loaded(data) = fixture.executions.load().unwrap() else {
            panic!("expected execution data");
        };
        assert!(
            data.app(AppId::UuRemote)
                .is_consumed(chrono::NaiveDate::from_ymd_opt(2026, 12, 13).unwrap())
        );
        fs::remove_dir_all(fixture.directory).unwrap();
    }

    #[test]
    fn final_commit_time_before_the_schedule_blocks_without_consuming() {
        let clock =
            ManualClock::new(DateTime::parse_from_rfc3339("2026-12-13T23:00:02+08:00").unwrap());
        let runtime = FakeRuntime {
            advance_on_revalidate: Some((clock.clone(), TimeDelta::minutes(-2))),
            ..FakeRuntime::installed()
        };
        let fixture = fixture_with_clock("rewound-final-commit", runtime, clock);
        enable(&fixture);
        let config = schedule(&fixture);
        let occurrence = occurrence_from(&config);
        let outcome = fixture.launcher.launch(
            &LaunchRequest {
                app: AppId::UuRemote,
                trigger: Trigger::Scheduled,
                occurrence: Some(occurrence),
                expected_epoch: 1,
                expected_revision: config.revision,
            },
            fixture.clock.now(),
        );
        assert_eq!(outcome.result, ExecutionResult::Blocked);
        assert_eq!(outcome.error_code.as_deref(), Some("clock_moved_backwards"));
        let ExecutionLoad::Loaded(data) = fixture.executions.load().unwrap() else {
            panic!("expected execution data");
        };
        assert!(
            !data
                .app(AppId::UuRemote)
                .is_consumed(chrono::NaiveDate::from_ymd_opt(2026, 12, 13).unwrap())
        );
        fs::remove_dir_all(fixture.directory).unwrap();
    }

    #[test]
    fn an_unfinished_launching_record_blocks_a_second_attempt() {
        let fixture = fixture("launching-guard");
        enable(&fixture);
        let config = schedule(&fixture);
        let occurrence = occurrence_from(&config);
        let attempt = crate::execution_store::new_attempt(
            "attempt-existing".into(),
            AppId::UuRemote,
            Trigger::Scheduled,
            Some(occurrence.occurrence_date),
            Some(occurrence.scheduled_at),
            fixture.clock.now(),
        );
        fixture.executions.begin_attempt(attempt).unwrap();
        let outcome = fixture.launcher.launch(
            &LaunchRequest {
                app: AppId::UuRemote,
                trigger: Trigger::Scheduled,
                occurrence: Some(occurrence),
                expected_epoch: 1,
                expected_revision: config.revision,
            },
            fixture.clock.now(),
        );
        assert_eq!(outcome.result, ExecutionResult::Blocked);
        assert_eq!(outcome.error_code.as_deref(), Some("attempt_in_progress"));
        fs::remove_dir_all(fixture.directory).unwrap();
    }
}
