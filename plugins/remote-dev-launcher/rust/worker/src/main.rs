use serde_json::json;
use std::{
    env,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};
use veyrix_remote_dev_core::{
    AppId, AppRuntime, Clock, ConfigError, ConfigLoad, Discovery, ExecutionHistoryStore,
    ExpectedAppIdentity, ExpectedSigner, HealthFlag, JsonFileStore, LaunchRequest, LaunchService,
    LifecycleError, LifecycleFile, LifecycleLoad, LifecycleState, LifecycleStore, LocalTime,
    OccurrenceCalculator, PlatformRuntime, ScheduleConfigStore, Scheduler, SnapshotService,
    SystemClock, Trigger, default_gate, incompatible_schema_version,
    log::{LogEntry, SafeLogger},
};

#[cfg(windows)]
use veyrix_remote_dev_core::win_platform::WindowsPlatform;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    if args.first().is_some_and(|v| v == "snapshot") {
        let root = match args.as_slice() {
            [_] => default_root(),
            [_, flag, root] if flag == "--root" => PathBuf::from(root),
            _ => return Err("invalid snapshot arguments".into()),
        };
        println!("{}", json!(Services::new(&root, None)?.snapshot()?));
        return Ok(());
    }
    if args.first().is_some_and(|value| value == "--supervise") {
        return supervise::serve(&args[1..]);
    }
    ipc::serve(&args)
}

mod ipc;
mod supervise;

struct Services {
    root: PathBuf,
    lifecycle: Arc<LifecycleStore>,
    config: Arc<ScheduleConfigStore>,
    executions: Arc<ExecutionHistoryStore>,
    launcher: Arc<LaunchService>,
    runtime: Arc<PlatformRuntime>,
    logger: SafeLogger,
}

impl Services {
    fn new(root: &Path, state: Option<LifecycleState>) -> Result<Self, String> {
        let lifecycle = LifecycleStore::new(
            JsonFileStore::new(root.join("state/lifecycle.json")),
            gate("lifecycle")?,
        );
        let lifecycle = Arc::new(match state {
            Some(state) => lifecycle.foreground(state),
            None => lifecycle,
        });
        let config = Arc::new(ScheduleConfigStore::new(
            JsonFileStore::new(root.join("config/schedules.json")),
            gate("config")?,
        ));
        let executions = Arc::new(ExecutionHistoryStore::new(
            JsonFileStore::new(root.join("state/executions.json")),
            gate("store")?,
        ));
        let runtime = Arc::new(PlatformRuntime::new(
            platform()?,
            ExpectedAppIdentity {
                signer: ExpectedSigner {
                    subject: "CN=NetEase (Hangzhou) Network Co., Ltd".into(),
                    thumbprints: vec!["2C50C512FF08ABBFFA158D325212F714ACA0E6CB".into()],
                    require_thumbprint: true,
                },
            },
            ExpectedAppIdentity {
                signer: ExpectedSigner {
                    subject: "CN=T3 Tools Inc".into(),
                    thumbprints: vec!["83CE931E1E8C4C6FCFE1DDBC20D6FC5BE010FB96".into()],
                    require_thumbprint: true,
                },
            },
        ));
        let launcher = Arc::new(LaunchService::new(
            Arc::clone(&lifecycle),
            Arc::clone(&config),
            Arc::clone(&executions),
            runtime.clone(),
            gate("claim.uu-remote")?,
            gate("claim.t3-code")?,
            Arc::new(SystemClock),
        ));
        let logger = SafeLogger::new(root.join("logs"));
        Ok(Self {
            root: root.to_path_buf(),
            lifecycle,
            config,
            executions,
            launcher,
            runtime,
            logger,
        })
    }

    fn scheduler(&self) -> Scheduler<chrono::Local, SystemClock> {
        Scheduler::new(
            Arc::clone(&self.lifecycle),
            Arc::clone(&self.config),
            Arc::clone(&self.executions),
            self.runtime.clone(),
            Arc::clone(&self.launcher),
            OccurrenceCalculator::new(chrono::Local),
            SystemClock,
        )
        .with_logger(self.logger.clone())
    }

