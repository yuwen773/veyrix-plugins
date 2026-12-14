use std::{env, ffi::OsString, path::PathBuf, process::ExitCode};
use veyrix_traffic_core::capture::DEFAULT_SESSION_NAME;
use veyrix_traffic_worker::{
    WorkerConfig, WorkerError,
    migration::{default_legacy_database, migrate_legacy_database},
    serve_ipc, spawn,
};

struct Arguments {
    data_root: PathBuf,
    session_name: String,
    legacy_database: Option<PathBuf>,
    migrate_legacy: bool,
    ipc: Option<IpcArguments>,
}

struct IpcArguments {
    plugin_id: String,
    nonce: [u8; 16],
    host_image: PathBuf,
}

fn parse(arguments: impl Iterator<Item = OsString>) -> Result<Option<Arguments>, WorkerError> {
    let mut data_root = None;
    let mut session_name = DEFAULT_SESSION_NAME.to_owned();
    let mut legacy_database = None;
    let mut migrate_legacy = true;
    let mut plugin_id = None;
    let mut nonce = None;
    let mut host_image = None;
    let mut arguments = arguments;
    while let Some(argument) = arguments.next() {
        match argument.to_str() {
            Some("--help" | "-h") => return Ok(None),
            Some("--data-root") => {
                data_root = Some(PathBuf::from(arguments.next().ok_or_else(|| {
                    WorkerError::InvalidArgument("--data-root needs a path".into())
                })?));
            }
            Some("--session-name") => {
                session_name = arguments
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .ok_or_else(|| {
                        WorkerError::InvalidArgument(
                            "--session-name needs a valid UTF-16 session name".into(),
                        )
                    })?;
            }
            Some("--legacy-database") => {
                legacy_database = Some(PathBuf::from(arguments.next().ok_or_else(|| {
                    WorkerError::InvalidArgument("--legacy-database needs a path".into())
                })?));
            }
            Some("--no-legacy-migration") => migrate_legacy = false,
            Some("--ipc-plugin") => {
                plugin_id = Some(
                    arguments
                        .next()
                        .and_then(|value| value.into_string().ok())
                        .ok_or_else(|| {
                            WorkerError::InvalidArgument(
                                "--ipc-plugin needs a valid plugin identifier".into(),
                            )
                        })?,
                );
            }
            Some("--ipc-nonce") => {
                let value = arguments
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .ok_or_else(|| {
                        WorkerError::InvalidArgument(
                            "--ipc-nonce needs 32 hexadecimal characters".into(),
                        )
                    })?;
                nonce = Some(parse_nonce(&value)?);
            }
            Some("--host-image") => {
                host_image = Some(PathBuf::from(arguments.next().ok_or_else(|| {
                    WorkerError::InvalidArgument("--host-image needs a path".into())
                })?));
            }
            Some(unknown) => {
                return Err(WorkerError::InvalidArgument(format!(
                    "unknown argument {unknown}"
                )));
            }
            None => {
                return Err(WorkerError::InvalidArgument(
                    "arguments must be valid Unicode".into(),
                ));
            }
        }
    }
    let ipc = match (plugin_id, nonce, host_image) {
        (None, None, None) => None,
        (Some(plugin_id), Some(nonce), Some(host_image)) => Some(IpcArguments {
            plugin_id,
            nonce,
            host_image,
        }),
        _ => {
            return Err(WorkerError::InvalidArgument(
                "--ipc-plugin, --ipc-nonce and --host-image must be provided together".into(),
            ));
        }
    };
    Ok(Some(Arguments {
        data_root: data_root
            .ok_or_else(|| WorkerError::InvalidArgument("--data-root is required".into()))?,
        session_name,
        legacy_database,
        migrate_legacy,
        ipc,
    }))
}

fn parse_nonce(value: &str) -> Result<[u8; 16], WorkerError> {
    if value.len() != 32 || !value.is_ascii() {
        return Err(WorkerError::InvalidArgument(
            "--ipc-nonce needs 32 hexadecimal characters".into(),
        ));
    }
    let mut nonce = [0u8; 16];
    for (index, byte) in nonce.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16).map_err(|_| {
            WorkerError::InvalidArgument("--ipc-nonce needs 32 hexadecimal characters".into())
        })?;
    }
    Ok(nonce)
}

fn main() -> ExitCode {
    let arguments = match parse(env::args_os().skip(1)) {
        Ok(Some(arguments)) => arguments,
        Ok(None) => {
            println!(
                "Usage: veyrix-traffic-worker --data-root <app-local-data-root> [--session-name <etw-session>] [--legacy-database <path> | --no-legacy-migration] [--ipc-plugin <id> --ipc-nonce <hex> --host-image <path>]"
            );
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };

    let legacy_source = arguments.legacy_database.or_else(default_legacy_database);
    let config = WorkerConfig::new(arguments.data_root, arguments.session_name);
    if arguments.migrate_legacy
        && let Err(error) = migrate_legacy_database(legacy_source.as_deref(), &config)
    {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }
    let (controller, join) = match spawn(config) {
        Ok(worker) => worker,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let snapshot = match controller.query() {
        Ok(snapshot) => snapshot,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "worker pid={} session={} state={:?}",
        snapshot.pid, snapshot.session_name, snapshot.state
    );

    if let Some(ipc) = arguments.ipc
        && let Err(error) = serve_ipc(&controller, &ipc.plugin_id, ipc.nonce, ipc.host_image)
    {
        eprintln!("{error}");
        let _ = controller.stop();
        let _ = join.join();
        return ExitCode::FAILURE;
    }

    match join.join() {
        Ok(Ok(())) => ExitCode::SUCCESS,
        Ok(Err(error)) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
        Err(_) => {
            eprintln!("traffic worker thread panicked");
            ExitCode::FAILURE
        }
    }
}
