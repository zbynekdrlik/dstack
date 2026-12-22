// SPDX-License-Identifier: MIT OR Apache-2.0

//! dleg's WFP calls on a real Windows (dstack #629), on the loopback
//! interface: a trial (a dynamic session) and a persistent install of
//! the plan approving this test binary only, each read back, a foreign
//! program's bind refused while they hold and allowed after, and its
//! traffic elsewhere untouched meanwhile. The hosted
//! runner's process is elevated (the Base Filtering Engine needs it). The
//! filters block TCP and UDP on 127.0.0.1 for every other program for a
//! few seconds, so this is a test binary of its own: cargo runs one test
//! binary at a time, and the persistent install is removed on any exit of
//! the test (a guard). Windows only (an empty binary elsewhere).
#![cfg(windows)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, ToSocketAddrs, UdpSocket};
use std::process::Command;

use dstack::host::leg_allow::cli::Os;
use dstack::host::leg_allow::windows::Wfp;
use dstack::host::leg_allow::{compare, held_by_trial, plan};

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
    let heard = UdpSocket::bind((LO, 0)).expect("an approved receiver on the leg");
    heard
        .set_read_timeout(Some(std::time::Duration::from_millis(500)))
        .expect("a read timeout");
    let port = heard.local_addr().expect("its address").port();
    foreign(&format!(
        "$u = [Net.Sockets.UdpClient]::new(0); [void]$u.Send([byte[]](1,2,3), 3, '127.0.0.1', {port}); $u.Close()"
    ));
    assert!(
        heard.recv(&mut [0; 16]).is_err(),
        "a datagram of a foreign socket on 0.0.0.0 reached the leg, {when}"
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
