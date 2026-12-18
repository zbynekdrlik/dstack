// SPDX-License-Identifier: MIT OR Apache-2.0

//! The PC's mDNS hub in dtray (dstack #612, the ROZHODNUTÉ of 17.12.2026:
//! dtray deploys and shows `dmdns`, owner 8.12.2026: every dstack app
//! ships with dtray). One line says what the hub does ([`shown`]: running
//! and its version, its links and its first problem; stopped; not
//! installed), and one action installs or updates it from the `dmdns`
//! shipped next to dtray ([`installer_next_to`]): on Windows `dmdns.exe
//! service install` run as administrator (UAC asks; never a silent
//! install), on Linux the commands copied for a root shell
//! ([`linux_commands`]; dtray elevates nothing on Linux). No `dmdns` next
//! to dtray: no action. On Windows the install is offered only when dtray
//! and that `dmdns.exe` sit under Program Files ([`elevation`], dasio's
//! `may_elevate` rule): a `dmdns.exe` in a folder its user can write is
//! never run as administrator; the line then says why instead.
//!
//! What dtray reads: the hub's rig-service status on 127.0.0.1
//! ([`STATUS_AT`], `GET /api/status`, [`read_status`]), served by the
//! Windows service and the systemd unit since v0.6.306; on Windows also
//! the service's state from the Service Control Manager ([`Service`]), so
//! a stopped, an uninstalled and an older hub (no status API) tell apart.
//! Never a connection to the hub's link port (18699): the hub would log
//! every such probe as a refused link. Each device's own `mdns_via` is
//! its row's ([`crate::model`]).
//!
//! Pure but [`read_status`] (one loopback HTTP request, tested against a
//! listener of the test's own).

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::model::Colour;

/// Where dtray reads the hub's status: loopback, the service's API port.
pub const STATUS_AT: SocketAddrV4 =
    SocketAddrV4::new(Ipv4Addr::LOCALHOST, dstack::announce::link::API_PORT);

/// How long a status read may take (connect, then the answer).
pub const READ_WAIT: Duration = Duration::from_millis(300);

/// The hub is read again every this many ticks (a tick is a second).
pub const EVERY_TICKS: u32 = 5;

/// The action's text (the panel's button; on Linux its menu item copies
/// the commands instead: [`LINUX_ACTION`]).
pub const ACTION: &str = "Install or update the mDNS hub";

/// The Linux menu item's text.
pub const LINUX_ACTION: &str = "Copy the mDNS hub's install commands";

/// The arguments the elevated `dmdns.exe` runs with (the Windows service's
/// install: the binary copied to Program Files, the service created or
/// updated, its status API on 0.0.0.0:8712).
pub const INSTALL_ARGS: &str = "service install";

/// How long dtray waits for the elevated install (it stops, copies, starts
/// and waits out pending states up to 15 s each).
pub const INSTALL_WAIT: Duration = Duration::from_secs(120);

/// The Windows service's name (`dstack::announce::link::service::NAME`).
pub const SERVICE: &str = "dmdns";

/// The hub's binary's file name on this OS.
pub fn binary_name() -> &'static str {
    if cfg!(windows) { "dmdns.exe" } else { "dmdns" }
}

/// What the Service Control Manager says of the hub's service (Windows).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Service {
    Running,
    Stopped,
    /// Starting, stopping, pausing or paused.
    Pending,
    NotInstalled,
    /// The state could not be read: why.
    Unread(String),
}

/// The SCM's read (`Ok(None)`: no such service; else its
/// `dwCurrentState`) as a [`Service`].
pub fn service_of(read: Result<Option<u32>, String>) -> Service {
    match read {
        Ok(None) => Service::NotInstalled,
        // SERVICE_STOPPED 1, SERVICE_RUNNING 4; 2, 3, 5, 6 and 7 are the
        // pending and paused states.
        Ok(Some(1)) => Service::Stopped,
        Ok(Some(4)) => Service::Running,
        Ok(Some(_)) => Service::Pending,
        Err(why) => Service::Unread(why),
    }
}

/// What dtray saw of the hub at one read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// The status's JSON text, or why it was not read.
    pub status: Result<String, String>,
    /// The service's state (Windows); `None` where dtray reads none.
    pub service: Option<Service>,
    /// The `dmdns` next to dtray, when there is one.
    pub installer: Option<PathBuf>,
    /// Why that `dmdns` may not be run as administrator ([`elevation`]:
    /// not in an admin-only folder, Windows); `None` when it may, or where
    /// dtray runs nothing elevated (Linux copies the commands).
    pub refused: Option<String>,
}

/// Whether the `dmdns` at `installer` may be run as administrator: only
/// from under `program_files` (dasio's rule, [`crate::dasio::may_elevate`]:
/// an admin-only folder; a `dmdns.exe` anywhere its user can write could
/// be swapped by another program of that user and then run elevated).
/// `dtray` is the program beside it, checked the same way. Why not, in the
/// hub's words.
pub fn elevation(
    dtray: &Path,
    installer: &Path,
    program_files: Option<&Path>,
) -> Result<(), String> {
    for exe in [dtray, installer] {
        if crate::dasio::may_elevate(exe, program_files).is_err() {
            let folder = exe.parent().unwrap_or(exe);
            return Err(match program_files.filter(|p| !p.as_os_str().is_empty()) {
                Some(base) => format!(
                    "installed only from a dtray under {} (this one runs from {}, a folder \
                     its user can write)",
                    base.display(),
                    folder.display()
                ),
                None => "the Program Files folder is not known".to_string(),
            });
        }
    }
    Ok(())
}

