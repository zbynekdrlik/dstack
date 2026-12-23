// SPDX-License-Identifier: MIT OR Apache-2.0

//! A program of its own: its filters block every program but this one on
//! 127.0.0.1 while they hold.
//!
//! dleg's WFP calls on a real Windows (dstack #629), on the loopback
//! interface: a trial (a dynamic session) and a persistent install of
//! the plan approving this test binary only, each read back, a foreign
//! program's bind refused while they hold and allowed after, and its
//! traffic elsewhere untouched meanwhile. The hosted
//! runner's process is elevated (the Base Filtering Engine needs it). The
//! filters block TCP and UDP on 127.0.0.1 for every other program for a
//! few seconds, and cargo runs one test
//! binary at a time, and the persistent install is removed on any exit of
//! the test (a guard). Windows only (an empty binary elsewhere).
#![cfg(windows)]

use std::io::{BufRead, BufReader};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::process::{Command, Stdio};
use std::time::Duration;

use dstack::host::leg_allow::cli::Os;
use dstack::host::leg_allow::windows::Wfp;
use dstack::host::leg_allow::{Leg, compare, held_by_trial, plan};

const LO: Ipv4Addr = Ipv4Addr::LOCALHOST;

/// This test binary's path as the list holds it.
fn me() -> String {
    std::env::current_exe()
        .expect("the test binary's path")
        .to_string_lossy()
        .to_lowercase()
}

/// What another program (Windows PowerShell) gets from `script`, a line of
/// socket calls: `ok`, or `refused <code>`.
fn foreign(script: &str) -> String {
    let script = format!(
        "$ErrorActionPreference = 'Stop'; try {{ {script}; 'ok' }} catch {{ $e = $_.Exception; while ($e.InnerException) {{ $e = $e.InnerException }}; \"refused $($e.ErrorCode)\" }}"
    );
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .expect("powershell.exe runs");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .last()
        .unwrap_or("")
        .trim()
        .to_string()
}

/// A foreign program's UDP bind on 127.0.0.1:`port`.
fn foreign_binds(port: u16) -> String {
    foreign(&format!(
        "$u = [Net.Sockets.UdpClient]::new([Net.IPEndPoint]::new([Net.IPAddress]::Loopback, {port})); $u.Close()"
    ))
}

/// A foreign program's TCP connect to `to` from a socket it gave no
/// address: IPv4, or dual-mode.
fn foreign_connects(to: SocketAddr, dual: bool) -> String {
    let family = if dual { "" } else { "'InterNetwork', " };
    foreign(&format!(
        "$s = [Net.Sockets.Socket]::new({family}[Net.Sockets.SocketType]::Stream, [Net.Sockets.ProtocolType]::Tcp); $s.Connect([Net.IPAddress]::Parse('{}'), {}); $s.Close()",
        to.ip(),
        to.port()
    ))
}

/// An IPv4 host off this PC that takes TCP: the runner's own source of
/// jobs.
fn elsewhere() -> SocketAddr {
    "github.com:443"
        .to_socket_addrs()
        .expect("github.com's addresses")
        .find(|a| matches!(a.ip(), IpAddr::V4(_)))
        .expect("an IPv4 address of github.com")
}

/// `UdpClient`'s arguments for the leg's address and any port.
const NAMED: &str = "[Net.IPEndPoint]::new([Net.IPAddress]::Loopback, 0)";

/// Whether a datagram a foreign program sends from a socket bound with
/// `bind` (`UdpClient`'s arguments) arrives on the leg. The send itself
/// always succeeds (WFP drops it silently).
fn foreign_datagram_arrives(bind: &str) -> bool {
    let heard = UdpSocket::bind((LO, 0)).expect("an approved receiver on the leg");
    heard
        .set_read_timeout(Some(Duration::from_millis(500)))
        .expect("a read timeout");
    let port = heard.local_addr().expect("its address").port();
    let sent = foreign(&format!(
        "$u = [Net.Sockets.UdpClient]::new({bind}); [void]$u.Send([byte[]](1,2,3), 3, '127.0.0.1', {port}); $u.Close()"
    ));
    assert_eq!(sent, "ok", "a foreign program's send");
    heard.recv(&mut [0; 16]).is_ok()
}

/// The runner's own address off the leg: its default route's.
fn lan() -> Ipv4Addr {
    Wfp::new().way_out().expect("the runner's way out")
}

/// Whether a foreign program's TCP server on 0.0.0.0 takes our connect to
/// `ip`.
fn foreign_server_accepts(ip: Ipv4Addr) -> bool {
    let script = "$l = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Any, 0); $l.Start(); $l.LocalEndpoint.Port; for ($i = 0; $i -lt 60 -and -not $l.Pending(); $i++) { Start-Sleep -Milliseconds 50 }; $l.Pending(); $l.Stop()";
    let mut server = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .stdout(Stdio::piped())
        .spawn()
        .expect("powershell.exe runs");
    let mut said = BufReader::new(server.stdout.take().expect("its output")).lines();
    let mut line = || said.next().expect("a line").expect("text");
    let port: u16 = line().trim().parse().expect("the server's port");
    let ours = TcpStream::connect_timeout(&(ip, port).into(), Duration::from_secs(2));
    let took = line().trim() == "True";
    drop(ours);
    server.wait().expect("the server ends");
    took
}

