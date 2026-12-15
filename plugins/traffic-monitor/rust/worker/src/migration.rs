use crate::{Result, WorkerConfig, WorkerError};
use rusqlite::{Connection, MAIN_DB, OpenFlags};
use std::{
    fs,
    path::{Path, PathBuf},
};

const MIGRATION_TEMP_NAME: &str = "tun.sqlite3.migrating";
const MIGRATION_INPUT_NAME: &str = ".legacy-input";

pub fn default_legacy_database() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("VEYRIX_TRAFFIC_LEGACY_DATABASE") {
        return Some(PathBuf::from(path));
    }
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)?;
    ["com.yuwen773.veyrix.live-lab", "com.yuwen773.veyrix.live"]
        .into_iter()
        .map(|identifier| local.join(identifier).join("traffic").join("tun.sqlite3"))
        .find(|path| path.is_file())
}

pub fn migrate_legacy_database(source: Option<&Path>, config: &WorkerConfig) -> Result<bool> {
    let Some(source) = source else {
        return Ok(false);
    };
    let target = config.database_path();
    if !source.is_file() || target.is_file() {
        return Ok(false);
    }
    if same_path_ignore_ascii_case(source, &target) {
        return Err(WorkerError::Storage(
            "legacy traffic database and active plugin database are the same file".into(),
        ));
    }
    let directory = config.data_directory();
    fs::create_dir_all(&directory).map_err(|error| WorkerError::Io(error.to_string()))?;
    let temporary = directory.join(MIGRATION_TEMP_NAME);
    let staging = directory.join(MIGRATION_INPUT_NAME);
    if temporary.exists() {
        fs::remove_file(&temporary).map_err(|error| WorkerError::Io(error.to_string()))?;
    }
    remove_staging(&staging)?;

    let result = (|| {
        fs::create_dir_all(&staging).map_err(|error| WorkerError::Io(error.to_string()))?;
        let staged_source = staging.join("tun.sqlite3");
        copy_database_family(source, &staged_source)?;
        let source_database = Connection::open_with_flags(
            &staged_source,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|error| WorkerError::Storage(format!("legacy database open failed: {error}")))?;
        validate_history_database(&source_database).map_err(|error| {
            WorkerError::Storage(format!("legacy database is invalid: {error}"))
        })?;
        source_database
            .backup(MAIN_DB, &temporary, None)
            .map_err(|error| {
                WorkerError::Storage(format!("legacy database backup failed: {error}"))
            })?;
        let migrated = Connection::open_with_flags(
            &temporary,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|error| WorkerError::Storage(format!("migration copy open failed: {error}")))?;
        validate_history_database(&migrated)
            .map_err(|error| WorkerError::Storage(format!("migration copy is invalid: {error}")))?;
        drop(migrated);
        drop(source_database);
        fs::remove_dir_all(&staging).map_err(|error| WorkerError::Io(error.to_string()))?;
        fs::rename(&temporary, &target)
            .map_err(|error| WorkerError::Io(format!("migration commit failed: {error}")))?;
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&target)
            .and_then(|file| file.sync_all())
            .map_err(|error| WorkerError::Io(format!("migration sync failed: {error}")))?;
        Ok(true)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
        let _ = fs::remove_file(&target);
        let _ = fs::remove_file(sidecar(&target, "-wal"));
        let _ = fs::remove_file(sidecar(&target, "-shm"));
        let _ = remove_staging(&staging);
    }
    result
}

fn copy_database_family(source: &Path, destination: &Path) -> Result<()> {
    let parent = destination
        .parent()
        .ok_or_else(|| WorkerError::Io("migration destination has no parent".into()))?;
    fs::create_dir_all(parent).map_err(|error| WorkerError::Io(error.to_string()))?;
    fs::copy(source, destination)
        .map_err(|error| WorkerError::Io(format!("legacy database copy failed: {error}")))?;
    for suffix in ["-wal", "-shm"] {
        let from = sidecar(source, suffix);
        if from.is_file() {
            fs::copy(&from, sidecar(destination, suffix)).map_err(|error| {
                WorkerError::Io(format!("legacy database copy failed: {error}"))
            })?;
        }
    }
    Ok(())
}

fn remove_staging(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(WorkerError::Io(format!(
            "migration staging cleanup failed: {error}"
        ))),
    }
}

fn sidecar(database: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", database.display()))
}

