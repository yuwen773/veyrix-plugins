use chrono::{DateTime, FixedOffset, NaiveDate, NaiveTime, TimeDelta};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

pub const PLUGIN_ID: &str = "official.remote-dev-launcher";
pub const SCHEMA_VERSION: u16 = 1;
pub const CATCH_UP_WINDOW: TimeDelta = TimeDelta::minutes(30);
pub const CLAIM_TIMEOUT_SECONDS: u64 = 10;
pub const CLAIM_RETRY_SECONDS: u64 = 15;
pub const SUCCESS_DEDUPE_SECONDS: i64 = 60;
pub const MAX_CONSUMED_DATES: usize = 14;
pub const RECENT_LIMIT: usize = 200;
pub const RECENT_RETENTION_DAYS: i64 = 90;
pub const SNAPSHOT_BYTES_LIMIT: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AppId {
    UuRemote,
    T3Code,
}

impl AppId {
    pub const ALL: [Self; 2] = [Self::UuRemote, Self::T3Code];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UuRemote => "uu-remote",
            Self::T3Code => "t3-code",
        }
    }

    pub fn parse(value: &str) -> Result<Self, ModelError> {
        match value {
            "uu-remote" => Ok(Self::UuRemote),
            "t3-code" => Ok(Self::T3Code),
            _ => Err(ModelError::InvalidAppId),
        }
    }
}

impl fmt::Display for AppId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for AppId {
    type Err = ModelError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

impl Serialize for AppId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for AppId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::parse(&value).map_err(serde::de::Error::custom)
    }
}

pub struct KnownAppSpec {
    pub id: AppId,
    pub display_name: &'static str,
    pub exe_name: &'static str,
}

pub const KNOWN_APPS: [KnownAppSpec; 2] = [
    KnownAppSpec {
        id: AppId::UuRemote,
        display_name: "UU远程",
        exe_name: "GameViewer.exe",
    },
    KnownAppSpec {
        id: AppId::T3Code,
        display_name: "T3 Code",
        exe_name: "T3 Code (Beta).exe",
    },
];

pub fn known_app(app: AppId) -> &'static KnownAppSpec {
    KNOWN_APPS
        .iter()
        .find(|spec| spec.id == app)
        .expect("all AppId variants have a known-app specification")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LocalTime(NaiveTime);

impl LocalTime {
    pub fn parse(value: &str) -> Result<Self, ModelError> {
        if value.len() != 5 || value.as_bytes().get(2) != Some(&b':') {
            return Err(ModelError::InvalidTime);
        }
        let hour = value[..2]
            .parse::<u32>()
            .map_err(|_| ModelError::InvalidTime)?;
        let minute = value[3..]
            .parse::<u32>()
            .map_err(|_| ModelError::InvalidTime)?;
        if hour > 23 || minute > 59 {
            return Err(ModelError::InvalidTime);
        }
        NaiveTime::from_hms_opt(hour, minute, 0)
            .map(Self)
            .ok_or(ModelError::InvalidTime)
    }

    pub fn from_naive(value: NaiveTime) -> Self {
        Self(value)
    }

    pub fn to_naive(self) -> NaiveTime {
        self.0
    }

    pub fn as_string(self) -> String {
        self.0.format("%H:%M").to_string()
    }
}

impl fmt::Display for LocalTime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.as_string())
    }
}

impl Serialize for LocalTime {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.as_string())
    }
}

impl<'de> Deserialize<'de> for LocalTime {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::parse(&value).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Schedule {
    pub app_id: AppId,
    pub enabled: bool,
    pub time_local: LocalTime,
    pub effective_from: DateTime<FixedOffset>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScheduleConfig {
    pub schema_version: u16,
    pub revision: u64,
    pub schedules: Vec<Schedule>,
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            revision: 0,
            schedules: Vec::new(),
        }
    }
}

