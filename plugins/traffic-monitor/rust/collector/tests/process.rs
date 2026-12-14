use std::{
    ffi::OsString,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

#[test]
fn status_queries_only_the_configured_collector_service() {
    let service = format!(
        "VeyrixTrafficCollectorTest{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let state_root = std::env::temp_dir().join(&service);
    let output = Command::new(env!("CARGO_BIN_EXE_veyrix-traffic-collector"))
        .args([
            OsString::from("status"),
            OsString::from("--service-name"),
            OsString::from(&service),
            OsString::from("--session-name"),
            OsString::from(format!("{service}Live")),
            OsString::from("--state-dir"),
            state_root.into_os_string(),
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "status failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let snapshot: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(snapshot["installed"], false);
    assert_eq!(snapshot["service"], service);
    assert_eq!(snapshot["state"], "not_installed");
}
