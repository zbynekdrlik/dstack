// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #612: a device whose PC runs the mDNS hub (`dmdns`, this
//! crate's binary, run on loopback on a port of the test's own) has its
//! records announced by the hub's process and holds no 5353 socket of its
//! own; the status says `mdns_via`; a hub killed and started again gets
//! the records back within seconds; a device with no hub runs its own
//! daemon as before and says so.
//!
//! The devices are served on loopback (dstack #366); a test run tries no
//! hub unless it names one (`Prepared::link_to`).

#![cfg(any(target_os = "linux", windows))]

use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use dstack::daemon::media::Media;
use dstack::daemon::{Options, Place};
use dstack::host::{self, ClockSource, Signals};
use dstack::subscribe::instance::Instances;
use dstack::subscribe::resolve::Resolver;

const TEST_DEVICE: &str = include_str!("../../../config/test-device.toml");
/// One device at a time: each binds the Dante ports on the same address.
static ONE_DEVICE: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// How long a record may take to be read.
const BOUND: Duration = Duration::from_secs(20);

/// The test device's address: loopback (dstack #366).
fn test_ipv4() -> Ipv4Addr {
    Ipv4Addr::LOCALHOST
}

/// A loopback port nothing listens on (just freed).
fn free_port() -> SocketAddr {
    TcpListener::bind((test_ipv4(), 0))
        .unwrap()
        .local_addr()
        .unwrap()
}

/// A `dmdns` process serving `at`, its log in `dir`.
struct Dmdns {
    child: Child,
    log: PathBuf,
}

