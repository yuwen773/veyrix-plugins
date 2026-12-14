use serde_json::json;
use std::{
    fs,
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use veyrix_plugin_ipc::{ExpectedPeer, NamedPipeClient, PluginPipeName};
use veyrix_plugin_protocol::{ErrorCode, PROTOCOL_VERSION, Request, ResponseResult};

struct ChildGuard(Child);

impl Deref for ChildGuard {
    type Target = Child;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for ChildGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct TempRoot(PathBuf);

impl Deref for TempRoot {
    type Target = PathBuf;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn minute() -> i64 {
    (now_ms() / 60_000) as i64
}

fn request(id: &str, command: &str, payload: serde_json::Value) -> Request {
    Request {
        protocol: PROTOCOL_VERSION,
        request_id: id.into(),
        plugin_id: "official.traffic-monitor".into(),
        command: command.into(),
        deadline_unix_ms: now_ms() + 5_000,
        payload,
    }
}

fn connect(name: &PluginPipeName, worker_pid: u32) -> NamedPipeClient {
    let expected = ExpectedPeer::new(
        worker_pid,
        PathBuf::from(env!("CARGO_BIN_EXE_veyrix-traffic-worker")),
    )
    .unwrap();
    NamedPipeClient::connect_verified(name, &expected, Instant::now() + Duration::from_secs(8))
        .unwrap()
}

fn exchange(client: &NamedPipeClient, request: &Request) -> veyrix_plugin_protocol::Response {
    client.write_request(request).unwrap();
    client
        .read_response_for(request, Instant::now() + Duration::from_secs(8))
        .unwrap()
}

fn wait_for_exit(child: &mut std::process::Child) {
    for _ in 0..100 {
        if child.try_wait().unwrap().is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.kill().unwrap();
    let _ = child.wait();
}

fn wait_for_state(name: &PluginPipeName, worker_pid: u32) -> NamedPipeClient {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        match NamedPipeClient::connect_verified(
            name,
            &ExpectedPeer::new(
                worker_pid,
                PathBuf::from(env!("CARGO_BIN_EXE_veyrix-traffic-worker")),
            )
            .unwrap(),
            Instant::now() + Duration::from_millis(250),
        ) {
            Ok(client) => return client,
            Err(_) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => panic!("traffic Worker did not start: {error}"),
        }
    }
}

#[test]
fn named_pipe_worker_serves_queries_and_survives_host_reconnect() {
    let root = temp_root();
    fs::create_dir_all(&root.0).unwrap();
    let nonce = [17u8; 16];
    let nonce_hex = nonce
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let host_image = std::env::current_exe().unwrap();
    let mut child = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_veyrix-traffic-worker"))
            .arg("--data-root")
            .arg(&root.0)
            .arg("--no-legacy-migration")
            .arg("--session-name")
            .arg("VeyrixPluginWorkerTestSessionThatDoesNotExist")
            .arg("--ipc-plugin")
            .arg("official.traffic-monitor")
            .arg("--ipc-nonce")
            .arg(nonce_hex)
            .arg("--host-image")
            .arg(host_image)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let name = PluginPipeName::new("official.traffic-monitor", nonce).unwrap();

    let client = wait_for_state(&name, child.id());
    let health = exchange(&client, &request("health", "worker.health", json!({})));
    match health.result {
        ResponseResult::Ok(body) => {
            assert_eq!(body["ready"], true);
            assert_eq!(body["pluginId"], "official.traffic-monitor");
            assert_eq!(body["protocol"], PROTOCOL_VERSION);
            assert_eq!(body["pid"], child.id());
            assert_eq!(body["state"], "waiting_for_session");
        }
        ResponseResult::Err(error) => panic!("unexpected Worker health error: {error:?}"),
    }

    let response = exchange(
        &client,
        &request("snapshot-1", "traffic.snapshot", json!({})),
    );
    match response.result {
        ResponseResult::Ok(body) => {
            assert_eq!(body["state"], "waiting_for_session");
            assert_eq!(body["partial"], false);
            assert_eq!(body["recent"], json!([]));
        }
        ResponseResult::Err(error) => panic!("unexpected Worker error: {error:?}"),
    }

    let paused = exchange(&client, &request("pause", "traffic.pause", json!({})));
    assert!(matches!(
        paused.result,
        ResponseResult::Ok(body) if body["state"] == "paused"
    ));

    let report = exchange(
        &client,
        &request(
            "report",
            "traffic.report",
            json!({"start": minute() - 5, "end": minute()}),
        ),
    );
    assert!(matches!(
        report.result,
        ResponseResult::Ok(body)
            if body["apps"] == json!([])
                && body["partial"] == false
                && body["recent"] == json!([])
    ));

    let configured = exchange(
        &client,
        &request(
            "configure",
            "traffic.configure",
            json!({"threshold": 512, "clear": false}),
        ),
    );
    assert!(matches!(
        configured.result,
        ResponseResult::Ok(body) if body["configured"] == true
    ));

    let mut mismatch = request("mismatch", "traffic.snapshot", json!({}));
    mismatch.plugin_id = "official.other-plugin".into();
    let mismatch = exchange(&client, &mismatch);
    assert!(matches!(
        mismatch.result,
        ResponseResult::Err(error) if error.code == ErrorCode::PluginMismatch
    ));

    let unknown = exchange(&client, &request("unknown", "traffic.unknown", json!({})));
    assert!(matches!(
        unknown.result,
        ResponseResult::Err(error) if error.code == ErrorCode::UnknownCommand
    ));
    drop(client);

    let client = connect(&name, child.id());
    let resumed = exchange(&client, &request("resume", "traffic.resume", json!({})));
    assert!(matches!(
        resumed.result,
        ResponseResult::Ok(body) if body["state"] == "waiting_for_session"
    ));
    drop(client);

    child.kill().unwrap();
    wait_for_exit(&mut child);
}

#[test]
#[ignore = "requires the installed read-only VeyrixLabTrafficLive ETW session"]
fn real_collector_session_is_observable_without_desktop() {
    let root = temp_root();
    fs::create_dir_all(&root.0).unwrap();
    let nonce = [18u8; 16];
    let nonce_hex = nonce
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let host_image = std::env::current_exe().unwrap();
    let mut child = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_veyrix-traffic-worker"))
            .arg("--data-root")
            .arg(&root.0)
            .arg("--no-legacy-migration")
            .arg("--session-name")
            .arg("VeyrixLabTrafficLive")
            .arg("--ipc-plugin")
            .arg("official.traffic-monitor")
            .arg("--ipc-nonce")
            .arg(nonce_hex)
            .arg("--host-image")
            .arg(host_image)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let name = PluginPipeName::new("official.traffic-monitor", nonce).unwrap();
    let client = wait_for_state(&name, child.id());

    std::thread::sleep(Duration::from_secs(3));
    let response = exchange(
        &client,
        &request("real-session", "traffic.snapshot", json!({})),
    );
    match response.result {
        ResponseResult::Ok(body) => {
            assert_eq!(body["state"], "running");
            assert_eq!(body["session_running"], true);
            assert!(body["baseline_generation"].as_u64().unwrap_or_default() >= 1);
        }
        ResponseResult::Err(error) => panic!("unexpected Worker error: {error:?}"),
    }

    child.kill().unwrap();
    wait_for_exit(&mut child);
}

fn temp_root() -> TempRoot {
    TempRoot(Path::new(&std::env::temp_dir()).join(format!(
        "veyrix-traffic-worker-ipc-{}-{}",
        std::process::id(),
        now_ms()
    )))
}
