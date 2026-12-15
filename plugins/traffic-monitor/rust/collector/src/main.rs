#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::{Result, bail, ensure};
use std::{
    ffi::{OsStr, OsString},
    path::Path,
    process::Command,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};
use veyrix_traffic_collector::{CollectorAction, CollectorConfig, Probe, parse_arguments, session};
use windows_service::{
    define_windows_service,
    service::{
        ServiceAccess, ServiceControl, ServiceControlAccept, ServiceErrorControl, ServiceExitCode,
        ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
    service_manager::{ServiceManager, ServiceManagerAccess},
};

define_windows_service!(ffi_service_main, service_main);

fn main() -> Result<()> {
    let arguments = std::env::args_os().skip(1).collect::<Vec<_>>();
    let parsed = parse_arguments(arguments)?;
    match parsed.action {
        CollectorAction::Service => {
            service_dispatcher::start(parsed.config.service_name(), ffi_service_main)?;
            Ok(())
        }
        action => manage_service(action, parsed.config),
    }
}

fn service_main(arguments: Vec<OsString>) {
    if let Err(error) = run_service(arguments) {
        eprintln!("Veyrix traffic Collector failed: {error:#}");
    }
}

// SCM supplies the service name and optional start parameters. The registered
// executable command line carries the collector action and configuration.
fn service_config(
    _scm_args: Vec<OsString>,
    process_args: impl IntoIterator<Item = OsString>,
) -> Result<CollectorConfig> {
    let parsed = parse_arguments(process_args)?;
    ensure!(
        parsed.action == CollectorAction::Service,
        "service entry received a non-service action"
    );
    Ok(parsed.config)
}

fn run_service(arguments: Vec<OsString>) -> Result<()> {
    let config = service_config(arguments, std::env::args_os().skip(1))?;
    let (send, stop) = mpsc::channel();
    let status =
        service_control_handler::register(config.service_name(), move |event| match event {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                let _ = send.send(());
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        })?;
    let report = |state, code| {
        status.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: if state == ServiceState::Running {
                ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
            } else {
                ServiceControlAccept::empty()
            },
            exit_code: ServiceExitCode::Win32(code),
            checkpoint: 0,
            wait_hint: Duration::ZERO,
            process_id: None,
        })
    };
    let totals = Probe::default();
    let shared_totals = Arc::clone(&totals);
    let mut probe = Arc::clone(&totals);
    let mut session_name = config.session_name_wide();
    let stop = Mutex::new(stop);
    let mut started = false;
    let mut failed = false;
    let result = session::capture(&mut session_name, &mut probe, |done| {
        loop {
            if config
                .write_snapshot(&shared_totals, std::process::id())
                .is_err()
            {
                failed = true;
                break;
            }
            if !started {
                if report(ServiceState::Running, 0).is_err() {
                    failed = true;
                    break;
                }
                started = true;
            }
            if stop
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(2))
                .is_ok()
                || done
                    .try_recv()
                    .is_err_and(|error| error == mpsc::TryRecvError::Disconnected)
            {
                break;
            }
        }
    });
    config.remove_runtime_files();
    let error = failed || result.is_err();
    if let Ok(loss) = result {
        let _ = config.write_loss(loss);
    }
    report(ServiceState::Stopped, if error { 1064 } else { 0 })?;
    Ok(())
}

