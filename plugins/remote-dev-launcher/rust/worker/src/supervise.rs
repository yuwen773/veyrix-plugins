use super::{Services, host_uninstalled};
use serde::Deserialize;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use veyrix_remote_dev_core::{LifecycleState, PLUGIN_ID, worker_loop};

/// The host supervisor refreshes this lease every few seconds. A Worker that
/// cannot observe a fresh lease must stop, so a crashed supervisor never leaves
/// a scheduling process behind. The lease is considered stale after 15 seconds;
/// combined with the scheduler's 15-second maximum poll interval, a Worker
/// exits within 30 seconds of the supervisor disappearing.
const HEARTBEAT_SCHEMA: u16 = 1;
const HEARTBEAT_STALE: Duration = Duration::from_secs(15);
const HEARTBEAT_SKEW: Duration = Duration::from_secs(5);
const MAX_HEARTBEAT_BYTES: u64 = 4096;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SupervisorHeartbeat {
    schema: u16,
    supervisor_pid: u32,
    updated_at_unix_ms: u64,
}

/// `--supervise` runs the scheduling loop instead of serving one-shot RPCs.
/// The host starts it only after writing `state/lifecycle.json`, and it exits
/// as soon as the lifecycle leaves `enabled` or the supervisor lease goes stale.
pub(super) fn serve(args: &[OsString]) -> Result<(), String> {
    let [data, root, id, plugin, image, host, lease, heartbeat] = args else {
        return Err("supervisor arguments required".into());
    };
    let root = PathBuf::from(root);
    let host = PathBuf::from(host);
    let heartbeat = PathBuf::from(heartbeat);
    if data != "--data-root"
        || id != "--ipc-plugin"
        || plugin != PLUGIN_ID
        || image != "--host-image"
        || lease != "--heartbeat"
        || !root.is_absolute()
        || !host.is_absolute()
        || !heartbeat.is_absolute()
        || host_uninstalled(&root)
    {
        return Err("invalid supervisor context".into());
    }
    match Services::persisted_lifecycle(&root) {
        Ok(Some(file)) if file.state == LifecycleState::Enabled => {}
        Ok(_) => return Ok(()),
        Err(error) => return Err(error),
    }
    let services = Services::new(&root, None)?;
    let stop_root = root.clone();
    let stop_heartbeat = heartbeat.clone();
    worker_loop(services.scheduler(), move || {
        !heartbeat_fresh(&stop_heartbeat) || !lifecycle_enabled(&stop_root)
    });
    Ok(())
}

fn lifecycle_enabled(root: &Path) -> bool {
    matches!(
        Services::persisted_lifecycle(root),
        Ok(Some(file)) if file.state == LifecycleState::Enabled
    )
}

/// True only when at least one lease exists and none of the existing leases is
/// fresh. No lease at all means this profile never had a supervisor.
pub(super) fn leases_stale(directory: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return false;
    };
    let mut saw_lease = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with("supervisor-heartbeat") || !name.ends_with(".json") {
            continue;
        }
        saw_lease = true;
        if heartbeat_fresh(&entry.path()) {
            return false;
        }
    }
    saw_lease
}

pub(super) fn heartbeat_fresh(path: &Path) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.is_file() || metadata.len() > MAX_HEARTBEAT_BYTES {
        return false;
    }
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<SupervisorHeartbeat>(&bytes) else {
        return false;
    };
    if value.schema != HEARTBEAT_SCHEMA || value.supervisor_pid == 0 {
        return false;
    }
    let now = now_unix_ms();
    value.updated_at_unix_ms <= now.saturating_add(HEARTBEAT_SKEW.as_millis() as u64)
        && now.saturating_sub(value.updated_at_unix_ms) <= HEARTBEAT_STALE.as_millis() as u64
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn scaffold(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "veyrix-supervise-{name}-{}-{}.json",
            std::process::id(),
            now_unix_ms()
        ))
    }

    fn write(path: &Path, body: &str) {
        let mut file = std::fs::File::create(path).unwrap();
        file.write_all(body.as_bytes()).unwrap();
    }

    #[test]
    fn a_fresh_lease_keeps_the_worker_running() {
        let path = scaffold("fresh");
        write(
            &path,
            &format!(
                r#"{{"schema":1,"supervisorPid":42,"updatedAtUnixMs":{}}}"#,
                now_unix_ms()
            ),
        );
        assert!(heartbeat_fresh(&path));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn stale_missing_or_malformed_leases_stop_the_worker() {
        let missing = scaffold("missing");
        assert!(!heartbeat_fresh(&missing));

        let stale = scaffold("stale");
        write(
            &stale,
            r#"{"schema":1,"supervisorPid":42,"updatedAtUnixMs":1}"#,
        );
        assert!(!heartbeat_fresh(&stale));

        let future = scaffold("future");
        write(
            &future,
            &format!(
                r#"{{"schema":1,"supervisorPid":42,"updatedAtUnixMs":{}}}"#,
                now_unix_ms().saturating_add(60_000)
            ),
        );
        assert!(!heartbeat_fresh(&future));

        let malformed = scaffold("malformed");
        write(
            &malformed,
            r#"{"schema":2,"supervisorPid":42,"updatedAtUnixMs":0}"#,
        );
        assert!(!heartbeat_fresh(&malformed));

        for path in [stale, future, malformed] {
            let _ = std::fs::remove_file(path);
        }
    }

    #[test]
    fn lease_scanning_ignores_plugins_that_never_had_a_supervisor() {
        let directory = std::env::temp_dir().join(format!(
            "veyrix-leases-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        assert!(!leases_stale(&directory));

        write(
            &directory.join("supervisor-heartbeat-old-1.json"),
            r#"{"schema":1,"supervisorPid":42,"updatedAtUnixMs":1}"#,
        );
        assert!(leases_stale(&directory));

        write(
            &directory.join("supervisor-heartbeat-new-2.json"),
            &format!(
                r#"{{"schema":1,"supervisorPid":42,"updatedAtUnixMs":{}}}"#,
                now_unix_ms()
            ),
        );
        assert!(!leases_stale(&directory));
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn supervisor_arguments_are_exact_and_absolute() {
        let ok = vec![
            OsString::from("--data-root"),
            OsString::from(r"C:\data"),
            OsString::from("--ipc-plugin"),
            OsString::from(PLUGIN_ID),
            OsString::from("--host-image"),
            OsString::from(r"C:\veyrix.exe"),
            OsString::from("--heartbeat"),
            OsString::from(r"C:\data\heartbeat.json"),
        ];
        // A relative or reordered context is rejected before any file access.
        let mut bad = ok.clone();
        bad[1] = OsString::from("relative");
        assert!(serve(&bad).is_err());
        let mut reordered = ok;
        reordered[4] = OsString::from("--wrong");
        assert!(serve(&reordered).is_err());
    }
}
