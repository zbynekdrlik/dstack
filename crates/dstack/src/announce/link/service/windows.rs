// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The Service Control Manager glue of `dmdns service ...` (dstack #612),
//! on the `windows-service` crate. Every decision is [`super`]'s (tested
//! on every OS); this file only calls the SCM with them, so it is out of
//! the mutation gate (`.cargo/mutants.toml`).

use std::ffi::OsString;
use std::sync::OnceLock;
use std::sync::mpsc;

use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use windows_service::service::{
    ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept,
    ServiceErrorControl, ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod,
    ServiceInfo, ServiceSidType, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};

use super::super::cli::bind;
use super::super::hub::wait_for;
use super::{
    Answer, Command, Config, Control, Exit, LOG_NAME, NAME, Report, STATE_WAIT, State, answer,
    config, explain, grant_args, log_dir, serve, status_exit,
};
use crate::logfile;

/// The port `run` serves, for the service's main (the SCM passes it no
/// command line of ours).
static RUN_PORT: OnceLock<u16> = OnceLock::new();

define_windows_service!(ffi_service_main, service_main);

/// `dmdns service ...`: its exit code.
pub fn command(cmd: Command) -> u8 {
    let done = match cmd {
        Command::Install { port } => install(port),
        Command::Uninstall => uninstall(),
        Command::Status => return status(),
        Command::Run { port } => run(port),
    };
    match done {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("dmdns: {e}");
            1
        }
    }
}

/// A `windows-service` error as text naming the Win32 error.
fn failed(what: &str, e: windows_service::Error) -> String {
    match e {
        windows_service::Error::Winapi(io) => explain(what, io.raw_os_error(), &io.to_string()),
        other => explain(what, None, &other.to_string()),
    }
}

/// The Win32 code of a `windows-service` error.
fn code_of(e: &windows_service::Error) -> Option<i32> {
    match e {
        windows_service::Error::Winapi(io) => io.raw_os_error(),
        _ => None,
    }
}

/// The SCM's dispatcher, which runs [`service_main`] until the service
/// stops.
fn run(port: u16) -> Result<(), String> {
    let _set = RUN_PORT.set(port);
    service_dispatcher::start(NAME, ffi_service_main)
        .map_err(|e| failed("the Service Control Manager's dispatcher", e))
}

/// The service's main: its log, its control handler, [`serve`].
fn service_main(_args: Vec<OsString>) {
    start_log();
    std::panic::set_hook(Box::new(|p| error!("dmdns service: panic: {p}")));
    let port = RUN_PORT.get().copied().unwrap_or(super::PORT);
    let (stop, stopped) = mpsc::channel::<()>();
    let handler = move |control: ServiceControl| {
        let control = match control {
            ServiceControl::Stop => Control::Stop,
            ServiceControl::Shutdown => Control::Shutdown,
            ServiceControl::Interrogate => Control::Interrogate,
            _ => Control::Other,
        };
        match answer(control) {
            Answer::Stop => {
                let _sent = stop.send(());
                ServiceControlHandlerResult::NoError
            }
            Answer::Done => ServiceControlHandlerResult::NoError,
            Answer::NotImplemented => ServiceControlHandlerResult::NotImplemented,
        }
    };
    let handle = match service_control_handler::register(NAME, handler) {
        Ok(h) => h,
        Err(e) => {
            error!("{}", failed("dmdns service: the control handler", e));
            return;
        }
    };
    let mut tell = |r: Report| {
        if let Err(e) = handle.set_service_status(status_of(r)) {
            warn!("{}", failed("dmdns service: a status not told", e));
        }
    };
    let exit = serve(|| bind(port), &stopped, &mut tell);
    info!(?exit, port, "dmdns service ended");
}