fn manage_service(action: CollectorAction, config: CollectorConfig) -> Result<()> {
    let current_executable = std::env::current_exe()?;
    let protected_executable = config.protected_executable_path();
    if action == CollectorAction::Install && !same_path(&current_executable, &protected_executable)
    {
        config.prepare_protected_executable(&current_executable)?;
        let status = Command::new(&protected_executable)
            .args(config.management_arguments(action))
            .status()?;
        ensure!(
            status.success(),
            "protected collector installer exited with {status}"
        );
        return Ok(());
    }

    let manager_access = if action == CollectorAction::Install {
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE
    } else {
        ServiceManagerAccess::CONNECT
    };
    let manager = ServiceManager::local_computer(None::<&str>, manager_access)?;
    if action == CollectorAction::Status {
        let service = match manager.open_service(
            config.service_name(),
            ServiceAccess::QUERY_CONFIG | ServiceAccess::QUERY_STATUS,
        ) {
            Ok(service) => service,
            Err(windows_service::Error::Winapi(error)) if error.raw_os_error() == Some(1060) => {
                println!(
                    "{}",
                    serde_json::json!({
                        "installed": false,
                        "service": config.service_name(),
                        "state": "not_installed",
                    })
                );
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        };
        let status = service.query_status()?;
        let service_config = service.query_config()?;
        println!(
            "{}",
            serde_json::json!({
                "installed": true,
                "service": config.service_name(),
                "state": format!("{:?}", status.current_state),
                "process_id": status.process_id,
                "executable_path": service_config.executable_path,
                "start_type": format!("{:?}", service_config.start_type),
            })
        );
        return Ok(());
    }

    let access = ServiceAccess::QUERY_CONFIG
        | ServiceAccess::QUERY_STATUS
        | ServiceAccess::START
        | ServiceAccess::STOP
        | ServiceAccess::DELETE
        | ServiceAccess::CHANGE_CONFIG;
    let info = service_info(&config, &protected_executable, ServiceStartType::OnDemand);
    let service = if action == CollectorAction::Install {
        match manager.create_service(&info, access) {
            Ok(service) => service,
            Err(windows_service::Error::Winapi(error)) if error.raw_os_error() == Some(1073) => {
                let service = manager
                    .open_service(config.service_name(), access)
                    .map_err(|_| {
                        anyhow::anyhow!(
                            "collector service already exists with an unknown executable"
                        )
                    })?;
                ensure_service_binding(&service, &config, &protected_executable)?;
                service
            }
            Err(error) => return Err(error.into()),
        }
    } else {
        match manager.open_service(config.service_name(), access) {
            Ok(service) => service,
            Err(windows_service::Error::Winapi(error))
                if error.raw_os_error() == Some(1060) && action == CollectorAction::Remove =>
            {
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        }
    };

    ensure_service_binding(&service, &config, &protected_executable)?;
    if action == CollectorAction::Remove {
        stop_if_owned(&service)?;
        service.delete()?;
        remove_protected_executable(&protected_executable, &current_executable)?;
        return Ok(());
    }

    let start = matches!(action, CollectorAction::Install | CollectorAction::Resume);
    if start {
        match service.start::<&str>(&[]) {
            Ok(()) => {}
            Err(windows_service::Error::Winapi(error)) if error.raw_os_error() == Some(1056) => {}
            Err(error) => return Err(error.into()),
        }
        wait_for_state(&service, ServiceState::Running)?;
        service.change_config(&service_info(
            &config,
            &protected_executable,
            ServiceStartType::AutoStart,
        ))?;
    } else {
        stop_if_owned(&service)?;
        service.change_config(&service_info(
            &config,
            &protected_executable,
            ServiceStartType::OnDemand,
        ))?;
    }
    Ok(())
}

fn same_path(left: &Path, right: &Path) -> bool {
    left.to_str()
        .zip(right.to_str())
        .is_some_and(|(left, right)| left.eq_ignore_ascii_case(right))
}

fn remove_protected_executable(protected: &Path, current: &Path) -> Result<()> {
    if same_path(protected, current) {
        return Ok(());
    }
    for attempt in 0..20 {
        match std::fs::remove_file(protected) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) if attempt == 19 => return Err(error.into()),
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
    }
    Ok(())
}

fn service_info(
    config: &CollectorConfig,
    executable: &Path,
    start_type: ServiceStartType,
) -> ServiceInfo {
    ServiceInfo {
        name: config.service_name().into(),
        display_name: format!("Veyrix · {}", config.service_name()).into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type,
        error_control: ServiceErrorControl::Normal,
        executable_path: executable.to_path_buf(),
        launch_arguments: config.service_arguments(),
        dependencies: vec![],
        account_name: None,
        account_password: None,
    }
}

fn ensure_service_binding(
    service: &windows_service::service::Service,
    config: &CollectorConfig,
    executable: &Path,
) -> Result<()> {
    let service_config = service.query_config()?;
    let expected = escaped_launch_command(executable, &config.service_arguments());
    ensure!(
        service_config.executable_path == Path::new(&expected),
        "collector service executable or launch arguments do not match"
    );
    Ok(())
}

fn escaped_launch_command(executable: &Path, arguments: &[OsString]) -> OsString {
    let mut command = escape_windows_argument(executable.as_os_str());
    for argument in arguments {
        command.push(" ");
        command.push(escape_windows_argument(argument));
    }
    command
}

fn escape_windows_argument(value: &OsStr) -> OsString {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    const DOUBLE_QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    let needs_quoting = value.is_empty()
        || value
            .encode_wide()
            .any(|character| matches!(character, DOUBLE_QUOTE | 0x20 | 0x09 | 0x0a | 0x0b));
    if !needs_quoting {
        return value.to_owned();
    }

    let mut escaped = vec![DOUBLE_QUOTE];
    let mut characters = value.encode_wide().peekable();
    loop {
        let mut slashes = 0usize;
        while characters.peek() == Some(&BACKSLASH) {
            characters.next();
            slashes += 1;
        }
        match characters.next() {
            Some(DOUBLE_QUOTE) => {
                escaped.extend(std::iter::repeat_n(BACKSLASH, slashes * 2 + 1));
                escaped.push(DOUBLE_QUOTE);
            }
            Some(character) => {
                escaped.extend(std::iter::repeat_n(BACKSLASH, slashes));
                escaped.push(character);
            }
            None => {
                escaped.extend(std::iter::repeat_n(BACKSLASH, slashes * 2));
                break;
            }
        }
    }
    escaped.push(DOUBLE_QUOTE);
    OsString::from_wide(&escaped)
}

fn stop_if_owned(service: &windows_service::service::Service) -> Result<()> {
    for _ in 0..100 {
        match service.query_status()?.current_state {
            ServiceState::Stopped => return Ok(()),
            ServiceState::StopPending | ServiceState::StartPending => {
                thread::sleep(Duration::from_millis(150));
            }
            _ => break,
        }
    }
    service.stop()?;
    wait_for_state(service, ServiceState::Stopped)
}

fn wait_for_state(
    service: &windows_service::service::Service,
    desired: ServiceState,
) -> Result<()> {
    for _ in 0..100 {
        let state = service.query_status()?.current_state;
        if state == desired {
            return Ok(());
        }
        if state == ServiceState::Stopped && desired == ServiceState::Running {
            bail!("collector service stopped before it reached the running state");
        }
        thread::sleep(Duration::from_millis(150));
    }
    bail!("collector service state transition timed out")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_entry_uses_process_arguments_when_scm_only_supplies_the_name() {
        let config = CollectorConfig::new(
            "VeyrixTrafficCollectorTest",
            "VeyrixTrafficCollectorTestLive",
            std::env::temp_dir(),
        )
        .unwrap();
        let scm = vec![OsString::from("VeyrixTrafficCollectorTest")];
        assert_eq!(
            service_config(scm, config.service_arguments()).unwrap(),
            config
        );
    }

    #[test]
    fn service_arguments_round_trip_through_the_collector_parser() {
        let config = CollectorConfig::new(
            "VeyrixTrafficCollectorTest",
            "VeyrixTrafficCollectorTestLive",
            std::env::temp_dir(),
        )
        .unwrap();
        let parsed = parse_arguments(config.service_arguments()).unwrap();
        assert_eq!(parsed.action, CollectorAction::Service);
        assert_eq!(parsed.config, config);
    }

    #[test]
    fn service_binding_requires_the_quoted_executable_and_exact_arguments() {
        let config = CollectorConfig::new(
            "VeyrixTrafficCollectorTest",
            "VeyrixTrafficCollectorTestLive",
            r"C:\ProgramData\Veyrix\test",
        )
        .unwrap();
        let executable = config.protected_executable_path();
        let expected = escaped_launch_command(&executable, &config.service_arguments());
        let command = expected.to_string_lossy();
        assert!(
            command
                .starts_with("C:\\ProgramData\\Veyrix\\test\\veyrix-traffic-collector.exe service")
        );
        assert!(command.contains("--service-name VeyrixTrafficCollectorTest"));
        assert!(command.contains("--state-dir C:\\ProgramData\\Veyrix\\test"));
    }

    #[test]
    fn protected_path_comparison_is_case_insensitive_and_remove_is_idempotent() {
        assert!(same_path(
            Path::new(r"C:\ProgramData\Veyrix\Collector\veyrix-traffic-collector.exe"),
            Path::new(r"c:\programdata\veyrix\collector\VEYRIX-TRAFFIC-COLLECTOR.EXE"),
        ));
        let root =
            std::env::temp_dir().join(format!("veyrix-collector-remove-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let protected = root.join("collector.exe");
        std::fs::write(&protected, b"test").unwrap();
        remove_protected_executable(&protected, Path::new(r"C:\ProgramData\current.exe")).unwrap();
        remove_protected_executable(&protected, Path::new(r"C:\ProgramData\current.exe")).unwrap();
        let _ = std::fs::remove_dir_all(root);
    }
}