    fn snapshot(&self) -> Result<veyrix_remote_dev_core::Snapshot, String> {
        let mut health = Vec::new();
        if let Some(flag) = read_supervisor_health(&self.root) {
            health.push(flag);
        }
        let enabled = matches!(
            Self::persisted_lifecycle(&self.root),
            Ok(Some(file)) if file.state == LifecycleState::Enabled
        );
        // The outage flag is meaningful only after a supervisor has actually
        // run for this plugin. A foreground-profile plugin never gets a lease,
        // so an absent file must not be reported as a missing supervisor; a
        // stale lease left behind by a crashed supervisor must.
        if enabled && supervise::leases_stale(&self.root.join("runtime")) {
            health.push(HealthFlag::SupervisorUnavailable);
        }
        SnapshotService::new(
            Arc::clone(&self.lifecycle),
            Arc::clone(&self.config),
            Arc::clone(&self.executions),
            self.runtime.clone(),
            OccurrenceCalculator::new(chrono::Local),
            SystemClock,
        )
        .snapshot(health)
        .map_err(|error| error.to_string())
    }

    fn write_config(
        &self,
        app: AppId,
        time: Option<LocalTime>,
        enabled: bool,
    ) -> Result<(), String> {
        if time.is_some() {
            match self.runtime.discover(app) {
                Discovery::Installed(_) => {}
                Discovery::NotInstalled => return Err("app_not_installed".into()),
                Discovery::IdentityUnverified { reason, .. } => {
                    return Err(format!("identity_unverified: {reason}"));
                }
            }
        }
        let _gate = self
            .lifecycle
            .acquire_gate(Duration::from_secs(5))
            .map_err(|error| error.to_string())?;
        self.ensure_config_writable()?;
        let now = SystemClock.now();
        match time {
            Some(time) => {
                let config = self
                    .config
                    .set_schedule(app, enabled, time, now)
                    .map_err(|error| error.to_string())?;
                if enabled && let Some(schedule) = config.schedule(app) {
                    let calculator = OccurrenceCalculator::new(chrono::Local);
                    if let Some(occurrence) = calculator.today_upcoming(schedule, now) {
                        // 当天更早的时间点可能已经执行过并消耗了当天；
                        // 保存到当天更晚的未来时间点后释放当天，使新时间点可以触发。
                        self.executions
                            .release_occurrence(app, occurrence.occurrence_date)
                            .map_err(|error| error.to_string())?;
                    }
                }
                Ok(())
            }
            None => self
                .config
                .clear_schedule(app, now)
                .map(|_| ())
                .map_err(|error| error.to_string()),
        }
    }

    fn ensure_config_writable(&self) -> Result<(), String> {
        let lifecycle = self.lifecycle_state()?;
        if lifecycle.state.can_edit_config() {
            Ok(())
        } else {
            Err(format!(
                "blocked: lifecycle is {}",
                lifecycle_state_name(lifecycle.state)
            ))
        }
    }

    fn launch_now(&self, app: AppId) -> Result<serde_json::Value, String> {
        let now = SystemClock.now();
        let lifecycle = self.lifecycle_state()?;
        let revision = self.config_revision()?;
        let started = std::time::Instant::now();
        let outcome = self.launcher.launch(
            &LaunchRequest {
                app,
                trigger: Trigger::Manual,
                occurrence: None,
                expected_epoch: lifecycle.lifecycle_epoch,
                expected_revision: revision,
            },
            now,
        );
        let _ = self.logger.log(&LogEntry {
            at: now,
            app,
            occurrence_date: None,
            scheduled_at: None,
            trigger: Trigger::Manual,
            result: outcome.result,
            error_code: outcome.error_code.as_deref(),
            duration_ms: started.elapsed().as_millis(),
        });
        Ok(json!(outcome))
    }