/// The SCM's status of `r`.
fn status_of(r: Report) -> ServiceStatus {
    let (current_state, exit_code) = match r.state {
        State::Starting => (ServiceState::StartPending, ServiceExitCode::NO_ERROR),
        State::Running => (ServiceState::Running, ServiceExitCode::NO_ERROR),
        State::Stopping => (ServiceState::StopPending, ServiceExitCode::NO_ERROR),
        State::Stopped(Exit::Done) => (ServiceState::Stopped, ServiceExitCode::NO_ERROR),
        State::Stopped(Exit::Win32(c)) => (ServiceState::Stopped, ServiceExitCode::Win32(c)),
        State::Stopped(Exit::Specific(c)) => {
            (ServiceState::Stopped, ServiceExitCode::ServiceSpecific(c))
        }
    };
    let controls_accepted = if r.accepts_stop {
        ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
    } else {
        ServiceControlAccept::empty()
    };
    ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state,
        controls_accepted,
        exit_code,
        checkpoint: r.checkpoint,
        wait_hint: r.wait_hint,
        process_id: None,
    }
}

/// The service's log: `%ProgramData%\dstack\dmdns\dmdns.log`, kept and
/// rotated by size (`logfile`); with no file the service runs unlogged
/// (it has no console), its exit code still told to the SCM.
fn start_log() {
    let log = log_dir(std::env::var_os("ProgramData")).join(LOG_NAME);
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let Ok(opened) = logfile::open(&log) else {
        return;
    };
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(opened.file))
        .init();
    match logfile::start_line(NAME, &log, &opened.previous) {
        (true, line) => warn!("{line}"),
        (false, line) => info!("{line}"),
    }
    info!(
        version = env!("CARGO_PKG_VERSION"),
        "dmdns service starting"
    );
}

/// The SCM's info of `cfg` for the binary `exe`.
fn info_of(cfg: &Config, exe: std::path::PathBuf) -> ServiceInfo {
    ServiceInfo {
        name: cfg.name.into(),
        display_name: cfg.display_name.into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: if cfg.auto_start {
            ServiceStartType::AutoStart
        } else {
            ServiceStartType::OnDemand
        },
        error_control: ServiceErrorControl::Normal,
        executable_path: exe,
        launch_arguments: cfg.launch.iter().map(OsString::from).collect(),
        dependencies: Vec::new(),
        account_name: Some(cfg.account.into()),
        account_password: None,
    }
}

/// Creates the service or updates its config, then starts it when it is
/// not running.
fn install(port: u16) -> Result<(), String> {
    let cfg = config(port);
    let exe = std::env::current_exe().map_err(|e| format!("this program's path: {e}"))?;
    let info = info_of(&cfg, exe.clone());
    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
    .map_err(|e| failed("the Service Control Manager", e))?;
    let access = ServiceAccess::QUERY_STATUS
        | ServiceAccess::QUERY_CONFIG
        | ServiceAccess::CHANGE_CONFIG
        | ServiceAccess::START;
    let (service, done) = match manager.open_service(NAME, access) {
        Ok(s) => {
            s.change_config(&info)
                .map_err(|e| failed("the service's config", e))?;
            (s, "updated")
        }
        Err(e) if code_of(&e) == Some(1060) => {
            let s = manager
                .create_service(&info, access)
                .map_err(|e| failed("the service's creation", e))?;
            (s, "created")
        }
        Err(e) => return Err(failed("the service", e)),
    };
    service
        .set_description(cfg.description)
        .map_err(|e| failed("the service's description", e))?;
    let actions = cfg
        .restarts
        .iter()
        .map(|delay| ServiceAction {
            action_type: ServiceActionType::Restart,
            delay: *delay,
        })
        .collect();
    service
        .update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(cfg.reset_after),
            reboot_msg: None,
            command: None,
            actions: Some(actions),
        })
        .map_err(|e| failed("the service's failure actions", e))?;
    service
        .set_failure_actions_on_non_crash_failures(cfg.on_error_exit)
        .map_err(|e| failed("the service's failure actions on an error exit", e))?;
    let sid = if cfg.unrestricted_sid {
        ServiceSidType::Unrestricted
    } else {
        ServiceSidType::None
    };
    service
        .set_config_service_sid_info(sid)
        .map_err(|e| failed("the service's SID type", e))?;
    println!(
        "dmdns: service {NAME} {done}: {} {}, {}, started at boot, restarted {} ms after a \
         failure",
        exe.display(),
        cfg.launch.join(" "),
        cfg.account,
        super::RESTART_AFTER.as_millis()
    );
    grant_log_dir();
    let state = service
        .query_status()
        .map_err(|e| failed("the service's state", e))?
        .current_state;
    if state == ServiceState::Running {
        println!(
            "dmdns: the service runs; a changed config applies at its next start (stop and \
             start it)"
        );
        return Ok(());
    }
    service
        .start::<&str>(&[])
        .map_err(|e| failed("the service's start", e))?;
    let running = wait_for(
        || {
            service
                .query_status()
                .is_ok_and(|s| s.current_state == ServiceState::Running)
        },
        STATE_WAIT,
    );
    if !running {
        return Err(format!(
            "the service did not run within {} s: read its log in {}",
            STATE_WAIT.as_secs(),
            log_dir(std::env::var_os("ProgramData")).display()
        ));
    }
    println!("dmdns: the service runs");
    Ok(())
}

