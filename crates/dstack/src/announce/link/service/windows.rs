// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The Service Control Manager glue of `dmdns service ...` (dstack #612),
//! on the `windows-service` crate. Every decision is [`super`]'s (tested
//! on every OS); this file only calls the SCM with them, so it is out of
//! the mutation gate (`.cargo/mutants.toml`).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc;

use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use windows_service::service::{
    Service, ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept,
    ServiceErrorControl, ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod,
    ServiceInfo, ServiceSidType, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{
    self, ServiceControlHandlerResult, ServiceStatusHandle,
};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};

use super::super::cli::{Asked, Options, StartApi, bind, start_api};
use super::super::hub::wait_for;
use super::{
    Act, Answer, Command, Config, Control, Exit, LOG_NAME, NAME, Place, RULE, Report, STATE_WAIT,
    Seen, State, allow_args, answer, config, disallow_args, explain, files_equal, grant_args,
    install_options, install_path, log_dir, place, replace, report, serve, stage, status_exit,
    steady, with_suffix,
};
use crate::logfile;

/// The options `run` serves and the binary's API starter, for the
/// service's main (the SCM passes it no command line of ours).
static RUN: OnceLock<(Options, StartApi)> = OnceLock::new();
/// The stop for [`serve`], sent by the control handler. A static, never a
/// capture: see [`on_control`].
static STOP: OnceLock<mpsc::Sender<()>> = OnceLock::new();
/// The service's status handle, for [`serve`] and the control handler.
static STATUS: OnceLock<ServiceStatusHandle> = OnceLock::new();

/// The SCM's "not installed".
const NOT_INSTALLED: i32 = 1060;

define_windows_service!(ffi_service_main, service_main);

/// `dmdns service ...`: its exit code.
/// `api` serves the status API of `run`.
pub fn command(cmd: Command, api: StartApi) -> u8 {
    let done = match cmd {
        Command::Install(o) => install(&o),
        Command::Uninstall => uninstall(),
        Command::Status => return status(),
        Command::Run(o) => run(o, api),
    };
    match done {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("dmdns: {e}");
            1
        }
    }
}

/// A `windows-service` error of a step that did `act`, as text naming
/// the Win32 error.
fn failed_as(act: Act, what: &str, e: windows_service::Error) -> String {
    match e {
        windows_service::Error::Winapi(io) => {
            explain(act, what, io.raw_os_error(), &io.to_string())
        }
        other => explain(act, what, None, &other.to_string()),
    }
}

