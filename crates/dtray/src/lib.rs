// SPDX-License-Identifier: MIT OR Apache-2.0

//! dtray: one tray icon per PC for every dstack device living there
//! (dlink apps, dasio, dstack-dev), dstack #104. It reads; it writes only
//! what its menu chooses: a device's latency, an app's output (dstack
//! #139: dlisten; [`output`], sent as the app's own command), and the RX
//! subscriptions the PC's switch file names (dstack #210; [`switches`]).
//!
//! - [`discover`]: the devices on this PC. mDNS discovery on each of the
//!   PC's own IPv4 addresses keeps the ARC records that sit on one of them
//!   and carry the local status port (`dstack_ctl`,
//!   [`dstack::announce::STATUS_PORT_KEY`]); only our devices have it.
//! - [`probe`]: one `status` request to a device's local endpoint on
//!   127.0.0.1 ([`dstack::ctl::local`]), its JSON line back: the stack's
//!   own client ([`dstack::ctl::probe`]), which a device's traffic watch
//!   also reads its neighbours with (dstack #203).
//! - [`expected`]: the devices this PC should have, one registration file
//!   each in a folder its installers write.
//! - [`far`]: dsend's far senders (dstack #543), which have no Dante device:
//!   their status files in dsend's state folder, one line each.
//! - [`hub`]: the PC's mDNS hub (`dmdns`, dstack #612): its line from its
//!   status API (and the Windows service's state), and the install or
//!   update from the `dmdns` next to dtray.
//! - [`model`]: the readings as the tray shows them: a colour, a tooltip
//!   and a line per device ([`model::Tracker`]), the app's own part of the
//!   status (`app`: its `line` and `state`) and the expected devices not
//!   running included.
//! - [`latency`]: a device's latency menu from its ARC settings.
//! - [`arc`]: one exchange with a local device's ARC (the menu's settings
//!   reads and latency writes).
//! - [`menu`]: the tray menu's decisions (when to read settings, when to
//!   build the menu again, whether a choice writes).
//! - [`set`]: `dtray --set-latency`, the menu's latency write from the
//!   command line.
//! - [`output`]: an app's Output menu from its status part, and the
//!   request a choice sends.
//! - [`panel`]: the panel either mouse button on the icon opens on Windows
//!   (dstack #507): where it goes (next to the icon, inside the work area
//!   of the icon's monitor, scrolling when taller) and its rows (each
//!   device; an app's output, its warning and its one Output picker), and
//!   since the one click model (dstack #565) everything the native menu
//!   had ([`panel::content`]: latency, switches, dasio settings, start at
//!   sign-in, Copy status, Quit). The window itself is the binary's
//!   Windows glue; the icon has no native menu on Windows (Linux keeps
//!   its menu: AppIndicator shows only a menu).
//! - [`switches`]: the PC's source switches: a receiver's RX channels
//!   moved between the sources a local file names, read back after.
//! - [`cli`]: the command-line modes, run by the same code in both
//!   programs (`dtray` and `dtray-cli`).
//! - [`dasio`]: dasio's instance settings (dstack #246): the settings
//!   window's lists, changes, plan, apply steps and verdict, the config
//!   edit that keeps the file's comments, and the elevated helper's write
//!   (`dtray-cli --dasio-apply`). The window itself is the binary's
//!   Windows glue (`dtray --settings`, or "dasio settings…" in the tray's
//!   menu).
//! - [`icon`]: the icon's pixels in a colour.
//! - [`desktop`]: the Linux desktop's files (the single-instance lock, the
//!   autostart entry and its text).
//!
//! The binary shows them as a tray icon on Windows and Linux, prints them
//! once with `dtray --print` on every platform, sets or removes its own
//! start at logon with `dtray --autostart on|off` (Windows and Linux), and
//! sets a device's latency as its menu does with
//! `dtray --set-latency <device> <ms>` on every platform (a PC with no
//! usable display, a script's check; [`set`]), and chooses a switch's
//! source as its menu does with `dtray --switch <label> <source>`
//! ([`switches::set`]).
//!
//! On Windows `dtray.exe` is a GUI-subsystem program: a console does not
//! wait for it, and PowerShell's `&` neither waits nor sets
//! `$LASTEXITCODE` unless it captures the output; in a shell whose output
//! is a pipe (a remote shell, CI) the lines are lost. The second program,
//! `dtray-cli` (dstack #218), is a console program on every platform with
//! the same command-line modes ([`cli`]) and no tray: scripts and
//! automation call it, `& dtray-cli.exe --set-latency <device> 2` gives
//! the lines and `$LASTEXITCODE`. Its `--autostart` runs the tray program
//! beside it ([`cli::tray_program`]), so the start at logon names the tray.
//! An installer may still start the tray program itself with
//! `Start-Process dtray.exe -ArgumentList '--autostart','on' -Wait -PassThru`
//! and read the returned process's `ExitCode` (dasio's installer).

use std::path::{Path, PathBuf};

pub mod arc;
pub mod cli;
pub mod dasio;
#[cfg(unix)]
pub mod desktop;
pub mod discover;
pub mod expected;
pub mod far;
pub mod hub;
pub mod icon;
pub mod latency;
pub mod menu;
pub mod model;
pub mod output;
pub mod panel;
pub use dstack::ctl::probe;
pub mod retry;
pub mod set;
pub mod switches;
pub mod usage;
#[cfg(windows)]
pub mod usage_win;