/// Lets the service write its log folder (created here, by the admin).
fn grant_log_dir() {
    let dir = log_dir(std::env::var_os("ProgramData"));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("dmdns: warning: the log folder {}: {e}", dir.display());
        return;
    }
    match std::process::Command::new("icacls")
        .args(grant_args(&dir))
        .output()
    {
        Ok(o) if o.status.success() => {}
        Ok(o) => eprintln!(
            "dmdns: warning: icacls on {} exited {}: {}",
            dir.display(),
            o.status,
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Err(e) => eprintln!("dmdns: warning: icacls not run: {e}"),
    }
}

/// Stops the service when it runs, then removes it.
fn uninstall() -> Result<(), String> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|e| failed("the Service Control Manager", e))?;
    let access = ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE;
    let service = match manager.open_service(NAME, access) {
        Ok(s) => s,
        Err(e) if code_of(&e) == Some(1060) => {
            println!("dmdns: no service {NAME} to remove");
            return Ok(());
        }
        Err(e) => return Err(failed("the service", e)),
    };
    let state = service
        .query_status()
        .map_err(|e| failed("the service's state", e))?
        .current_state;
    if state != ServiceState::Stopped {
        service
            .stop()
            .map_err(|e| failed("the service's stop", e))?;
        let stopped = wait_for(
            || {
                service
                    .query_status()
                    .is_ok_and(|s| s.current_state == ServiceState::Stopped)
            },
            STATE_WAIT,
        );
        if !stopped {
            return Err(format!(
                "the service did not stop within {} s",
                STATE_WAIT.as_secs()
            ));
        }
    }
    service
        .delete()
        .map_err(|e| failed("the service's removal", e))?;
    println!("dmdns: service {NAME} removed");
    Ok(())
}

/// Prints the service's state and config: exit [`status_exit`].
fn status() -> u8 {
    let read = || -> Result<Option<(bool, String)>, String> {
        let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
            .map_err(|e| failed("the Service Control Manager", e))?;
        let access = ServiceAccess::QUERY_STATUS | ServiceAccess::QUERY_CONFIG;
        let service = match manager.open_service(NAME, access) {
            Ok(s) => s,
            Err(e) if code_of(&e) == Some(1060) => return Ok(None),
            Err(e) => return Err(failed("the service", e)),
        };
        let s = service
            .query_status()
            .map_err(|e| failed("the service's state", e))?;
        let c = service
            .query_config()
            .map_err(|e| failed("the service's config", e))?;
        let actions = service
            .get_failure_actions()
            .map(|a| format!("{:?}, reset {:?}", a.actions, a.reset_period))
            .unwrap_or_else(|e| failed("unread", e));
        let sid = service
            .get_config_service_sid_info()
            .map(|t| format!("{t:?}"))
            .unwrap_or_else(|e| failed("unread", e));
        let text = format!(
            "dmdns service: {:?} (pid {:?}, exit {:?})\n  start: {:?}\n  account: {:?}\n  \
             command: {}\n  failure actions: {actions}\n  SID type: {sid}",
            s.current_state,
            s.process_id,
            s.exit_code,
            c.start_type,
            c.account_name,
            c.executable_path.display()
        );
        Ok(Some((s.current_state == ServiceState::Running, text)))
    };
    match read() {
        Ok(Some((running, text))) => {
            println!("{text}");
            status_exit(true, running)
        }
        Ok(None) => {
            println!("dmdns service: not installed (dmdns service install)");
            status_exit(false, false)
        }
        Err(e) => {
            eprintln!("dmdns: {e}");
            1
        }
    }
}