/// [`failed_as`] of a managing step.
fn failed(what: &str, e: windows_service::Error) -> String {
    failed_as(Act::Manage, what, e)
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
fn run(o: Options, api: StartApi) -> Result<(), String> {
    let _set = RUN.set((o, api));
    service_dispatcher::start(NAME, ffi_service_main)
        .map_err(|e| failed("the Service Control Manager's dispatcher", e))
}

/// The service's main: its log, its control handler, [`serve`].
fn service_main(_args: Vec<OsString>) {
    start_log();
    std::panic::set_hook(Box::new(|p| error!("dmdns service: panic: {p}")));
    let Some((o, api)) = RUN.get() else {
        error!("dmdns service: started with no options (not through `service run`)");
        std::process::exit(1);
    };
    let port = o.port;
    let (stop, stopped) = mpsc::channel::<()>();
    let _set = STOP.set(stop);
    match service_control_handler::register(NAME, on_control) {
        Ok(handle) => {
            let _set = STATUS.set(handle);
        }
        Err(e) => {
            // No status can be told: end the process, so the SCM counts a
            // failure (and restarts it) instead of a start left pending.
            error!("{}", failed("dmdns service: the control handler", e));
            std::process::exit(1);
        }
    }
    let mut told = tell;
    // The status API once the hub serves (never the service's end, dstack
    // #612: its devices' mDNS matters more than its status).
    let start = || {
        bind(port).inspect(|hub| {
            let _api = start_api(o, *api, hub);
        })
    };
    let exit = serve(start, &stopped, &mut told);
    info!(?exit, port, "dmdns service ended");
}

/// The control handler. windows-service 0.8.1 frees the handler's box
/// after the first STOP, SHUTDOWN or PRESHUTDOWN and would call a freed
/// closure on a later control; this one is a function, zero-sized, so
/// that box holds nothing. A stop is told STOP_PENDING at once (no
/// control taken any more, so no second stop reaches it), then sent to
/// [`serve`].
fn on_control(control: ServiceControl) -> ServiceControlHandlerResult {
    let control = match control {
        ServiceControl::Stop => Control::Stop,
        ServiceControl::Shutdown => Control::Shutdown,
        ServiceControl::Interrogate => Control::Interrogate,
        _ => Control::Other,
    };
    match answer(control) {
        Answer::Stop => {
            tell(report(State::Stopping));
            if let Some(stop) = STOP.get() {
                let _sent = stop.send(());
            }
            ServiceControlHandlerResult::NoError
        }
        Answer::Done => ServiceControlHandlerResult::NoError,
        Answer::NotImplemented => ServiceControlHandlerResult::NotImplemented,
    }
}

/// Tells the SCM `r`.
fn tell(r: Report) {
    let Some(handle) = STATUS.get() else {
        return;
    };
    if let Err(e) = handle.set_service_status(status_of(r)) {
        warn!("{}", failed("dmdns service: a status not told", e));
    }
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

/// The service's log: `%ProgramData%\dstack\dmdns\dmdns.log`, appended
/// and rotated by size only (`logfile::append`: a restart every second
/// keeps the first failure's lines); with no file the service runs
/// unlogged (it has no console), its exit code still told to the SCM.
fn start_log() {
    let log = log_dir(std::env::var_os("ProgramData")).join(LOG_NAME);
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let Ok(file) = logfile::append(&log) else {
        return;
    };
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(file))
        .init();
    info!(
        version = env!("CARGO_PKG_VERSION"),
        log = %log.display(),
        "dmdns service starting (the log appended, rotated by size)"
    );
}

/// The SCM's info of `cfg` for the binary `exe`.
fn info_of(cfg: &Config, exe: PathBuf) -> ServiceInfo {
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

/// An io error of a managing step as text.
fn io_failed(what: &str, e: &std::io::Error) -> String {
    explain(Act::Manage, what, e.raw_os_error(), &e.to_string())
}

/// Copies this binary beside [`install_path`] when it differs, stops a
/// running service (an older binary or config), puts the copy in place,
/// creates the service or updates its config (the options `asked` does not
/// name kept, [`install_options`]: read before anything changes), and
/// starts it.
fn install(asked: &Asked) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("this program's path: {e}"))?;
    let target = install_path(std::env::var_os("ProgramFiles"));
    let running = std::fs::canonicalize(&exe).unwrap_or_else(|_| exe.clone());
    let installed = std::fs::canonicalize(&target).unwrap_or_else(|_| target.clone());
    let same = files_equal(&exe, &target)
        .map_err(|e| io_failed(&format!("the compare with {}", target.display()), &e))?;
    let place = place(&running, &installed, same);
    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
    .map_err(|e| failed("the Service Control Manager", e))?;
    let access = ServiceAccess::QUERY_STATUS
        | ServiceAccess::QUERY_CONFIG
        | ServiceAccess::CHANGE_CONFIG
        | ServiceAccess::START
        | ServiceAccess::STOP;
    let existing = match manager.open_service(NAME, access) {
        Ok(s) => Some(s),
        Err(e) if code_of(&e) == Some(NOT_INSTALLED) => None,
        Err(e) => return Err(failed("the service", e)),
    };
    let held = match &existing {
        Some(service) => {
            let c = service
                .query_config()
                .map_err(|e| failed("the installed service's config", e))?;
            Some(c.executable_path.to_string_lossy().into_owned())
        }
        None => None,
    };
    let cfg = config(&install_options(asked, held.as_deref())?);
    // Both copied while the old service still runs: the outage is the
    // rename, and a failed install can put the old binary back.
    let copy = place == Place::Copy;
    let old = with_suffix(&target, ".old");
    let staged = if copy {
        if target.exists() {
            stage(&target, &old)
                .map_err(|e| io_failed(&format!("the copy to {}", old.display()), &e))?;
        }
        let new = with_suffix(&target, ".new");
        stage(&exe, &new).map_err(|e| {
            let _ = std::fs::remove_file(&old);
            io_failed(&format!("the copy to {}", new.display()), &e)
        })?;
        Some(new)
    } else {
        None
    };
    let ran = match &existing {
        Some(service) => settle(service).map(|s| s != Seen::Stopped),
        None => Ok(false),
    };
    let done = ran.clone().and_then(|ran| {
        if let (true, Some(service)) = (ran, &existing) {
            stop_service(service)?;
        }
        put(&manager, existing, access, &cfg, &target, staged.as_deref())
    });
    let done = match done {
        Err(e) if ran == Ok(true) => Err(match restore(&manager, copy.then_some(&*old), &target) {
            Ok(()) => format!("{e}; the service from before runs again"),
            Err(r) => format!("{e}; the service may be STOPPED: {r}"),
        }),
        done => done,
    };
    // Left over by a failure, or no longer needed.
    if copy {
        let _ = std::fs::remove_file(with_suffix(&target, ".new"));
        let _ = std::fs::remove_file(&old);
    }
    done
}

