use crate::{Result, TrafficWorkerController, WorkerError};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use veyrix_plugin_ipc::{ExpectedPeer, IpcError, NamedPipeServer, PluginPipeName, TimeoutStage};
use veyrix_plugin_protocol::{ErrorCode, PROTOCOL_VERSION, ProtocolError, Request, Response};

const ACCEPT_POLL: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(60);
const REJECT_RETRY_DELAY: Duration = Duration::from_millis(200);

pub fn serve_ipc(
    controller: &TrafficWorkerController,
    plugin_id: &str,
    nonce: [u8; 16],
    host_image: PathBuf,
) -> Result<()> {
    let name = PluginPipeName::new(plugin_id, nonce)
        .map_err(|error| WorkerError::Control(error.to_string()))?;
    let expected = ExpectedPeer::for_image(host_image)
        .map_err(|error| WorkerError::Control(error.to_string()))?;

    loop {
        let server = NamedPipeServer::create(&name)
            .map_err(|error| WorkerError::Control(error.to_string()))?;
        match server.accept_typed(&expected, Instant::now() + ACCEPT_POLL) {
            Ok(_) => {}
            Err(IpcError::Timeout(TimeoutStage::Accept)) => continue,
            Err(IpcError::PeerMismatch(_)) => {
                drop(server);
                thread::sleep(REJECT_RETRY_DELAY);
                continue;
            }
            Err(error) => {
                return Err(WorkerError::Control(format!(
                    "plugin Named Pipe accept failed: {error}"
                )));
            }
        }

        loop {
            let request = match server.read_request(Instant::now() + READ_TIMEOUT) {
                Ok(request) => request,
                Err(IpcError::Timeout(TimeoutStage::Read) | IpcError::Disconnected) => break,
                Err(error) => {
                    return Err(WorkerError::Control(format!(
                        "plugin Named Pipe read failed: {error}"
                    )));
                }
            };
            let response = handle_request(controller, plugin_id, &request);
            server.write_response(&response).map_err(|error| {
                WorkerError::Control(format!("plugin Named Pipe response failed: {error}"))
            })?;
        }
    }
}

fn handle_request(
    controller: &TrafficWorkerController,
    plugin_id: &str,
    request: &Request,
) -> Response {
    if let Err(error) = request.validate(plugin_id, now_unix_ms()) {
        let code = match error {
            ProtocolError::DeadlineExceeded => ErrorCode::DeadlineExceeded,
            ProtocolError::PluginMismatch => ErrorCode::PluginMismatch,
            ProtocolError::UnsupportedVersion => ErrorCode::UnsupportedVersion,
            _ => ErrorCode::InvalidRequest,
        };
        return Response::error(request, code, error.to_string());
    }

    let result = match request.command.as_str() {
        "worker.health" => controller
            .query()
            .map(|snapshot| {
                json!({
                    "ready": true,
                    "pluginId": plugin_id,
                    "protocol": PROTOCOL_VERSION,
                    "pid": snapshot.pid,
                    "state": snapshot.state,
                })
            })
            .map_err(RequestError::Worker),
        "traffic.snapshot" => controller
            .query()
            .map(snapshot_json)
            .map_err(RequestError::Worker),
        "traffic.pause" => controller
            .pause()
            .map(snapshot_json)
            .map_err(RequestError::Worker),
        "traffic.resume" => controller
            .resume()
            .map(snapshot_json)
            .map_err(RequestError::Worker),
        "traffic.report" => report(controller, &request.payload),
        "traffic.configure" => configure(controller, &request.payload),
        _ => {
            return Response::error(
                request,
                ErrorCode::UnknownCommand,
                "unknown traffic command",
            );
        }
    };
    match result {
        Ok(value) => Response::ok(request, value),
        Err(error) => match error {
            RequestError::Protocol(message) => {
                Response::error(request, ErrorCode::InvalidRequest, message)
            }
            RequestError::Worker(error) => {
                Response::error(request, ErrorCode::Unavailable, error.to_string())
            }
        },
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportArguments {
    start: i64,
    end: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigureArguments {
    threshold: i64,
    clear: bool,
}

enum RequestError {
    Protocol(String),
    Worker(WorkerError),
}

fn report(
    controller: &TrafficWorkerController,
    payload: &Value,
) -> std::result::Result<Value, RequestError> {
    let arguments: ReportArguments = serde_json::from_value(payload.clone())
        .map_err(|_| RequestError::Protocol("invalid traffic.report arguments".into()))?;
    let end = arguments.end.min(now_minute() + 1);
    if arguments.start < 0
        || end < arguments.start
        || end - arguments.start > 43_200
        || end > now_minute() + 1
    {
        return Err(RequestError::Protocol(
            "invalid traffic.report range".into(),
        ));
    }
    let mut report = controller
        .report(arguments.start, end)
        .map_err(RequestError::Worker)?;
    let snapshot = controller.query().map_err(RequestError::Worker)?;
    report["message"] = json!(snapshot.message);
    report["partial"] = json!(snapshot.partial);
    report["recent"] = serde_json::to_value(snapshot.recent)
        .map_err(|_| RequestError::Protocol("unable to encode recent usage".into()))?;
    Ok(report)
}

fn configure(
    controller: &TrafficWorkerController,
    payload: &Value,
) -> std::result::Result<Value, RequestError> {
    let arguments: ConfigureArguments = serde_json::from_value(payload.clone())
        .map_err(|_| RequestError::Protocol("invalid traffic.configure arguments".into()))?;
    if !arguments.clear && !(0..=1_048_576).contains(&arguments.threshold) {
        return Err(RequestError::Protocol(
            "traffic threshold is outside the supported range".into(),
        ));
    }
    controller
        .configure(arguments.threshold, arguments.clear)
        .map_err(RequestError::Worker)?;
    Ok(json!({"configured": true}))
}

fn snapshot_json(snapshot: crate::WorkerSnapshot) -> Value {
    serde_json::to_value(snapshot).unwrap_or_else(|_| {
        json!({
            "state": "failed",
            "message": "unable to encode worker snapshot",
            "partial": true,
            "recent": [],
        })
    })
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn now_minute() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
        / 60
}