/// What the command line asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// The tray icon (Windows and Linux).
    Tray,
    /// One discovery pass, the view printed to stdout.
    Print,
    /// Start the tray at the user's logon (`true`) or not (`false`)
    /// (Windows and Linux).
    Autostart(bool),
    /// The version line on stdout ([`version_line`]).
    Version,
    /// Set the latency of the local device named `device` to the value
    /// `ms` names, as its menu does ([`set::latency()`]).
    SetLatency { device: String, ms: String },
    /// Choose the source labelled `source` on the switch labelled
    /// `label` of the PC's switch file, as its menu does
    /// ([`switches::set`]).
    Switch { label: String, source: String },
    /// The dasio settings window alone, without the tray (dstack #246;
    /// Windows, dtray only).
    Settings,
    /// The settings window's elevated helper (dstack #246): write the
    /// config file `file` (a staged copy) as dasio instance `instance`'s
    /// and restart its service ([`dasio::apply_staged`]).
    DasioApply { instance: String, file: String },
    /// Every control's use from the record (dstack #579,
    /// [`usage::summary`]): a table, or JSON with `json`.
    Usage { json: bool },
}

/// dtray's version as one line: the dstack release it was built from
/// (the tray's menu shows the same; `dtray --version`, `--print`).
pub fn version_line() -> String {
    format!("dtray {}", env!("CARGO_PKG_VERSION"))
}

/// The client name this program states in its status requests (dstack
/// #321, [`probe::status_as`]): `dtray` unless the program set another
/// ([`set_client`]).
pub fn client() -> &'static str {
    CLIENT.get().copied().unwrap_or("dtray")
}

/// Sets the client name of [`client`], once, before the first read
/// (dtray-cli states `dtray-cli`); a later call changes nothing.
pub fn set_client(name: &'static str) {
    let _first = CLIENT.set(name);
}

static CLIENT: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// The usage line.
pub const USAGE: &str = "usage: dtray [--print | --version | --settings | --autostart on|off | --set-latency <device> <ms> | --switch <label> <source> | --dasio-apply <instance> <file> | --usage [--json]]";

/// The mode of the arguments after the program's name: none for the tray,
/// `--print` to print once, `--settings` for the dasio settings window,
/// `--autostart on` or `off`,
/// `--set-latency <device> <ms>`, `--switch <label> <source>`,
/// `--dasio-apply <instance> <file>`; anything
/// else is the usage error.
pub fn mode_of<I: IntoIterator<Item = String>>(args: I) -> Result<Mode, &'static str> {
    let args: Vec<String> = args.into_iter().collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] => Ok(Mode::Tray),
        ["--print"] => Ok(Mode::Print),
        ["--version"] => Ok(Mode::Version),
        ["--settings"] => Ok(Mode::Settings),
        ["--autostart", "on"] => Ok(Mode::Autostart(true)),
        ["--autostart", "off"] => Ok(Mode::Autostart(false)),
        ["--set-latency", device, ms] => Ok(Mode::SetLatency {
            device: device.to_string(),
            ms: ms.to_string(),
        }),
        ["--switch", label, source] => Ok(Mode::Switch {
            label: label.to_string(),
            source: source.to_string(),
        }),
        ["--dasio-apply", instance, file] => Ok(Mode::DasioApply {
            instance: instance.to_string(),
            file: file.to_string(),
        }),
        ["--usage"] => Ok(Mode::Usage { json: false }),
        ["--usage", "--json"] => Ok(Mode::Usage { json: true }),
        _ => Err(USAGE),
    }
}

/// Whether `mode` (`None`: a usage error) prints to the shell that started
/// dtray: every command-line mode does, the tray does not. On Windows,
/// where dtray.exe is a GUI-subsystem program with no console of its own,
/// such a mode attaches to its parent's console, so its lines and exit
/// code reach that shell (dstack #213); the tray and the settings window
/// open none.
pub fn wants_console(mode: Option<&Mode>) -> bool {
    !matches!(mode, Some(Mode::Tray | Mode::Settings))
}

/// The name of dtray's value under the user's
/// `Software\Microsoft\Windows\CurrentVersion\Run` key.
pub const RUN_VALUE_NAME: &str = "dtray";

/// The Run value's text for the program at `exe`: the path in double
/// quotes, so a path with spaces starts as one program; `None` for a path
/// that is not valid Unicode (never a lossy, wrong path).
pub fn run_value(exe: &Path) -> Option<String> {
    exe.to_str().map(|p| format!("\"{p}\""))
}

/// The tray's log file on Windows (dstack #571): `dtray.log` in
/// `dstack\dtray` under the user's local app data (`LOCALAPPDATA`,
/// `local_app_data`), or under the temp folder (`temp`) when it is unset or
/// empty, beside dsend's `dstack\dsend`. The tray is a GUI-subsystem
/// program with no console, so its log goes there (rotated as dlisten's
/// and dsend's, [`dlink::logfile`]).
pub fn tray_log_for(local_app_data: Option<std::ffi::OsString>, temp: PathBuf) -> PathBuf {
    local_app_data
        .filter(|d| !d.is_empty())
        .map_or(temp, PathBuf::from)
        .join("dstack")
        .join("dtray")
        .join("dtray.log")
}

#[cfg(test)]
mod tests;