impl Dmdns {
    fn start(at: SocketAddr, dir: &Path, n: u32) -> Dmdns {
        let log = dir.join(format!("dmdns-{n}.log"));
        let file = std::fs::File::create(&log).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_dmdns"))
            .args(["--port", &at.port().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(file)
            .spawn()
            .expect("dmdns runs");
        let d = Dmdns { child, log };
        let deadline = Instant::now() + Duration::from_secs(10);
        while TcpStream::connect_timeout(&at, Duration::from_millis(100)).is_err() {
            assert!(
                Instant::now() < deadline,
                "dmdns never served: {}",
                d.text()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        d
    }

    fn text(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// Killed at once (SIGKILL on Linux): no goodbye, as a crash.
    fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

impl Drop for Dmdns {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The test device's config with its state file in `dir`.
fn config_in(dir: &Path) -> PathBuf {
    let state = dir.join("state.toml");
    let mut text: String = TEST_DEVICE
        .lines()
        .filter(|l| !l.starts_with("state_file"))
        .map(|l| format!("{l}\n"))
        .collect();
    text.push_str(&format!("state_file = {:?}\n", state.display().to_string()));
    let path = dir.join("device.toml");
    std::fs::write(&path, &text).unwrap();
    path
}

/// A started device linked to the hub at `hub`: its host, media, name and
/// TX 1.
fn start(dir: &Path, hub: SocketAddr) -> (host::Host, Arc<Media>, String, String) {
    let opts = Options {
        config: config_in(dir),
        place: Place::Ip(test_ipv4()),
        control: dir.join("control.sock"),
    };
    let prepared = host::prepare_with(&opts, &[], ClockSource::System)
        .expect("set up")
        .link_to(hub);
    let (name, tx1) = (
        prepared.config().name.clone(),
        prepared.config().tx[0].clone(),
    );
    let media = prepared.media();
    let stop = Arc::new(AtomicBool::new(false));
    let host = prepared.start(Signals::Report(stop)).expect("started");
    (host, media, name, tx1)
}

/// The status's `mdns_via` within `bound`, or the last status.
fn via_within(media: &Media, word: &str, bound: Duration) -> Result<(), String> {
    let want = format!("\"mdns_via\":\"{word}\"");
    let deadline = Instant::now() + bound;
    loop {
        let s = dstack::ctl::status(media);
        if s.contains(&want) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(s);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Waits until a direct query to the group reads `device`'s channel `tx`
/// (at most [`BOUND`]).
fn read_record(device: &str, tx: &str) -> Result<(), String> {
    let mut instances = Instances::new();
    instances
        .start(test_ipv4())
        .map_err(|e| format!("the query thread: {e}"))?;
    let deadline = Instant::now() + BOUND;
    while instances.lookup(device, tx).is_none() {
        if Instant::now() >= deadline {
            return Err(format!("{device}'s channel record was never read"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// This process's sockets bound to UDP 5353 (inodes), from
/// `/proc/net/udp` matched against `/proc/self/fd` (a read can skip a row,
/// #455: an absence is read three times).
#[cfg(target_os = "linux")]
fn own_5353_sockets() -> Vec<String> {
    use std::collections::HashSet;
    let mut found = Vec::new();
    for _ in 0..3 {
        let ours: HashSet<String> = std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .flatten()
            .filter_map(|fd| std::fs::read_link(fd.path()).ok())
            .filter_map(|l| {
                l.to_string_lossy()
                    .strip_prefix("socket:[")
                    .and_then(|s| s.strip_suffix(']'))
                    .map(str::to_string)
            })
            .collect();
        let table = std::fs::read_to_string("/proc/net/udp").unwrap();
        found.extend(table.lines().skip(1).filter_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            let (_, port) = cols.get(1)?.split_once(':')?;
            let inode = cols.get(9)?;
            (port == "14E9" && ours.contains(*inode)).then(|| inode.to_string())
        }));
    }
    found
}

#[test]
fn a_device_s_records_go_through_dmdns_and_come_back_after_its_restart() {
    let _one = ONE_DEVICE.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let at = free_port();
    let first = Dmdns::start(at, dir.path(), 1);
    let (host, media, name, tx1) = start(dir.path(), at);
    let linked = via_within(&media, "service", Duration::from_secs(1));
    let read = read_record(&name, &tx1);
    #[cfg(target_os = "linux")]
    let own = own_5353_sockets();
    // dmdns killed (a crash, no goodbyes): the device says so at once.
    first.kill();
    let down = via_within(&media, "service_down", Duration::from_secs(3));
    // dmdns started again on its port: the link comes back by itself and
    // registers the records again.
    let second = Dmdns::start(at, dir.path(), 2);
    let back = via_within(&media, "service", Duration::from_secs(5));
    let read_again = read_record(&name, &tx1);
    let stopped = host.stop(Duration::from_secs(5));
    // The device's stop closes its link (the process's last holder of it):
    // dmdns logs the link's end on its own thread, read up to 5 s.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut log = second.text();
    while !log.contains("its records withdrawn") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
        log = second.text();
    }
    drop(second);
    assert_eq!(linked, Ok(()), "linked at the start");
    assert_eq!(read, Ok(()), "dmdns answers for the device");
    #[cfg(target_os = "linux")]
    assert_eq!(own, Vec::<String>::new(), "the app holds no 5353 socket");
    assert_eq!(down, Ok(()), "the hub's loss shown");
    assert_eq!(back, Ok(()), "linked again within 5 s");
    assert_eq!(read_again, Ok(()), "answered again after the restart");
    assert!(matches!(stopped, host::Stopped::Done), "{stopped:?}");
    assert!(log.contains("a device linked"), "{log}");
    assert!(log.contains("its records withdrawn"), "the goodbyes: {log}");
}

#[test]
fn a_device_with_no_dmdns_runs_its_own_daemon_and_says_so() {
    let _one = ONE_DEVICE.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let (host, media, name, tx1) = start(dir.path(), free_port());
    let via = via_within(&media, "process", Duration::from_secs(1));
    let read = read_record(&name, &tx1);
    let stopped = host.stop(Duration::from_secs(5));
    assert_eq!(via, Ok(()));
    assert_eq!(read, Ok(()), "the device's own daemon answers");
    assert!(matches!(stopped, host::Stopped::Done), "{stopped:?}");
}