impl ScheduleConfig {
    pub fn migrate(mut self) -> Result<Self, ModelError> {
        self.schema_version = migrate_schema_version(self.schema_version)?;
        self.validate()?;
        Ok(self)
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        validate_schema_version(self.schema_version)?;
        let mut seen = Vec::new();
        for schedule in &self.schedules {
            if seen.contains(&schedule.app_id) {
                return Err(ModelError::DuplicateSchedule(schedule.app_id));
            }
            seen.push(schedule.app_id);
        }
        Ok(())
    }

    pub fn schedule(&self, app: AppId) -> Option<&Schedule> {
        self.schedules
            .iter()
            .find(|schedule| schedule.app_id == app)
    }

    pub fn upsert(
        &mut self,
        app: AppId,
        enabled: bool,
        time: LocalTime,
        now: DateTime<FixedOffset>,
    ) {
        if let Some(schedule) = self
            .schedules
            .iter_mut()
            .find(|schedule| schedule.app_id == app)
        {
            schedule.enabled = enabled;
            schedule.time_local = time;
            schedule.effective_from = now;
        } else {
            self.schedules.push(Schedule {
                app_id: app,
                enabled,
                time_local: time,
                effective_from: now,
            });
        }
        self.revision = self.revision.saturating_add(1);
    }