/// While the filters hold on 127.0.0.1, a foreign program's sockets with
/// no address of their own reach every other network (resolume-snv,
/// 22.12.2026: each such connect was refused with 10013, whatever its
/// target), and the leg not at all.
fn only_the_leg_is_cut(elsewhere: SocketAddr, when: &str) {
    assert_eq!(foreign_connects(elsewhere, false), "ok", "IPv4, {when}");
    assert_eq!(foreign_connects(elsewhere, true), "ok", "dual-mode, {when}");
    assert_eq!(
        foreign("$u = [Net.Sockets.UdpClient]::new(0); $u.Close()"),
        "ok",
        "a UDP bind on 0.0.0.0, {when}"
    );

    let listener = TcpListener::bind((LO, 0)).expect("an approved listener on the leg");
    let leg = listener.local_addr().expect("its address");
    for dual in [false, true] {
        let got = foreign_connects(leg, dual);
        assert!(
            got.starts_with("refused"),
            "a connect to the leg from a socket with no address, dual-mode {dual}, {when}: {got}"
        );
    }
    assert!(
        !foreign_datagram_arrives("0"),
        "a datagram of a foreign socket on 0.0.0.0 reached the leg, {when}"
    );
    // Port 0 sets the wildcard flag for a named address too: that bind goes
    // through (resolume-snv, 22.12.2026), its traffic does not.
    assert!(
        !foreign_datagram_arrives(NAMED),
        "a datagram of a foreign socket on the leg's address, port 0, reached the leg, {when}"
    );

    let lan = lan();
    assert!(
        foreign_server_accepts(lan),
        "a foreign server on 0.0.0.0 refused a caller on {lan}, {when}"
    );
    assert!(
        !foreign_server_accepts(LO),
        "a foreign server on 0.0.0.0 took a caller on the leg, {when}"
    );
}

/// A free UDP port on 127.0.0.1 now.
fn free_port() -> u16 {
    UdpSocket::bind((LO, 0))
        .and_then(|s| s.local_addr())
        .expect("a loopback socket")
        .port()
}

/// Removes our filters when the test ends, a failure included.
struct Removed;

impl Drop for Removed {
    fn drop(&mut self) {
        let _ = Wfp::new().remove();
    }
}

#[test]
fn wfp_refuses_a_foreign_program_only_while_our_filters_hold() {
    let _removed = Removed;
    let mut wfp = Wfp::new();
    assert!(
        wfp.read().expect("our filters read").is_empty(),
        "a filter of ours was there before the test"
    );
    let luid = wfp.luid(LO).expect("the loopback interface's LUID");
    assert_ne!(luid, 0);

    // The gate's read sees this process on the address, by its path.
    let held = UdpSocket::bind((LO, 0)).expect("our own bind");
    let bound = wfp.bound(LO).expect("the processes on 127.0.0.1");
    let mine = bound
        .iter()
        .find(|b| b.pid == std::process::id())
        .unwrap_or_else(|| panic!("this process is not listed on 127.0.0.1: {bound:?}"));
    assert_eq!(mine.path.as_deref().map(str::to_lowercase), Some(me()));
    drop(held);

    let p = plan(LO, luid, &[me()]);
    let port = free_port();
    let elsewhere = elsewhere();
    assert_eq!(
        foreign_connects(elsewhere, false),
        "ok",
        "before any filter"
    );
    assert!(foreign_datagram_arrives(NAMED), "before any filter");
    assert_eq!(foreign_binds(port), "ok", "before any filter");

    // A trial: the filters hold while the session does.
    wfp.install(&p, false).expect("the trial's install");
    let read = wfp.read().expect("the trial read back");
    let problems = compare(&p, &read);
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(
        held_by_trial(&read),
        p.len(),
        "a trial's filters are not persistent"
    );
    UdpSocket::bind((LO, 0)).expect("an approved program binds on the leg");
    assert_eq!(foreign_binds(port), "refused 10013", "during the trial");
    only_the_leg_is_cut(elsewhere, "during the trial");
    wfp.end();
    assert!(wfp.read().expect("read after the trial").is_empty());
    assert_eq!(foreign_binds(port), "ok", "after the trial");

    // A persistent install: read back, refused, removed whole.
    wfp.install(&p, true).expect("the persistent install");
    let read = wfp.read().expect("the install read back");
    let problems = compare(&p, &read);
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(
        held_by_trial(&read),
        0,
        "an install's filters are persistent"
    );
    assert_eq!(foreign_binds(port), "refused 10013", "while installed");
    only_the_leg_is_cut(elsewhere, "while installed");
    // An install over an install replaces it.
    wfp.install(&p, true).expect("the install again");
    assert_eq!(wfp.read().expect("read again").len(), p.len());
    assert_eq!(wfp.remove().expect("the remove"), p.len());
    assert!(wfp.read().expect("read after the remove").is_empty());
    assert_eq!(foreign_binds(port), "ok", "after the remove");
}

/// The leg an install writes down for the devices' check, on this PC's
/// disk: written, read, cleared, cleared again.
#[test]
fn the_leg_is_written_down_and_cleared() {
    let mut os = Wfp::new();
    assert_eq!(
        os.recorded(),
        Ok(None),
        "a real install's leg is on this PC"
    );
    let leg = Leg { ip: LO, luid: 5 };
    os.record(Some(leg)).expect("written");
    let text = os.recorded().expect("read").expect("there");
    assert_eq!(Leg::parse(&text), Some(leg));
    for _ in 0..2 {
        os.record(None).expect("cleared");
        assert_eq!(os.recorded(), Ok(None));
    }
}