/// After an install that failed: the old binary (`old`, the copy made
/// before the stop) back at `target` when another one is there, and the
/// service started.
fn restore(manager: &ServiceManager, old: Option<&Path>, target: &Path) -> Result<(), String> {
    let access = ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::START;
    let service = manager
        .open_service(NAME, access)
        .map_err(|e| failed("the service", e))?;
    if let Some(old) = old
        && !files_equal(old, target).unwrap_or(false)
    {
        stop_service(&service)?;
        replace(old, target, STATE_WAIT)
            .map_err(|e| io_failed(&format!("the old {} put back", target.display()), &e))?;
    }
    start_service(&service)
}

/// The part of [`install`] after the stop: the staged binary put in place,
/// the service created or updated, and started.
fn put(
    manager: &ServiceManager,
    existing: Option<Service>,
    access: ServiceAccess,
    cfg: &Config,
    target: &Path,
    staged: Option<&Path>,
) -> Result<(), String> {
    if let Some(new) = staged {
        replace(new, target, STATE_WAIT)
            .map_err(|e| io_failed(&format!("the replace of {}", target.display()), &e))?;
        println!("dmdns: copied to {}", target.display());
    }
    let info = info_of(cfg, target.to_path_buf());
    let (service, done) = match existing {
        Some(s) => {
            s.change_config(&info)
                .map_err(|e| failed("the service's config", e))?;
            (s, "updated")
        }
        None => {
            let s = manager
                .create_service(&info, access)
                .map_err(|e| failed("the service's creation", e))?;
            (s, "created")
        }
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
        "dmdns: service {NAME} {done}: {} {}, {}, started at boot, restarted {:?} after a \
         failure",
        target.display(),
        cfg.launch.join(" "),
        cfg.account,
        cfg.restarts
    );
    grant_log_dir();
    allow_in(target);
    start_service(&service)?;
    println!("dmdns: the service runs");
    Ok(())
}

/// What the SCM says of `service` now.
fn seen(service: &Service) -> Result<Seen, String> {
    let state = service
        .query_status()
        .map_err(|e| failed("the service's state", e))?
        .current_state;
    Ok(match state {
        ServiceState::Stopped => Seen::Stopped,
        ServiceState::Running => Seen::Running,
        ServiceState::Paused => Seen::Paused,
        _ => Seen::Pending,
    })
}

/// Waits (at most [`STATE_WAIT`]) until `service` is in `want`'s state;
/// its state at the end.
fn wait_state(service: &Service, want: impl Fn(Seen) -> bool) -> Seen {
    let mut last = Seen::Pending;
    wait_for(
        || {
            last = seen(service).unwrap_or(Seen::Pending);
            want(last)
        },
        STATE_WAIT,
    );
    last
}

/// Waits out a pending state (a stop or start asked then fails with 1061
/// or 1056); the steady state.
fn settle(service: &Service) -> Result<Seen, String> {
    let now = wait_state(service, steady);
    if steady(now) {
        return Ok(now);
    }
    Err(format!(
        "the service stayed in a pending state (starting or stopping) for {} s",
        STATE_WAIT.as_secs()
    ))
}

/// Stops `service` when it is not stopped, and waits until it is.
fn stop_service(service: &Service) -> Result<(), String> {
    if settle(service)? == Seen::Stopped {
        return Ok(());
    }
    service
        .stop()
        .map_err(|e| failed("the service's stop", e))?;
    if wait_state(service, |s| s == Seen::Stopped) == Seen::Stopped {
        println!("dmdns: the service stopped");
        return Ok(());
    }
    Err(format!(
        "the service did not stop within {} s",
        STATE_WAIT.as_secs()
    ))
}

