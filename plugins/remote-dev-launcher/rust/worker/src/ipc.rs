use super::{Services, host_uninstalled};
use serde::Deserialize;
use serde_json::json;
use std::{
    ffi::OsString,
    path::PathBuf,
    time::{Duration, Instant},
};
use veyrix_plugin_ipc::{ExpectedPeer, IpcError, NamedPipeServer, PluginPipeName, TimeoutStage};
use veyrix_plugin_protocol::{ErrorCode, PROTOCOL_VERSION, ProtocolError, Request, Response};
use veyrix_remote_dev_core::{AppId, LifecycleState, LocalTime, PLUGIN_ID};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct App {
    app_id: AppId,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Schedule {
    app_id: AppId,
    enabled: bool,
    time_local: LocalTime,
}

pub(super) fn serve(args: &[OsString]) -> Result<(), String> {
    let [data, root, id, plugin, key, hex, image, host] = args else {
        return Err("host IPC arguments required".into());
    };
    let root = PathBuf::from(root);
    let host = PathBuf::from(host);
    if data != "--data-root"
        || id != "--ipc-plugin"
        || plugin != PLUGIN_ID
        || key != "--ipc-nonce"
        || image != "--host-image"
        || !root.is_absolute()
        || !host.is_absolute()
        || host_uninstalled(&root)
    {
        return Err("invalid host context".into());
    }
    let hex = hex
        .to_str()
        .filter(|x| x.len() == 32 && x.is_ascii())
        .ok_or("invalid nonce")?;
    let mut nonce = [0; 16];
    for (i, byte) in nonce.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| "invalid nonce")?;
    }
    let peer = ExpectedPeer::for_image(host).map_err(|e| e.to_string())?;
    let name = PluginPipeName::new(PLUGIN_ID, nonce).map_err(|e| e.to_string())?;
    let lock = super::gate("worker")?;
    let _guard = lock
        .acquire(Duration::from_secs(1))
        .map_err(|_| "worker already running")?;
    let mut recovered = false;
    loop {
        let server = NamedPipeServer::create(&name).map_err(|e| e.to_string())?;
        match server.accept_typed(&peer, Instant::now() + Duration::from_secs(60)) {
            Ok(_) => {}
            Err(IpcError::Timeout(TimeoutStage::Accept)) => return Ok(()),
            Err(IpcError::PeerMismatch(_)) => continue,
            Err(e) => return Err(e.to_string()),
        }
        while let Ok(req) = server.read_request(Instant::now() + Duration::from_secs(10)) {
            if host_uninstalled(&root) {
                return Ok(());
            }
            let response = respond(&root, &req, &mut recovered);
            if server.write_response(&response).is_err() {
                break;
            }
        }
    }
}

fn respond(root: &std::path::Path, r: &Request, recovered: &mut bool) -> Response {
    if let Err(e) = r.validate(PLUGIN_ID, chrono::Utc::now().timestamp_millis() as u64) {
        let code = match e {
            ProtocolError::DeadlineExceeded => ErrorCode::DeadlineExceeded,
            ProtocolError::PluginMismatch => ErrorCode::PluginMismatch,
            ProtocolError::UnsupportedVersion => ErrorCode::UnsupportedVersion,
            _ => ErrorCode::InvalidRequest,
        };
        return Response::error(r, code, e.to_string());
    }
    let invalid = || Response::error(r, ErrorCode::InvalidRequest, "invalid command payload");
    if r.command == "worker.health" && r.payload == json!({}) {
        return Response::ok(
            r,
            json!({"ready":true,"pluginId":PLUGIN_ID,"protocol":PROTOCOL_VERSION,"pid":std::process::id()}),
        );
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ForegroundRequest {
        state: LifecycleState,
        args: serde_json::Value,
    }
    let Ok(ctx) = serde_json::from_value::<ForegroundRequest>(r.payload.clone()) else {
        return invalid();
    };
    let persisted = match Services::persisted_lifecycle(root) {
        Ok(value) => value,
        Err(_) => return Response::error(r, ErrorCode::Unavailable, "lifecycle unavailable"),
    };
    let state = match &persisted {
        Some(file) if file.state != ctx.state => {
            return Response::error(r, ErrorCode::PermissionDenied, "lifecycle changed");
        }
        Some(file) => file.state,
        None if ctx.state == LifecycleState::Enabled => {
            return Response::error(r, ErrorCode::PermissionDenied, "lifecycle not established");
        }
        None => ctx.state,
    };
    let allowed = match state {
        LifecycleState::Enabled => true,
        LifecycleState::Paused => matches!(
            r.command.as_str(),
            "remotedev.snapshot" | "remotedev.schedule.set" | "remotedev.schedule.clear"
        ),
        LifecycleState::InstalledDisabled => r.command == "remotedev.snapshot",
        _ => false,
    };
    if !allowed {
        return Response::error(r, ErrorCode::PermissionDenied, "lifecycle blocked");
    }
    let Ok(s) = Services::new(root, Some(state)) else {
        return Response::error(r, ErrorCode::Unavailable, "storage unavailable");
    };
    let result = match r.command.as_str() {
        "remotedev.snapshot" if ctx.args == json!({}) => s.snapshot().map(|v| json!(v)),
        "remotedev.schedule.set" => {
            let Ok(args) = serde_json::from_value::<Schedule>(ctx.args) else {
                return invalid();
            };
            s.write_config(args.app_id, Some(args.time_local), args.enabled)
                .map(|_| json!({"ok":true}))
        }
        "remotedev.schedule.clear" | "remotedev.launch.now" => {
            let Ok(args) = serde_json::from_value::<App>(ctx.args) else {
                return invalid();
            };
            if r.command == "remotedev.launch.now" {
                if !*recovered {
                    s.scheduler().recover();
                    *recovered = true;
                }
                s.launch_now(args.app_id)
            } else {
                s.write_config(args.app_id, None, false)
                    .map(|_| json!({"ok":true}))
            }
        }
        _ => return Response::error(r, ErrorCode::UnknownCommand, "unknown launcher command"),
    };
    match result {
        Ok(value) => Response::ok(r, value),
        Err(e) => Response::error(r, ErrorCode::Unavailable, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_declared_app_ids_and_schedule_fields_are_accepted() {
        assert!(serde_json::from_value::<App>(json!({"appId":"t3-code","path":"other"})).is_err());
        assert!(serde_json::from_value::<App>(json!({"appId":"other"})).is_err());
        assert!(
            serde_json::from_value::<Schedule>(
                json!({"appId":"uu-remote","enabled":true,"timeLocal":"25:00"})
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<Schedule>(
                json!({"appId":"t3-code","enabled":true,"timeLocal":"23:00"})
            )
            .is_ok()
        );
    }
}
