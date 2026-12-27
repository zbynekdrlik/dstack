// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! `dmdns` as a Windows service (dstack #612): `dmdns service install`
//! copies the binary to [`install_path`] (`%ProgramFiles%\dstack`, which
//! only administrators can write: the service's binary must not be one a
//! user can swap) and puts it under the Service Control Manager as
//! service [`NAME`] (account [`ACCOUNT`], started at boot, restarted
//! after a failure ([`RESTARTS`]), its own unrestricted service SID for
//! the Dante-leg group's firewall rule) and lets UDP in for it through the
//! Windows firewall ([`RULE`]), `uninstall` removes both, `status` reads
//! the service, and `run` is the command line the SCM starts.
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
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use tracing::{error, info};

use std::net::SocketAddr;

use super::cli::{Asked, Options, asked, options};
use super::hub::Hub;
use super::{API, PORT};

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
/// The SCM's failure actions: a restart this long after the first, the
/// second and every later failure (the SCM repeats the last). Spaced, so
/// a hub that cannot serve (its port taken) is not restarted every second
/// for ever.
pub const RESTARTS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(10),
    Duration::from_secs(60),
];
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
/// How long `install` and `uninstall` wait for the service to leave a
/// pending state, or to run or stop.
pub const STATE_WAIT: Duration = Duration::from_secs(15);
/// The installed binary's name, in [`install_path`]'s folder.
pub const EXE_NAME: &str = "dmdns.exe";

/// What `dmdns service ...` asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Create the service, or update an existing one's config, and start
    /// it when it is not running.
    /// The options it names; [`install_options`] fills in the rest.
    Install(Asked),
    /// Stop and remove it (nothing to remove is no error).
    Uninstall,
    /// Read its state and config.
    Status,
    /// The SCM's start of the service (never from a console): what its
    /// command line says, no API without `--api` (an older install's).
    Run(Options),
}

/// The usage text.
pub const USAGE: &str = "dmdns service install [--port <port>] [--api <ip:port>|off] \
     [--machine <name>] | uninstall | status | run [...]: dmdns as the Windows service `dmdns` \
     (install, uninstall: an elevated prompt; its status API on 0.0.0.0:8712 unless --api says \
     otherwise, an update keeps the installed options it does not name; run: started by the \
     Service Control Manager)";

/// `dmdns service`'s arguments (the words after `service`) read.
pub fn parse(args: &[String]) -> Result<Command, String> {
    let (word, rest) = args
        .split_first()
        .ok_or_else(|| "service needs install, uninstall, status or run".to_string())?;
    match word.as_str() {
        "install" => asked(rest).map(Command::Install),
        "run" => options(rest, None).map(Command::Run),
        "uninstall" | "status" if !rest.is_empty() => {
            Err(format!("service {word} takes no argument, got {rest:?}"))
        }
        "uninstall" => Ok(Command::Uninstall),
        "status" => Ok(Command::Status),
        other => Err(format!("unknown service command {other:?}")),
    }
}

/// The options an install that names `asked` runs the service with: the
/// ones it does not name keep the installed service's (dstack #612: an
/// update that forgot `--machine` lost the PC's name). `held` is that
/// service's command line, as the SCM gives it, `None` for a first install.
/// A first install, and an older one's command with no `--api`, get the API
/// on [`super::API`]. A command that cannot be read is an error.
pub fn install_options(asked: &Asked, held: Option<&str>) -> Result<Options, String> {
    let fresh = Options::with_api(Some(SocketAddr::V4(API)));
    let base = match held {
        None => fresh,
        Some(line) => held_options(line)
            .map_err(|e| {
                format!(
                    "the installed service's command line {line:?} is not read ({e}); nothing \
                     changed: run `dmdns service uninstall`, then install with its options"
                )
            })?
            .over(fresh),
    };
    Ok(asked.over(base))
}

/// The options the installed service's command line `line` names.
fn held_options(line: &str) -> Result<Asked, String> {
    let words = words(line)?;
    match words.get(1..3) {
        Some([a, b]) if a == "service" && b == "run" => asked(&words[3..]),
        _ => Err("it does not run `service run`".to_string()),
    }
}

