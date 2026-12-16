// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! `dmdns` as a Windows service (dstack #612): `dmdns service install`
//! puts the hub under the Service Control Manager as service [`NAME`]
//! (account [`ACCOUNT`], started at boot, restarted [`RESTART_AFTER`]
//! after every failure, its own unrestricted service SID for the
//! Dante-leg group's firewall rule), `uninstall` removes it, `status`
//! reads it, and `run` is the command line the SCM starts.
//!
//! Every decision is here, pure and tested on every OS: the command line,
//! the service's config ([`config`]), the status the SCM is told at each
//! step ([`report`]), the answer to each control ([`answer`]), the run
//! itself ([`serve`]: the hub started, running until a stop, then stopped
//! with its goodbyes), the exit code of a failure ([`exit_of`]) and the
//! texts of the errors ([`explain`]). The SCM calls are the thin
//! `cfg(windows)` glue in `service/windows.rs` (the `windows-service`
//! crate's).
//!
//! A STOP or SHUTDOWN from the SCM drops the hub: it stops accepting,
//! closes every link, and each link's records are withdrawn with goodbyes
//! (a stopped service is not restarted, so the records must not stay in
//! the peers' caches for their TTL). The foreground `dmdns` (Linux under
//! systemd, a Windows console) keeps its stop without goodbyes: a
//! restart's devices register again within a second.
//!
//! On Linux the service is systemd's unit `tools/linux/dmdns.service`
//! (the foreground hub, `Restart=always`); `dmdns service ...` is refused
//! there ([`refuse`]).

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use tracing::{error, info};

use super::PORT;
use super::hub::Hub;

#[cfg(windows)]
pub mod windows;

/// The service's name (the SCM's key and `NT SERVICE\dmdns`, the SID the
/// Dante-leg group's 5353 rule excepts).
pub const NAME: &str = "dmdns";
/// The name the Services list shows.
pub const DISPLAY_NAME: &str = "dstack mDNS hub (dmdns)";
/// The Services list's description.
pub const DESCRIPTION: &str = "The PC's one mDNS process for dstack's Dante devices: announces \
     and answers for their records, serves the apps' device links on 127.0.0.1 (dstack #612).";
/// The account the service runs as: the hub needs no privilege (UDP 5353
/// with address reuse, multicast, loopback TCP).
pub const ACCOUNT: &str = r"NT AUTHORITY\LocalService";
/// The SCM restarts the service this long after a failure.
pub const RESTART_AFTER: Duration = Duration::from_secs(1);
/// How many failure actions the SCM is given: the first, the second and
/// every later failure (the SCM repeats the last), each a restart.
pub const RESTARTS: usize = 3;
/// The SCM counts failures from 0 again after this long without one.
pub const RESET_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// The wait the SCM is told while the hub starts (a bind on loopback).
pub const START_WAIT: Duration = Duration::from_secs(5);
/// The wait the SCM is told while the hub stops: the hub's drop wakes its
/// accept thread (1 s at most) and waits for its links' goodbyes (5 s at
/// most).
pub const STOP_WAIT: Duration = Duration::from_secs(10);
/// The service's log file's name, in [`log_dir`].
pub const LOG_NAME: &str = "dmdns.log";
/// How long `install` and `uninstall` wait for the service to run or stop.
pub const STATE_WAIT: Duration = Duration::from_secs(15);

/// What `dmdns service ...` asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Create the service, or update an existing one's config, and start
    /// it when it is not running.
    Install { port: u16 },
    /// Stop and remove it (nothing to remove is no error).
    Uninstall,
    /// Read its state and config.
    Status,
    /// The SCM's start of the service (never from a console).
    Run { port: u16 },
}

/// The usage text.
pub const USAGE: &str = "dmdns service install [--port <port>] | uninstall | status | run \
     [--port <port>]: dmdns as the Windows service `dmdns` (install, uninstall: an elevated \
     prompt; run: started by the Service Control Manager)";

/// `dmdns service`'s arguments (the words after `service`) read.
pub fn parse(args: &[String]) -> Result<Command, String> {
    let (word, rest) = args
        .split_first()
        .ok_or_else(|| "service needs install, uninstall, status or run".to_string())?;
    match word.as_str() {
        "install" => Ok(Command::Install {
            port: port_only(rest)?,
        }),
        "run" => Ok(Command::Run {
            port: port_only(rest)?,
        }),
        "uninstall" | "status" if !rest.is_empty() => {
            Err(format!("service {word} takes no argument, got {rest:?}"))
        }
        "uninstall" => Ok(Command::Uninstall),
        "status" => Ok(Command::Status),
        other => Err(format!("unknown service command {other:?}")),
    }
}