fn validate_history_database(database: &Connection) -> rusqlite::Result<()> {
    let integrity: String = database.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if integrity != "ok" {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let tables: i64 = database.query_row(
        "SELECT count(*) FROM sqlite_master
         WHERE type='table' AND name IN ('usage','alerts','prefs')",
        [],
        |row| row.get(0),
    )?;
    if tables != 3 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

fn same_path_ignore_ascii_case(left: &Path, right: &Path) -> bool {
    left.to_str()
        .zip(right.to_str())
        .is_some_and(|(left, right)| left.eq_ignore_ascii_case(right))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Bytes;
    use sha2::{Digest, Sha256};
    use std::{
        collections::HashMap,
        time::{Duration, SystemTime},
    };
    use veyrix_traffic_core::history::HistorySink;

    struct TempRoot(PathBuf);

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_root() -> TempRoot {
        let path = std::env::temp_dir().join(format!(
            "veyrix-traffic-migration-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        TempRoot(path)
    }

    fn cache_temp_root() -> TempRoot {
        if let Some(cache) = std::env::var_os("VEYRIX_PLUGIN_TEST_CACHE")
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
        {
            let path = cache.join(format!(
                "traffic-migration-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&path).unwrap();
            TempRoot(path)
        } else {
            temp_root()
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    struct FileSnapshot {
        sha256: String,
        length: u64,
        created: Option<SystemTime>,
        modified: Option<SystemTime>,
        readonly: bool,
    }

    fn database_family(path: &Path) -> Vec<(PathBuf, FileSnapshot)> {
        ["", "-wal", "-shm"]
            .into_iter()
            .map(|suffix| PathBuf::from(format!("{}{suffix}", path.display())))
            .filter(|candidate| candidate.is_file())
            .map(|candidate| {
                let metadata = fs::metadata(&candidate).unwrap();
                let bytes = fs::read(&candidate).unwrap();
                let sha256 = Sha256::digest(&bytes)
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                let snapshot = FileSnapshot {
                    sha256,
                    length: metadata.len(),
                    created: metadata.created().ok(),
                    modified: metadata.modified().ok(),
                    readonly: metadata.permissions().readonly(),
                };
                (candidate, snapshot)
            })
            .collect()
    }

    fn copy_database_family(source: &Path, destination: &Path) {
        fs::create_dir_all(destination).unwrap();
        for suffix in ["", "-wal", "-shm"] {
            let from = PathBuf::from(format!("{}{suffix}", source.display()));
            if from.is_file() {
                let to = destination.join(format!("tun.sqlite3{suffix}"));
                fs::copy(&from, &to).unwrap();
            }
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    struct DatabaseDigest {
        integrity: String,
        usage: String,
        alerts: String,
        prefs: String,
        usage_rows: i64,
        alert_rows: i64,
        pref_rows: i64,
    }

    fn open_read_only(path: &Path) -> Connection {
        Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap()
    }

    fn table_digest(database: &Connection, sql: &str) -> String {
        let mut statement = database.prepare(sql).unwrap();
        let mut rows = statement.query([]).unwrap();
        let mut digest = Sha256::new();
        while let Some(row) = rows.next().unwrap() {
            let value: String = row.get(0).unwrap();
            digest.update(value.as_bytes());
            digest.update([0xff]);
        }
        digest
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn row_count(database: &Connection, table: &str) -> i64 {
        database
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
    }

    fn database_digest(path: &Path) -> DatabaseDigest {
        let database = open_read_only(path);
        let integrity = database
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        DatabaseDigest {
            integrity,
            usage: table_digest(
                &database,
                "SELECT quote(minute)||'|'||quote(name)||'|'||quote(up)||'|'||quote(down)
                 FROM usage ORDER BY minute,name",
            ),
            alerts: table_digest(
                &database,
                "SELECT quote(minute)||'|'||quote(name)||'|'||quote(amount)||'|'||quote(threshold)
                 FROM alerts ORDER BY minute,name",
            ),
            prefs: table_digest(
                &database,
                "SELECT quote(id)||'|'||quote(threshold) FROM prefs ORDER BY id",
            ),
            usage_rows: row_count(&database, "usage"),
            alert_rows: row_count(&database, "alerts"),
            pref_rows: row_count(&database, "prefs"),
        }
    }

    fn synthetic_wal_reference(root: &Path) -> (PathBuf, Connection) {
        // CI fallback: retain an active WAL connection so sidecar files and
        // uncheckpointed committed rows are copied exactly like the live-lab DB.
        let path = root.join("synthetic-live-lab").join("tun.sqlite3");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let database = Connection::open(&path).unwrap();
        database.pragma_update(None, "journal_mode", "WAL").unwrap();
        veyrix_traffic_core::history::init(&database).unwrap();
        database
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        database
            .pragma_update(None, "wal_autocheckpoint", 0)
            .unwrap();
        database
            .execute(
                "INSERT INTO usage(minute,name,up,down) VALUES(123,'wal-browser.exe',17,31)",
                [],
            )
            .unwrap();
        database
            .execute(
                "INSERT INTO alerts(minute,name,amount,threshold) VALUES(123,'wal-browser.exe',48,1)",
                [],
            )
            .unwrap();
        database
            .execute("UPDATE prefs SET threshold=7 WHERE id=1", [])
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while (!PathBuf::from(format!("{}-wal", path.display())).is_file()
            || !PathBuf::from(format!("{}-shm", path.display())).is_file())
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(PathBuf::from(format!("{}-wal", path.display())).is_file());
        assert!(PathBuf::from(format!("{}-shm", path.display())).is_file());
        (path, database)
    }

    fn assert_no_active_target(config: &WorkerConfig) {
        let target = config.database_path();
        assert!(!target.exists());
        assert!(!PathBuf::from(format!("{}-wal", target.display())).exists());
        assert!(!PathBuf::from(format!("{}-shm", target.display())).exists());
        assert!(!config.data_directory().join(MIGRATION_INPUT_NAME).exists());
        assert!(!config.data_directory().join(MIGRATION_TEMP_NAME).exists());
    }

    #[test]
    fn copied_live_wal_database_migrates_without_touching_source() {
        let cache = cache_temp_root();
        let (source, _synthetic_connection) = if let Some(source) =
            default_legacy_database().filter(|path| path.is_file())
        {
            (source, None)
        } else {
            let (source, connection) = synthetic_wal_reference(&cache.0);
            eprintln!("live-lab database unavailable; using equivalent uncheckpointed WAL fixture");
            (source, Some(connection))
        };
        let source_before = database_family(&source);
        assert!(
            source_before
                .iter()
                .any(|(path, _)| path.ends_with("tun.sqlite3-wal"))
        );
        assert!(
            source_before
                .iter()
                .any(|(path, _)| path.ends_with("tun.sqlite3-shm"))
        );

        let isolated = cache.0.join("isolated");
        copy_database_family(&source, &isolated);
        let copied = isolated.join("tun.sqlite3");
        let copied_before = database_family(&copied);
        let expected_input = cache.0.join("expected-input");
        copy_database_family(&copied, &expected_input);
        let expected = database_digest(&expected_input.join("tun.sqlite3"));
        let base_only_input = cache.0.join("base-only-input");
        fs::create_dir_all(&base_only_input).unwrap();
        fs::copy(&copied, base_only_input.join("tun.sqlite3")).unwrap();
        let base_only = database_digest(&base_only_input.join("tun.sqlite3"));
        assert_ne!(
            expected, base_only,
            "fixture must contain committed rows or changes stored only in WAL"
        );
        let config = WorkerConfig::with_default_session(cache.0.join("plugin-data"));

        assert!(migrate_legacy_database(Some(&copied), &config).unwrap());

        assert_eq!(database_family(&source), source_before);
        assert_eq!(database_family(&copied), copied_before);
        assert!(!config.data_directory().join(MIGRATION_INPUT_NAME).exists());
        assert!(!config.data_directory().join(MIGRATION_TEMP_NAME).exists());
        let actual = database_digest(&config.database_path());
        assert_eq!(actual, expected);
        assert_eq!(actual.integrity, "ok");
        assert!(actual.usage_rows > 0);
        assert!(actual.pref_rows > 0);
    }

    #[test]
    fn online_backup_preserves_history_and_never_edits_the_source() {
        let root = temp_root();
        let legacy = root.0.join("live-lab").join("traffic");
        fs::create_dir_all(&legacy).unwrap();
        let source = legacy.join("tun.sqlite3");
        let mut history = HistorySink::open(&source).unwrap();
        history
            .write(
                100,
                &HashMap::from([("browser.exe".into(), Bytes { up: 11, down: 29 })]),
            )
            .unwrap();
        drop(history);
        let source_len = fs::metadata(&source).unwrap().len();
        let config = WorkerConfig::with_default_session(root.0.join("plugin-data"));

        assert!(migrate_legacy_database(Some(&source), &config).unwrap());
        assert_eq!(fs::metadata(&source).unwrap().len(), source_len);
        let migrated = HistorySink::open(config.database_path()).unwrap();
        let report = migrated.report(100, 100).unwrap();
        assert_eq!(report["apps"][0]["name"], "browser.exe");
        assert_eq!(report["apps"][0]["down"], 29);
        drop(migrated);

        assert!(!migrate_legacy_database(Some(&source), &config).unwrap());
    }

    #[test]
    fn invalid_legacy_database_leaves_no_active_copy() {
        let root = temp_root();
        let source = root.0.join("legacy.sqlite3");
        fs::write(&source, b"not sqlite").unwrap();
        let config = WorkerConfig::with_default_session(root.0.join("plugin-data"));

        assert!(migrate_legacy_database(Some(&source), &config).is_err());
        assert_no_active_target(&config);
    }
}