    pub fn clear(&mut self, app: AppId, now: DateTime<FixedOffset>) {
        if let Some(schedule) = self
            .schedules
            .iter_mut()
            .find(|schedule| schedule.app_id == app)
        {
            schedule.enabled = false;
            schedule.effective_from = now;
        }
        self.revision = self.revision.saturating_add(1);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionResult {
    Launched,
    AlreadyRunning,
    Missed,
    Failed,
    IdentityUnverified,
    Blocked,
}

impl ExecutionResult {
    pub const fn consumes_occurrence(self) -> bool {
        !matches!(self, Self::Blocked)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Scheduled,
    Manual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptState {
    Launching,
    Launched,
    AlreadyRunning,
    Missed,
    Failed,
    IdentityUnverified,
    Blocked,
}

impl AttemptState {
    pub fn result(self) -> Option<ExecutionResult> {
        match self {
            Self::Launching => None,
            Self::Launched => Some(ExecutionResult::Launched),
            Self::AlreadyRunning => Some(ExecutionResult::AlreadyRunning),
            Self::Missed => Some(ExecutionResult::Missed),
            Self::Failed => Some(ExecutionResult::Failed),
            Self::IdentityUnverified => Some(ExecutionResult::IdentityUnverified),
            Self::Blocked => Some(ExecutionResult::Blocked),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppExecutionState {
    #[serde(default)]
    pub consumed_occurrence_dates: Vec<NaiveDate>,
    #[serde(default)]
    pub last_consumed_occurrence_date: Option<NaiveDate>,
    #[serde(default)]
    pub last_result: Option<ExecutionResult>,
    #[serde(default)]
    pub last_attempt_at: Option<DateTime<FixedOffset>>,
    #[serde(default)]
    pub last_successful_launch_at: Option<DateTime<FixedOffset>>,
    #[serde(default)]
    pub last_error_code: Option<String>,
}

impl AppExecutionState {
    pub fn is_consumed(&self, date: NaiveDate) -> bool {
        self.consumed_occurrence_dates.contains(&date)
    }

    pub fn consume(&mut self, date: NaiveDate) {
        if !self.is_consumed(date) {
            self.consumed_occurrence_dates.push(date);
        }
        self.consumed_occurrence_dates.sort_unstable();
        if self.consumed_occurrence_dates.len() > MAX_CONSUMED_DATES {
            let remove = self.consumed_occurrence_dates.len() - MAX_CONSUMED_DATES;
            self.consumed_occurrence_dates.drain(..remove);
        }
        self.last_consumed_occurrence_date = Some(date);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttemptRecord {
    pub attempt_id: String,
    pub app_id: AppId,
    #[serde(default)]
    pub occurrence_date: Option<NaiveDate>,
    #[serde(default)]
    pub scheduled_at: Option<DateTime<FixedOffset>>,
    pub trigger: Trigger,
    pub state: AttemptState,
    pub started_at: DateTime<FixedOffset>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub error_code: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExecutionStoreData {
    pub schema_version: u16,
    pub store_revision: u64,
    #[serde(default)]
    pub apps: BTreeMap<String, AppExecutionState>,
    #[serde(default)]
    pub recent: Vec<AttemptRecord>,
}

impl Default for ExecutionStoreData {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            store_revision: 0,
            apps: BTreeMap::new(),
            recent: Vec::new(),
        }
    }
}

impl ExecutionStoreData {
    pub fn migrate(mut self) -> Result<Self, ModelError> {
        self.schema_version = migrate_schema_version(self.schema_version)?;
        self.validate()?;
        Ok(self)
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        validate_schema_version(self.schema_version)?;
        for key in self.apps.keys() {
            AppId::parse(key)?;
        }
        Ok(())
    }

    pub fn app(&self, app: AppId) -> AppExecutionState {
        self.apps.get(app.as_str()).cloned().unwrap_or_default()
    }

    pub fn app_mut(&mut self, app: AppId) -> &mut AppExecutionState {
        self.apps.entry(app.as_str().to_owned()).or_default()
    }

    pub fn prune_recent(&mut self, now: DateTime<FixedOffset>) {
        let cutoff = now - TimeDelta::days(RECENT_RETENTION_DAYS);
        self.recent.retain(|record| record.started_at >= cutoff);
        if self.recent.len() > RECENT_LIMIT {
            let remove = self.recent.len() - RECENT_LIMIT;
            self.recent.drain(..remove);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    InstalledDisabled,
    Enabled,
    Paused,
    Updating,
    Uninstalling,
    Incompatible,
}

impl LifecycleState {
    pub const fn can_edit_config(self) -> bool {
        matches!(self, Self::Enabled | Self::Paused)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthFlag {
    AutostartUnavailable,
    WorkerRestartExhausted,
    SupervisorUnavailable,
    UpdateRecoveryRequired,
    DataCorrupt,
    IncompatibleData,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LifecycleFile {
    pub schema_version: u16,
    pub state: LifecycleState,
    pub lifecycle_epoch: u64,
    #[serde(default)]
    pub suppress_before: Option<DateTime<FixedOffset>>,
    #[serde(default)]
    pub pre_update_state: Option<LifecycleState>,
    #[serde(default)]
    pub update_transaction_id: Option<String>,
}

impl Default for LifecycleFile {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            state: LifecycleState::InstalledDisabled,
            lifecycle_epoch: 0,
            suppress_before: None,
            pre_update_state: None,
            update_transaction_id: None,
        }
    }
}

impl LifecycleFile {
    pub fn validate(&self) -> Result<(), ModelError> {
        validate_schema_version(self.schema_version)?;
        Ok(())
    }

    pub fn suppresses(&self, instant: DateTime<FixedOffset>) -> bool {
        self.suppress_before
            .is_some_and(|watermark| instant <= watermark)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityStatus {
    Verified,
    Unverified,
    NotInstalled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppSnapshot {
    pub app_id: AppId,
    pub display_name: String,
    pub installed: bool,
    pub running: bool,
    pub identity: IdentityStatus,
    pub identity_reason: Option<String>,
    pub schedule_enabled: bool,
    pub time_local: Option<LocalTime>,
    pub next_run_at: Option<DateTime<FixedOffset>>,
    pub pending_occurrence: Option<DateTime<FixedOffset>>,
    pub last_result: Option<ExecutionResult>,
    pub last_attempt_at: Option<DateTime<FixedOffset>>,
    pub last_error_code: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BackupPreview {
    pub modified_at: Option<DateTime<FixedOffset>>,
    pub summary: String,
    pub content: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecoverySnapshot {
    #[serde(default)]
    pub config_backup: Option<BackupPreview>,
    #[serde(default)]
    pub executions_backup: Option<BackupPreview>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Snapshot {
    pub plugin_id: String,
    pub state: LifecycleState,
    pub lifecycle_epoch: u64,
    pub health: Vec<HealthFlag>,
    #[serde(default)]
    pub diagnostics: Vec<String>,
    #[serde(default)]
    pub recovery: RecoverySnapshot,
    pub revision: u64,
    pub apps: Vec<AppSnapshot>,
    pub generated_at: DateTime<FixedOffset>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ModelError {
    #[error("invalid application id")]
    InvalidAppId,
    #[error("time must use 24-hour HH:mm")]
    InvalidTime,
    #[error("duplicate schedule for {0}")]
    DuplicateSchedule(AppId),
    #[error("unsupported schema version {0}")]
    UnsupportedSchema(u16),
    #[error("incompatible data schema version {0}")]
    IncompatibleSchema(u16),
}

fn validate_schema_version(version: u16) -> Result<(), ModelError> {
    if version > SCHEMA_VERSION {
        return Err(ModelError::IncompatibleSchema(version));
    }
    if version < SCHEMA_VERSION {
        return Err(ModelError::UnsupportedSchema(version));
    }
    Ok(())
}

fn migrate_schema_version(version: u16) -> Result<u16, ModelError> {
    if version > SCHEMA_VERSION {
        return Err(ModelError::IncompatibleSchema(version));
    }
    if version == SCHEMA_VERSION {
        return Ok(version);
    }
    match version {
        0 => Ok(1),
        other => Err(ModelError::UnsupportedSchema(other)),
    }
}

pub fn incompatible_schema_version(error: &ModelError) -> Option<u16> {
    match error {
        ModelError::IncompatibleSchema(version) => Some(*version),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_time_requires_canonical_24_hour_form() {
        assert_eq!(LocalTime::parse("23:05").unwrap().as_string(), "23:05");
        for invalid in ["24:00", "9:05", "23:5", "2305", "23:60", "aa:bb"] {
            assert!(LocalTime::parse(invalid).is_err(), "accepted {invalid}");
        }
    }

    #[test]
    fn consumed_dates_keep_only_the_latest_fourteen() {
        let mut state = AppExecutionState::default();
        let start = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        for offset in 0..20 {
            state.consume(start + TimeDelta::days(offset));
        }
        assert_eq!(state.consumed_occurrence_dates.len(), MAX_CONSUMED_DATES);
        assert_eq!(
            state.last_consumed_occurrence_date,
            Some(NaiveDate::from_ymd_opt(2026, 1, 20).unwrap())
        );
    }

    #[test]
    fn schedule_upsert_increments_revision_and_refreshes_effective_from() {
        let now = DateTime::parse_from_rfc3339("2026-12-13T18:00:00+08:00").unwrap();
        let later = now + TimeDelta::minutes(5);
        let mut config = ScheduleConfig::default();
        config.upsert(
            AppId::UuRemote,
            true,
            LocalTime::parse("23:00").unwrap(),
            now,
        );
        assert_eq!(config.revision, 1);
        config.upsert(
            AppId::UuRemote,
            true,
            LocalTime::parse("23:05").unwrap(),
            later,
        );
        assert_eq!(config.revision, 2);
        assert_eq!(config.schedules.len(), 1);
        assert_eq!(config.schedules[0].effective_from, later);
    }

    #[test]
    fn clear_increments_revision_even_when_no_schedule_exists() {
        let now = DateTime::parse_from_rfc3339("2026-12-13T18:00:00+08:00").unwrap();
        let mut config = ScheduleConfig::default();
        config.clear(AppId::UuRemote, now);
        assert_eq!(config.revision, 1);
        assert!(config.schedules.is_empty());
    }

    #[test]
    fn schema_versions_migrate_v0_and_reject_future_versions() {
        let config = ScheduleConfig {
            schema_version: SCHEMA_VERSION + 1,
            ..Default::default()
        };
        assert!(matches!(
            config.validate(),
            Err(ModelError::IncompatibleSchema(_))
        ));
        assert!(matches!(
            config.migrate(),
            Err(ModelError::IncompatibleSchema(_))
        ));
        let config = ScheduleConfig {
            schema_version: SCHEMA_VERSION - 1,
            ..Default::default()
        };
        assert!(matches!(
            config.validate(),
            Err(ModelError::UnsupportedSchema(_))
        ));
        assert_eq!(config.migrate().unwrap().schema_version, SCHEMA_VERSION);
    }
}
