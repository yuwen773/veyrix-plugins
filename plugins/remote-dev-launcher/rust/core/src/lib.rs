//! Domain logic for the official Remote Dev Launcher plugin.
//!
//! The crate deliberately keeps platform lifecycle, process creation and
//! registry access behind traits. The host owns supervisor and start-on-login
//! implementation; this crate owns occurrence calculation, stores, identity
//! checks, launch commits and update recovery.

pub mod adapters;
pub mod config_store;
pub mod execution_store;
pub mod identity;
pub mod launch;
pub mod lifecycle;
pub mod log;
pub mod model;
pub mod occurrence;
pub mod platform;
pub mod scheduler;
pub mod snapshot;
pub mod storage;
pub mod time;

#[cfg(windows)]
pub mod win_platform;

pub use adapters::{ExpectedAppIdentity, PlatformRuntime, parse_display_icon};
pub use config_store::{ConfigError, ConfigLoad, ScheduleConfigStore};
pub use execution_store::{ExecutionError, ExecutionHistoryStore, ExecutionLoad};
pub use identity::{ExpectedSigner, IdentityError, VerifiedApp};
pub use launch::{LaunchOutcome, LaunchRequest, LaunchService};
pub use lifecycle::{LifecycleError, LifecycleLoad, LifecycleStore};
pub use model::{
    AppId, AppSnapshot, AttemptRecord, AttemptState, ExecutionResult, HealthFlag, IdentityStatus,
    LifecycleFile, LifecycleState, LocalTime, PLUGIN_ID, Schedule, ScheduleConfig, Snapshot,
    Trigger, incompatible_schema_version,
};
pub use occurrence::{Occurrence, OccurrenceCalculator};
pub use platform::{AppRuntime, Discovery, Installation, Platform, RunningState};
pub use scheduler::{Scheduler, worker_loop};
pub use snapshot::SnapshotService;
pub use storage::{Gate, JsonFileStore, default_gate};
pub use time::{Clock, ManualClock, SystemClock, WallTimeZone, next_local_midnight};