/// The port of `[--port <port>]`, [`PORT`] without it.
fn port_only(args: &[String]) -> Result<u16, String> {
    match args {
        [] => Ok(PORT),
        [flag, v] if flag == "--port" => super::cli::port_of(v),
        _ => Err(format!("expected [--port <port>], got {args:?}")),
    }
}

/// The arguments the SCM starts `dmdns` with (after its quoted path): the
/// port only when it is not [`PORT`].
pub fn launch_args(port: u16) -> Vec<String> {
    let mut args = vec!["service".to_string(), "run".to_string()];
    if port != PORT {
        args.push("--port".to_string());
        args.push(port.to_string());
    }
    args
}

/// The service's config, as `install` writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub name: &'static str,
    pub display_name: &'static str,
    pub description: &'static str,
    pub account: &'static str,
    /// Started at boot (else on demand).
    pub auto_start: bool,
    /// [`launch_args`].
    pub launch: Vec<String>,
    /// The SCM's failure actions, each a restart after this long.
    pub restarts: Vec<Duration>,
    /// The failure count's reset.
    pub reset_after: Duration,
    /// The failure actions also when the service stops with an error exit
    /// code (a hub that could not serve), not only when its process dies.
    pub on_error_exit: bool,
    /// The service SID in the process's token, unrestricted: the firewall
    /// rule's `NT SERVICE\dmdns` (#612's step 0).
    pub unrestricted_sid: bool,
}

/// The config of a service serving links on `port`.
pub fn config(port: u16) -> Config {
    Config {
        name: NAME,
        display_name: DISPLAY_NAME,
        description: DESCRIPTION,
        account: ACCOUNT,
        auto_start: true,
        launch: launch_args(port),
        restarts: vec![RESTART_AFTER; RESTARTS],
        reset_after: RESET_AFTER,
        on_error_exit: true,
        unrestricted_sid: true,
    }
}

/// The folder of the service's log: `<ProgramData>\dstack\dmdns`
/// (`program_data` the `ProgramData` variable; `C:\ProgramData` when it
/// is unset or empty).
pub fn log_dir(program_data: Option<OsString>) -> PathBuf {
    program_data
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join("dstack")
        .join(NAME)
}

/// `icacls`'s arguments that let the service write its log folder `dir`
/// (modify, inherited by its files and folders; `/grant:r` replaces an
/// earlier grant, so a second install changes nothing).
pub fn grant_args(dir: &std::path::Path) -> Vec<OsString> {
    vec![
        dir.as_os_str().to_os_string(),
        "/grant:r".into(),
        format!(r"NT SERVICE\{NAME}:(OI)(CI)M").into(),
        "/T".into(),
        "/Q".into(),
    ]
}

/// How a service run ended, as the SCM is told (`SERVICE_STOPPED`'s exit
/// code).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Stopped as asked (`NO_ERROR`).
    Done,
    /// A Win32 error code (a bind refused: `WSAEADDRINUSE` 10048, ...).
    Win32(u32),
    /// A failure with no OS code (`ERROR_SERVICE_SPECIFIC_ERROR` and this).
    Specific(u32),
}

/// The exit code of a hub that could not serve.
pub fn exit_of(e: &io::Error) -> Exit {
    match e.raw_os_error() {
        Some(code) if code > 0 => Exit::Win32(code.unsigned_abs()),
        _ => Exit::Specific(1),
    }
}

/// The service's state, as the SCM is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Starting,
    Running,
    Stopping,
    Stopped(Exit),
}

/// What the SCM is told in one `SetServiceStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub state: State,
    /// STOP and SHUTDOWN accepted (only while running).
    pub accepts_stop: bool,
    /// The pending step's checkpoint (0 outside a pending state).
    pub checkpoint: u32,
    /// The pending step's wait (zero outside a pending state).
    pub wait_hint: Duration,
}