/// Starts `service` when it does not run, and waits until it does.
fn start_service(service: &Service) -> Result<(), String> {
    if settle(service)? == Seen::Running {
        return Ok(());
    }
    service
        .start::<&str>(&[])
        .map_err(|e| failed_as(Act::Start, "the service's start", e))?;
    if wait_state(service, |s| s == Seen::Running) == Seen::Running {
        return Ok(());
    }
    Err(format!(
        "the service did not run within {} s: read its log in {}",
        STATE_WAIT.as_secs(),
        log_dir(std::env::var_os("ProgramData")).display()
    ))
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

/// Lets UDP in for the installed binary `target` ([`allow_args`]), one
/// rule however often it is installed. A failure is a warning: with the
/// firewall's service off nothing is dropped, and the hub still serves.
fn allow_in(target: &Path) {
    // Fails when there is none yet.
    let _ = netsh(disallow_args());
    match netsh(allow_args(target)) {
        Ok(()) => println!("dmdns: the firewall lets UDP in for it (rule \"{RULE}\")"),
        Err(e) => eprintln!(
            "dmdns: warning: no firewall rule \"{RULE}\": {e}; where Windows' firewall blocks what \
             comes in, other hosts' questions do not reach dmdns"
        ),
    }
}

/// Runs `netsh` with `args`; it says why it failed on its standard output.
fn netsh(args: Vec<OsString>) -> Result<(), String> {
    let out = std::process::Command::new("netsh")
        .args(args)
        .output()
        .map_err(|e| format!("netsh not run: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stdout);
    Err(format!("netsh exited {}: {}", out.status, said.trim()))
}

/// Stops the service when it runs, removes it and its firewall rule, then
/// its installed binary.
fn uninstall() -> Result<(), String> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|e| failed("the Service Control Manager", e))?;
    let access = ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE;
    let target = install_path(std::env::var_os("ProgramFiles"));
    match manager.open_service(NAME, access) {
        Ok(service) => {
            stop_service(&service)?;
            service
                .delete()
                .map_err(|e| failed("the service's removal", e))?;
            println!("dmdns: service {NAME} removed");
        }
        Err(e) if code_of(&e) == Some(NOT_INSTALLED) => {
            println!("dmdns: no service {NAME} to remove");
        }
        Err(e) => return Err(failed("the service", e)),
    }
    match netsh(disallow_args()) {
        Ok(()) => println!("dmdns: the firewall rule \"{RULE}\" removed"),
        // An install from before the rule has none.
        Err(e) => println!("dmdns: no firewall rule \"{RULE}\" removed: {e}"),
    }
    let exe = std::env::current_exe().map_err(|e| format!("this program's path: {e}"))?;
    let running = std::fs::canonicalize(&exe).unwrap_or(exe);
    let installed = std::fs::canonicalize(&target).unwrap_or_else(|_| target.clone());
    if place(&running, &installed, false) == Place::Installed {
        println!(
            "dmdns: {} is this program: delete it once this command ended",
            target.display()
        );
        return Ok(());
    }
    remove_binary(&target);
    Ok(())
}

/// Removes the installed binary (its process may take a moment to end
/// after the stop); a failure is a warning naming the file.
fn remove_binary(target: &Path) {
    let mut last = None;
    let gone = wait_for(
        || match std::fs::remove_file(target) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(e) => {
                last = Some(e);
                false
            }
        },
        STATE_WAIT,
    );
    if !gone {
        eprintln!(
            "dmdns: warning: {} not removed: {}",
            target.display(),
            last.map(|e| e.to_string()).unwrap_or_default()
        );
    }
}

/// Prints the service's state and config: exit [`status_exit`].
fn status() -> u8 {
    let read = || -> Result<Option<(bool, String)>, String> {
        let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
            .map_err(|e| failed("the Service Control Manager", e))?;
        let access = ServiceAccess::QUERY_STATUS | ServiceAccess::QUERY_CONFIG;
        let service = match manager.open_service(NAME, access) {
            Ok(s) => s,
            Err(e) if code_of(&e) == Some(NOT_INSTALLED) => return Ok(None),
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