    fn persisted_lifecycle(root: &Path) -> Result<Option<LifecycleFile>, String> {
        let store = LifecycleStore::new(
            JsonFileStore::new(root.join("state/lifecycle.json")),
            gate("lifecycle")?,
        );
        match store.read_readonly() {
            Ok(LifecycleLoad::Loaded(value)) => Ok(Some(value)),
            Ok(LifecycleLoad::Missing) => Ok(None),
            Ok(LifecycleLoad::Corrupt { .. }) => Err("lifecycle state is corrupt".into()),
            Err(error) => Err(error.to_string()),
        }
    }

    fn lifecycle_state(&self) -> Result<veyrix_remote_dev_core::LifecycleFile, String> {
        match self.lifecycle.read() {
            Ok(LifecycleLoad::Loaded(value)) => Ok(value),
            Ok(LifecycleLoad::Missing) => Ok(Default::default()),
            Ok(LifecycleLoad::Corrupt { .. }) => Err("lifecycle state is corrupt".into()),
            Err(LifecycleError::Model(error)) => {
                Err(if incompatible_schema_version(&error).is_some() {
                    "incompatible_data"
                } else {
                    "lifecycle state is invalid"
                }
                .into())
            }
            Err(error) => Err(error.to_string()),
        }
    }

    fn config_revision(&self) -> Result<u64, String> {
        match self.config.load() {
            Ok(ConfigLoad::Loaded(value)) => Ok(value.revision),
            Ok(ConfigLoad::Missing) => Ok(0),
            Ok(ConfigLoad::Corrupt { .. }) => Err("configuration is corrupt".into()),
            Err(ConfigError::Model(error)) => {
                Err(if incompatible_schema_version(&error).is_some() {
                    "incompatible_data"
                } else {
                    "configuration is invalid"
                }
                .into())
            }
            Err(error) => Err(error.to_string()),
        }
    }
}

fn gate(suffix: &str) -> Result<Arc<dyn veyrix_remote_dev_core::storage::Gate>, String> {
    Ok(Arc::from(default_gate(&format!(
        r"Global\Veyrix.Plugin.{}.official.remote-dev-launcher.{suffix}",
        lock_scope()?
    ))))
}

#[cfg(windows)]
fn lock_scope() -> Result<String, String> {
    veyrix_remote_dev_core::win_platform::current_user_sid()
        .ok_or_else(|| "unable to resolve the current user SID".to_owned())
}

#[cfg(not(windows))]
fn lock_scope() -> Result<String, String> {
    Err("Remote Dev Launcher is Windows-only".to_owned())
}

#[cfg(windows)]
fn platform() -> Result<Arc<dyn veyrix_remote_dev_core::Platform>, String> {
    Ok(Arc::new(WindowsPlatform))
}

#[cfg(not(windows))]
fn platform() -> Result<Arc<dyn veyrix_remote_dev_core::Platform>, String> {
    Err("Remote Dev Launcher is Windows-only".into())
}

fn default_root() -> PathBuf {
    env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Veyrix")
        .join("Plugins")
        .join("official.remote-dev-launcher")
}

fn read_supervisor_health(root: &Path) -> Option<HealthFlag> {
    let bytes = std::fs::read(root.join("runtime/supervisor-health.json")).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    match value.get("code")?.as_str()? {
        "worker_restart_exhausted" => Some(HealthFlag::WorkerRestartExhausted),
        "autostart_unavailable" => Some(HealthFlag::AutostartUnavailable),
        "update_recovery_required" => Some(HealthFlag::UpdateRecoveryRequired),
        "supervisor_unavailable" => Some(HealthFlag::SupervisorUnavailable),
        _ => None,
    }
}

fn host_uninstalled(root: &Path) -> bool {
    let marker = env::var_os("PROGRAMDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.to_path_buf())
        .join("Veyrix")
        .join("host-uninstalled");
    marker.exists()
}

fn lifecycle_state_name(state: LifecycleState) -> &'static str {
    match state {
        LifecycleState::InstalledDisabled => "installed_disabled",
        LifecycleState::Enabled => "enabled",
        LifecycleState::Paused => "paused",
        LifecycleState::Updating => "updating",
        LifecycleState::Uninstalling => "uninstalling",
        LifecycleState::Incompatible => "incompatible",
    }
}