/// What the panel and the menu show of the hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    /// `mDNS hub: ...`.
    pub line: String,
    pub colour: Colour,
    /// The install action is offered.
    pub install: bool,
}

impl Default for Shown {
    /// Before the first read.
    fn default() -> Self {
        Shown {
            line: "mDNS hub: not read yet".to_string(),
            colour: Colour::Grey,
            install: false,
        }
    }
}

/// The parts of the hub's status dtray reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub app: String,
    pub version: String,
    /// `ok`, `warn` or `bad` (anything else reads as `bad`).
    pub health: String,
    /// The hub's own line (its links and its first problem).
    pub line: String,
    /// The linked addresses (`addresses`, v0.6.308; an entry that is no
    /// IPv4 address is left out).
    pub addresses: Vec<Ipv4Addr>,
}

/// The status's JSON text read; why not, when it is no object with an
/// `app`.
pub fn status_of(text: &str) -> Result<Status, String> {
    let v: Value =
        serde_json::from_str(text).map_err(|e| format!("the status is not JSON ({e})"))?;
    let word = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    Ok(Status {
        app: word("app").ok_or("the status names no app")?,
        version: word("version").unwrap_or_else(|| "?".to_string()),
        health: word("health").unwrap_or_else(|| "bad".to_string()),
        line: word("line").unwrap_or_default(),
        addresses: v
            .get("addresses")
            .and_then(Value::as_array)
            .map(|all| {
                all.iter()
                    .filter_map(|a| a.as_str()?.parse().ok())
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// The addresses the hub serves this PC's devices on, from the status read
/// `status` (dstack #612): dtray's discovery goes through the hub there
/// ([`crate::discover::Scanner`]). None when the status is not the hub's
/// (`app` `dmdns`) or names none (no device linked, a hub before
/// v0.6.308).
pub fn linked(status: &Result<String, String>) -> Vec<Ipv4Addr> {
    status
        .as_deref()
        .ok()
        .and_then(|text| status_of(text).ok())
        .filter(|s| s.app == "dmdns")
        .map(|s| s.addresses)
        .unwrap_or_default()
}

/// The hub's line, its colour and whether the install is offered, from
/// what dtray saw; `ours` is dtray's version (the `dmdns` shipped with it).
pub fn shown(seen: &Seen, ours: &str) -> Shown {
    let mut s = read_line(seen, ours);
    if let (true, Some(why)) = (s.install, &seen.refused) {
        s.install = false;
        s.line = format!("{}; no install here: {why}", s.line);
    }
    s
}

/// [`shown`] before [`Seen::refused`]: the install wanted whenever a
/// `dmdns` lies next to dtray and the hub needs it.
fn read_line(seen: &Seen, ours: &str) -> Shown {
    let offer = seen.installer.is_some();
    let read = seen.status.as_deref().map_err(String::as_str);
    match read.map(status_of) {
        Ok(Ok(s)) if s.app == "dmdns" => {
            let colour = match s.health.as_str() {
                "ok" => Colour::Green,
                "warn" => Colour::Orange,
                _ => Colour::Red,
            };
            let line = if s.line.is_empty() {
                format!("mDNS hub: running v{}", s.version)
            } else {
                format!("mDNS hub: running v{}, {}", s.version, s.line)
            };
            Shown {
                line,
                colour,
                install: offer && older(&s.version, ours),
            }
        }
        Ok(Ok(s)) => Shown {
            line: format!("mDNS hub: {STATUS_AT} answers as {}, not dmdns", s.app),
            colour: Colour::Orange,
            install: offer,
        },
        Ok(Err(why)) => Shown {
            line: format!("mDNS hub: its status not read ({why})"),
            colour: Colour::Orange,
            install: offer,
        },
        Err(why) => unanswered(seen.service.as_ref(), why, offer),
    }
}

/// A version's numbers (`0.6.306` -> [0, 6, 306]); `None` when a part is
/// no number.
fn numbers(v: &str) -> Option<Vec<u64>> {
    v.split('.').map(|p| p.parse().ok()).collect()
}

/// Whether the running hub's `running` version is older than `ours` (the
/// `dmdns` next to dtray): an update is offered then, never a downgrade.
/// A version that does not read is older (an update fixes it).
pub fn older(running: &str, ours: &str) -> bool {
    match (numbers(running), numbers(ours)) {
        (Some(r), Some(o)) => r < o,
        _ => true,
    }
}

/// The line when the status API did not answer (`why`): by the service's
/// state where dtray reads it.
fn unanswered(service: Option<&Service>, why: &str, offer: bool) -> Shown {
    let (line, colour, install) = match service {
        Some(Service::Running) => (
            format!("mDNS hub: running, no status on {STATUS_AT} ({why}): older than v0.6.306?"),
            Colour::Orange,
            offer,
        ),
        Some(Service::Pending) => (
            "mDNS hub: starting or stopping".to_string(),
            Colour::Orange,
            false,
        ),
        Some(Service::Stopped) => (
            "mDNS hub: installed, stopped: the devices linked to it are off the network"
                .to_string(),
            Colour::Red,
            offer,
        ),
        Some(Service::NotInstalled) => (
            "mDNS hub: not installed (each app runs its own mDNS)".to_string(),
            Colour::Grey,
            offer,
        ),
        Some(Service::Unread(e)) => (
            format!("mDNS hub: no status ({why}), its service not read ({e})"),
            Colour::Orange,
            offer,
        ),
        None => (
            format!("mDNS hub: not running (no status on {STATUS_AT})"),
            Colour::Grey,
            offer,
        ),
    };
    Shown {
        line,
        colour,
        install,
    }
}

/// Whether the hub is read at `tick` (last read at `last`): at once, then
/// every [`EVERY_TICKS`].
pub fn due(last: Option<u32>, tick: u32) -> bool {
    last.is_none_or(|l| tick.wrapping_sub(l) >= EVERY_TICKS)
}

/// The `dmdns` next to the program `exe` (dtray), when it is there.
pub fn installer_next_to(exe: &Path) -> Option<PathBuf> {
    let candidate = exe.with_file_name(binary_name());
    candidate.is_file().then_some(candidate)
}

/// What a Windows install's run says: its exit code, or why it did not
/// run (UAC declined, not started, not ended in time).
pub fn install_result(ran: &Result<u32, String>) -> String {
    match ran {
        Ok(0) => "dtray: the mDNS hub (dmdns) is installed and running. Restart this PC's \
                  dstack apps once, so each links to it (an app started before it keeps its \
                  own mDNS)."
            .to_string(),
        Ok(code) => format!(
            "dtray: `dmdns service install` failed (exit {code}): its log is \
             C:\\ProgramData\\dstack\\dmdns\\dmdns.log; `dmdns service status` in an elevated \
             prompt names the state"
        ),
        Err(why) => format!("dtray: the mDNS hub was not installed: {why}"),
    }
}

/// `p` in single quotes for a POSIX shell.
fn quoted(p: &Path) -> String {
    format!("'{}'", p.display().to_string().replace('\'', r"'\''"))
}

/// The root shell's commands that install or update the hub from the
/// `dmdns` at `binary` (Linux): its systemd unit from beside it when
/// there (`dmdns.service`, the release asset), else the release's own.
pub fn linux_commands(binary: &Path, unit_beside: bool, version: &str) -> String {
    let unit = if unit_beside {
        // A Linux path, built with '/' whatever OS dtray was built for:
        // `Path::with_file_name` joins with '\\' on Windows.
        let text = binary.to_string_lossy();
        let unit = match text.rsplit_once('/') {
            Some((dir, _)) => format!("{dir}/dmdns.service"),
            None => "dmdns.service".to_string(),
        };
        quoted(Path::new(&unit))
    } else {
        "/tmp/dmdns.service".to_string()
    };
    let mut lines = Vec::new();
    if !unit_beside {
        lines.push(format!(
            "curl -fsSL -o /tmp/dmdns.service \
             https://github.com/zbynekdrlik/dstack/releases/download/v{version}/dmdns.service"
        ));
    }
    lines.push(format!(
        "sudo install -m 0755 {} /usr/local/bin/dmdns",
        quoted(binary)
    ));
    lines.push(format!(
        "sudo install -m 0644 {unit} /etc/systemd/system/dmdns.service"
    ));
    lines.push("sudo systemctl daemon-reload".to_string());
    lines.push("sudo systemctl enable dmdns".to_string());
    lines.push("sudo systemctl restart dmdns".to_string());
    lines.join("\n") + "\n"
}

/// The body of an HTTP response, when its status is 200.
pub fn body_of(response: &str) -> Result<&str, String> {
    let (head, body) = response.split_once("\r\n\r\n").ok_or("no HTTP response")?;
    let status = head.lines().next().unwrap_or("");
    let mut words = status.split_whitespace();
    match (words.next(), words.next()) {
        (Some(v), Some("200")) if v.starts_with("HTTP/1.") => Ok(body),
        _ => Err(format!("answered {status:?}")),
    }
}

/// The hub's status read from `at` (`GET /api/status`, one connection,
/// `wait` for the connection and again for the answer): its JSON text,
/// or why not.
pub fn read_status(at: SocketAddr, wait: Duration) -> Result<String, String> {
    let mut s = TcpStream::connect_timeout(&at, wait).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(wait)).map_err(|e| e.to_string())?;
    s.set_write_timeout(Some(wait)).map_err(|e| e.to_string())?;
    s.write_all(b"GET /api/status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    s.take(64 * 1024)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&buf);
    body_of(&text).map(str::to_string)
}

#[cfg(test)]
mod tests;