/// A Windows command line's words: split at spaces outside double quotes,
/// a `\"` a quote of the word itself.
fn words(line: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'"') => {
                chars.next();
                word.get_or_insert_default().push('"');
            }
            '"' => {
                quoted = !quoted;
                word.get_or_insert_default();
            }
            ' ' if !quoted => out.extend(word.take()),
            c => word.get_or_insert_default().push(c),
        }
    }
    if quoted {
        return Err("a quote is not closed".to_string());
    }
    out.extend(word);
    Ok(out)
}

/// The arguments the SCM starts `dmdns` with (after its quoted path): the
/// port only when it is not [`PORT`], the API (`--api`, so `sc qc` shows
/// where the status is served, or `off`) and the machine's name when set.
pub fn launch_args(o: &Options) -> Vec<String> {
    let mut args = vec!["service".to_string(), "run".to_string()];
    if o.port != PORT {
        args.push("--port".to_string());
        args.push(o.port.to_string());
    }
    // `off` is written too: an update must tell it from an older install's
    // command, which names no API ([`install_options`]).
    args.push("--api".to_string());
    args.push(o.api.map_or("off".to_string(), |a| a.to_string()));
    if let Some(m) = &o.machine {
        args.push("--machine".to_string());
        args.push(m.clone());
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

/// The config of a service run with the options `o`.
pub fn config(o: &Options) -> Config {
    Config {
        name: NAME,
        display_name: DISPLAY_NAME,
        description: DESCRIPTION,
        account: ACCOUNT,
        auto_start: true,
        launch: launch_args(o),
        restarts: RESTARTS.to_vec(),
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

/// Where `install` puts the service's binary:
/// `<ProgramFiles>\dstack\dmdns.exe` (`program_files` the `ProgramFiles`
/// variable; `C:\Program Files` when it is unset or empty).
pub fn install_path(program_files: Option<OsString>) -> PathBuf {
    program_files
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"))
        .join("dstack")
        .join(EXE_NAME)
}

/// Where the binary `install` runs from stands against [`install_path`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// It is the installed binary itself.
    Installed,
    /// The installed binary has the same bytes: nothing to copy.
    Current,
    /// The installed binary is missing or differs: copy it over.
    Copy,
}

/// Where `running` stands against `target` (paths compared without case,
/// as Windows does; `same_bytes` whether the two files hold the same
/// bytes, [`files_equal`]).
pub fn place(running: &Path, target: &Path, same_bytes: bool) -> Place {
    let same_path = running
        .to_string_lossy()
        .eq_ignore_ascii_case(&target.to_string_lossy());
    match (same_path, same_bytes) {
        (true, _) => Place::Installed,
        (false, true) => Place::Current,
        (false, false) => Place::Copy,
    }
}

/// Whether `a` and `b` hold the same bytes; a missing `b` is `false`.
pub fn files_equal(a: &Path, b: &Path) -> io::Result<bool> {
    let theirs = match std::fs::read(b) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    Ok(std::fs::read(a)? == theirs)
}

/// `path` with `suffix` after its whole name (`dmdns.exe.new`).
pub fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Copies `src` to `copy` (its folder created), a file beside the
/// installed binary for [`replace`]: the installed one is not touched, so
/// the service still runs meanwhile. A failed copy leaves no cut file.
pub fn stage(src: &Path, copy: &Path) -> io::Result<()> {
    if let Some(dir) = copy.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::copy(src, copy).map(|_| ()).inspect_err(|_| {
        // The copy's error is the one to report.
        let _ = std::fs::remove_file(copy);
    })
}

/// How long [`replace`] waits between two tries.
const REPLACE_EVERY: Duration = Duration::from_millis(50);

/// Whether a rename over a program was refused because the file is still
/// in use: ERROR_ACCESS_DENIED (a running program) or
/// ERROR_SHARING_VIOLATION (a file held open).
fn in_use(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(5 | 32))
}

/// Puts the staged `new` at `dst` by a rename, so `dst` is always a whole
/// binary. The SCM reports a service stopped before its process has ended
/// (dstack #612), so a refusal of a file in use is tried again for at most
/// `within`. A failure removes `new`.
pub fn replace(new: &Path, dst: &Path, within: Duration) -> io::Result<()> {
    replace_with(new, within, || std::fs::rename(new, dst))
}

/// [`replace`] with its rename.
pub fn replace_with(
    new: &Path,
    within: Duration,
    mut rename: impl FnMut() -> io::Result<()>,
) -> io::Result<()> {
    let started = Instant::now();
    loop {
        match rename() {
            Ok(()) => return Ok(()),
            Err(e) if in_use(&e) && within.checked_sub(started.elapsed()).is_some() => {
                std::thread::sleep(REPLACE_EVERY);
            }
            Err(e) => {
                // The rename's error is the one to report.
                let _ = std::fs::remove_file(new);
                return Err(e);
            }
        }
    }
}

/// The SCM's state of a service, as `install` and `uninstall` read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    Stopped,
    Running,
    Paused,
    /// Starting, stopping, pausing or continuing: no control is taken
    /// (a stop or start then fails with 1061 or 1056).
    Pending,
}

/// Whether a stop or start may be asked in `seen`: not while pending.
pub fn steady(seen: Seen) -> bool {
    seen != Seen::Pending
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

/// The inbound firewall rule's name ([`allow_args`], [`disallow_args`]).
pub const RULE: &str = "dstack mDNS hub (dmdns) UDP in";

/// `netsh`'s arguments that let UDP in for the installed binary `exe`
/// (dstack #612): Windows' firewall as shipped drops what comes in for a
/// program without a rule, so the questions for this PC's devices.
pub fn allow_args(exe: &Path) -> Vec<OsString> {
    let mut program = OsString::from("program=");
    program.push(exe);
    let mut args = rule_args("add");
    args.extend([
        "dir=in".into(),
        "action=allow".into(),
        program,
        "protocol=UDP".into(),
        "profile=any".into(),
        "enable=yes".into(),
    ]);
    args
}

/// `netsh`'s arguments that remove every rule named [`RULE`] (it fails
/// when there is none).
pub fn disallow_args() -> Vec<OsString> {
    rule_args("delete")
}

/// `netsh advfirewall firewall <verb> rule name=<`[`RULE`]`>`.
fn rule_args(verb: &str) -> Vec<OsString> {
    vec![
        "advfirewall".into(),
        "firewall".into(),
        verb.into(),
        "rule".into(),
        format!("name={RULE}").into(),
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

/// What a failed step did: managing the service (the SCM's database,
/// the program folder: an administrator's) or starting it (the service's
/// own account ran it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Manage,
    Start,
}

/// Win32 errors a service command names with what to do.
const ACCESS_DENIED: i32 = 5;
const NOT_INSTALLED: i32 = 1060;
const NOT_FROM_SCM: i32 = 1063;
const MARKED_FOR_DELETE: i32 = 1072;

/// The error text of `what` failing with the OS's `text` (its Win32 code
/// `code`) in a step that did `act`, with what to do for the codes a user
/// meets. Access denied at a start is the service's account refused (its
/// binary or a folder), never a missing elevation.
pub fn explain(act: Act, what: &str, code: Option<i32>, text: &str) -> String {
    let hint = match (act, code) {
        (Act::Start, Some(ACCESS_DENIED)) => {
            "; the service's account (LocalService) was refused: read the service's log and \
             the rights of its binary's folder"
        }
        (Act::Start, _) => "",
        (_, Some(ACCESS_DENIED)) => "; run it from an elevated prompt (Run as administrator)",
        (_, Some(NOT_INSTALLED)) => "; the service is not installed (dmdns service install)",
        (_, Some(NOT_FROM_SCM)) => {
            "; `dmdns service run` is started by the Service Control Manager only: run `dmdns` \
             for the hub in this console"
        }
        (_, Some(MARKED_FOR_DELETE)) => {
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
