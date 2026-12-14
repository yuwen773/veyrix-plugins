use crate::model::{AppId, ExecutionResult, Trigger};
use chrono::{DateTime, FixedOffset, Local, NaiveDate, TimeDelta};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};
use thiserror::Error;

const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
const MAX_DIRECTORY_BYTES: u64 = 35 * 1024 * 1024;
const RETENTION_DAYS: i64 = 7;

#[derive(Debug, Error)]
pub enum LogError {
    #[error("log I/O failed: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Clone, Debug)]
pub struct LogEntry<'a> {
    pub at: DateTime<FixedOffset>,
    pub app: AppId,
    pub occurrence_date: Option<NaiveDate>,
    pub scheduled_at: Option<DateTime<FixedOffset>>,
    pub trigger: Trigger,
    pub result: ExecutionResult,
    pub error_code: Option<&'a str>,
    pub duration_ms: u128,
}

#[derive(Clone, Debug)]
pub struct SafeLogger {
    directory: PathBuf,
}

impl SafeLogger {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }

    pub fn log(&self, entry: &LogEntry<'_>) -> Result<(), LogError> {
        fs::create_dir_all(&self.directory)?;
        let path = self.next_path(entry.at.date_naive())?;
        let line = format!(
            "{} app={} occurrence={} scheduled={} trigger={:?} result={:?} error={} duration_ms={}\n",
            entry.at.to_rfc3339(),
            entry.app,
            entry
                .occurrence_date
                .map(|value| value.to_string())
                .unwrap_or_else(|| "-".to_owned()),
            entry
                .scheduled_at
                .map(|value| value.to_rfc3339())
                .unwrap_or_else(|| "-".to_owned()),
            entry.trigger,
            entry.result,
            entry.error_code.unwrap_or("-"),
            entry.duration_ms,
        );
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        file.write_all(redact(&line).as_bytes())?;
        self.cleanup(entry.at)?;
        Ok(())
    }

    fn next_path(&self, date: NaiveDate) -> Result<PathBuf, LogError> {
        let base = self
            .directory
            .join(format!("launcher-{}.log", date.format("%Y%m%d")));
        if !base.exists() || fs::metadata(&base)?.len() < MAX_FILE_BYTES {
            return Ok(base);
        }
        for index in 1..=99 {
            let candidate = self
                .directory
                .join(format!("launcher-{}-{index:02}.log", date.format("%Y%m%d")));
            if !candidate.exists() || fs::metadata(&candidate)?.len() < MAX_FILE_BYTES {
                return Ok(candidate);
            }
        }
        Ok(base)
    }

    fn cleanup(&self, now: DateTime<FixedOffset>) -> Result<(), LogError> {
        let cutoff = now - TimeDelta::days(RETENTION_DAYS);
        let mut files = Vec::new();
        for entry in fs::read_dir(&self.directory)? {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && entry.file_name().to_string_lossy().starts_with("launcher-")
                && entry.file_name().to_string_lossy().ends_with(".log")
            {
                files.push((entry.path(), entry.metadata()?.len()));
            }
        }
        files.sort_by_key(|(path, _)| {
            fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .ok()
        });
        let mut total = files.iter().map(|(_, size)| *size).sum::<u64>();
        for (path, size) in files {
            let old = fs::metadata(&path)
                .and_then(|metadata| metadata.modified())
                .ok()
                .is_some_and(|modified| DateTime::<Local>::from(modified).fixed_offset() < cutoff);
            if old || total > MAX_DIRECTORY_BYTES {
                fs::remove_file(&path)?;
                total = total.saturating_sub(size);
            }
        }
        Ok(())
    }
}

pub fn redact(value: &str) -> String {
    let mut output = value.to_owned();
    for (key, replacement) in [
        ("USERPROFILE", "%USERPROFILE%"),
        ("LOCALAPPDATA", "%LOCALAPPDATA%"),
        ("APPDATA", "%APPDATA%"),
    ] {
        if let Ok(prefix) = std::env::var(key) {
            output = output.replace(&prefix, replacement);
        }
    }
    output
}

pub fn directory_size(path: &Path) -> u64 {
    fs::read_dir(path)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| entry.metadata().ok())
                .filter(|metadata| metadata.is_file())
                .map(|metadata| metadata.len())
                .sum()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_replaces_user_directories() {
        let home = std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\Users\\test".into());
        let line = format!(r"{home}\AppData\Local\Programs\t3code\T3 Code (Beta).exe");
        let redacted = redact(&line);
        assert!(!redacted.contains(&home));
        assert!(redacted.contains("%USERPROFILE%"));
    }

    #[test]
    fn logger_writes_only_allowlisted_fields() {
        let directory =
            std::env::temp_dir().join(format!("veyrix-remote-dev-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        let logger = SafeLogger::new(&directory);
        let now = DateTime::parse_from_rfc3339("2026-12-13T23:00:00+08:00").unwrap();
        logger
            .log(&LogEntry {
                at: now,
                app: AppId::UuRemote,
                occurrence_date: Some(NaiveDate::from_ymd_opt(2026, 12, 13).unwrap()),
                scheduled_at: Some(now),
                trigger: Trigger::Scheduled,
                result: ExecutionResult::Launched,
                error_code: None,
                duration_ms: 42,
            })
            .unwrap();
        let file = fs::read_dir(&directory)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let text = fs::read_to_string(file).unwrap();
        assert!(text.contains("app=uu-remote"));
        assert!(!text.contains("T3 Code"));
        fs::remove_dir_all(directory).unwrap();
    }
}
