// SPDX-License-Identifier: MIT OR Apache-2.0

//! dleg's WFP calls on a real Windows (dstack #629), on the loopback
//! interface: a trial (a dynamic session) and a persistent install of
//! the plan approving this test binary only, each read back, a foreign
//! program's bind refused while they hold and allowed after. The hosted
//! runner's process is elevated (the Base Filtering Engine needs it). The
//! filters block TCP and UDP on 127.0.0.1 for every other program for a
//! few seconds, so this is a test binary of its own: cargo runs one test
//! binary at a time, and the persistent install is removed on any exit of
//! the test (a guard). Windows only (an empty binary elsewhere).
#![cfg(windows)]

use std::net::{Ipv4Addr, UdpSocket};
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

/// Whether another program (Windows PowerShell) may bind UDP on
/// 127.0.0.1:`port`: its output's last line, `bound` or the refusal.
fn foreign_binds(port: u16) -> String {
    let script = format!(
        "try {{ $u = [Net.Sockets.UdpClient]::new([Net.IPEndPoint]::new([Net.IPAddress]::Loopback, {port})); $u.Close(); 'bound' }} catch {{ \"refused $($_.Exception.InnerException.ErrorCode)\" }}"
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
    assert_eq!(foreign_binds(port), "bound", "before any filter");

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
    wfp.end();
    assert!(wfp.read().expect("read after the trial").is_empty());
    assert_eq!(foreign_binds(port), "bound", "after the trial");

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
    // An install over an install replaces it.
    wfp.install(&p, true).expect("the install again");
    assert_eq!(wfp.read().expect("read again").len(), p.len());
    assert_eq!(wfp.remove().expect("the remove"), p.len());
    assert!(wfp.read().expect("read after the remove").is_empty());
    assert_eq!(foreign_binds(port), "bound", "after the remove");
}