/// The report of `state`.
pub fn report(state: State) -> Report {
    let (accepts_stop, checkpoint, wait_hint) = match state {
        State::Starting => (false, 1, START_WAIT),
        State::Running => (true, 0, Duration::ZERO),
        State::Stopping => (false, 1, STOP_WAIT),
        State::Stopped(_) => (false, 0, Duration::ZERO),
    };
    Report {
        state,
        accepts_stop,
        checkpoint,
        wait_hint,
    }
}

/// A control the SCM sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Stop,
    Shutdown,
    Interrogate,
    /// Any other (pause, a parameter change, ...).
    Other,
}

/// The control handler's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// Stop the hub (`NO_ERROR`).
    Stop,
    /// Nothing to do (`NO_ERROR`).
    Done,
    /// Not handled (`ERROR_CALL_NOT_IMPLEMENTED`).
    NotImplemented,
}

/// The answer to `control`: STOP and SHUTDOWN stop the hub, INTERROGATE
/// needs nothing, the rest is not implemented.
pub fn answer(control: Control) -> Answer {
    match control {
        Control::Stop | Control::Shutdown => Answer::Stop,
        Control::Interrogate => Answer::Done,
        Control::Other => Answer::NotImplemented,
    }
}

/// The service's run: tells `tell` it starts, starts the hub (`start`:
/// bind and serve), tells it runs, waits for a stop on `stop` (a closed
/// channel is a stop too: the control handler is gone), tells it stops,
/// drops the hub (no more links accepted, every link closed, each link's
/// records withdrawn with goodbyes) and tells it stopped. A hub that does
/// not start is told stopped at once with [`exit_of`] its error, so the
/// SCM's failure actions restart it. Its exit.
pub fn serve(
    start: impl FnOnce() -> io::Result<Hub>,
    stop: &Receiver<()>,
    tell: &mut dyn FnMut(Report),
) -> Exit {
    tell(report(State::Starting));
    let hub = match start() {
        Ok(hub) => hub,
        Err(e) => {
            let exit = exit_of(&e);
            error!(error = %e, ?exit, "dmdns service: the link port not served");
            tell(report(State::Stopped(exit)));
            return exit;
        }
    };
    info!(addr = %hub.addr(), "dmdns service running");
    tell(report(State::Running));
    let _stopped = stop.recv();
    info!(
        links = hub.links(),
        "dmdns service stopping: every link's records withdrawn with goodbyes"
    );
    tell(report(State::Stopping));
    drop(hub);
    tell(report(State::Stopped(Exit::Done)));
    info!("dmdns service stopped");
    Exit::Done
}

/// Win32 errors a service command names with what to do.
const ACCESS_DENIED: i32 = 5;
const NOT_INSTALLED: i32 = 1060;
const NOT_FROM_SCM: i32 = 1063;
const MARKED_FOR_DELETE: i32 = 1072;

/// The error text of `what` failing with the OS's `text` (its Win32 code
/// `code`), with what to do for the codes a user meets.
pub fn explain(what: &str, code: Option<i32>, text: &str) -> String {
    let hint = match code {
        Some(ACCESS_DENIED) => "; run it from an elevated prompt (Run as administrator)",
        Some(NOT_INSTALLED) => "; the service is not installed (dmdns service install)",
        Some(NOT_FROM_SCM) => {
            "; `dmdns service run` is started by the Service Control Manager only: run `dmdns` \
             for the hub in this console"
        }
        Some(MARKED_FOR_DELETE) => {
            "; the service is marked for deletion: close the Services list and every tool \
             holding it, then try again"
        }
        _ => "",
    };
    format!("{what}: {text}{hint}")
}

/// `status`'s exit code: 0 running, 3 installed and not running, 4 not
/// installed (as an LSB init script's status).
pub fn status_exit(installed: bool, running: bool) -> u8 {
    match (installed, running) {
        (false, _) => 4,
        (true, true) => 0,
        (true, false) => 3,
    }
}

/// The refusal off Windows.
pub fn refusal(cmd: &Command) -> String {
    format!(
        "dmdns: `service` ({cmd:?}) is the Windows service; on Linux run dmdns under systemd \
         (tools/linux/dmdns.service)"
    )
}

/// `dmdns service ...` off Windows: the refusal on stderr, exit 2.
pub fn refuse(cmd: Command) -> u8 {
    eprintln!("{}", refusal(&cmd));
    2
}
