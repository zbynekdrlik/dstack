// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #612: a device whose PC runs the mDNS hub (`dmdns`, this
//! crate's binary, run on loopback on a port of the test's own) has its
//! records announced by the hub's process and holds no 5353 socket of its
//! own; the status says `mdns_via`; a hub killed and started again gets
//! the records back within seconds, and with `--api` its rig-service
//! status (`GET /api/status`, v0.6.306) counts the link; a device with no hub runs its own
//! daemon as before and says so.
//!
//! The devices are served on loopback (dstack #366); a test run tries no
//! hub unless it names one (`Prepared::link_to`).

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

use crate::one_device;

const TEST_DEVICE: &str = include_str!("../../../../config/test-device.toml");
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
        Dmdns::start_with(at, dir, n, &[])
    }

    /// [`Dmdns::start`] with more arguments (`--api`).
    fn start_with(at: SocketAddr, dir: &Path, n: u32, more: &[&str]) -> Dmdns {
        let log = dir.join(format!("dmdns-{n}.log"));
        let file = std::fs::File::create(&log).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_dmdns"))
            .args(["--port", &at.port().to_string()])
            .args(more)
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

/// `GET /api/status` of the dmdns API at `at` (up to 5 s for it to bind).
fn api_status(at: SocketAddr) -> Result<serde_json::Value, String> {
    use std::io::{Read, Write};
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut s = loop {
        match TcpStream::connect_timeout(&at, Duration::from_millis(100)) {
            Ok(s) => break s,
            Err(e) if Instant::now() >= deadline => return Err(format!("{at}: {e}")),
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    s.set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    write!(
        s,
        "GET /api/status HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
    )
    .map_err(|e| e.to_string())?;
    let mut text = String::new();
    s.read_to_string(&mut text).map_err(|e| e.to_string())?;
    let body = text
        .split_once("\r\n\r\n")
        .filter(|(head, _)| head.starts_with("HTTP/1.1 200"))
        .ok_or_else(|| format!("not a 200: {text}"))?
        .1;
    serde_json::from_str(body).map_err(|e| format!("{e}: {body}"))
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
    let _one = one_device::hold();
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
    // dmdns started again on its port, now with its status API (dstack
    // #612): the link comes back by itself and registers the records again.
    let api = free_port();
    let second = Dmdns::start_with(at, dir.path(), 2, &["--api", &api.to_string()]);
    let back = via_within(&media, "service", Duration::from_secs(5));
    let read_again = read_record(&name, &tx1);
    let status = api_status(api);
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
    let status = status.expect("the status API answers");
    assert_eq!(status["app"], "dmdns", "{status}");
    assert_eq!(status["version"], env!("CARGO_PKG_VERSION"), "{status}");
    assert_eq!(status["contract"], 2, "{status}");
    assert_eq!(status["links"], 1, "the device's link: {status}");
    assert_eq!(status["listening"], at.to_string().as_str(), "{status}");
    assert_eq!(status["switchable"], false, "{status}");
    assert!(matches!(stopped, host::Stopped::Done), "{stopped:?}");
    assert!(log.contains("a device linked"), "{log}");
    assert!(log.contains("its records withdrawn"), "the goodbyes: {log}");
}

/// dstack #612 (dasio, 25.12.2026): nothing orders an app's start after
/// `dmdns` at a boot, and only `dmdns` may use 5353 on a filtered leg, so a
/// device that started first joins the hub by itself: its records and its
/// lookups move, its own 5353 socket closes.
#[test]
fn a_device_started_before_dmdns_moves_to_it() {
    let _one = one_device::hold();
    #[cfg(target_os = "linux")]
    let sockets = own_udp_sockets(0).len();
    let dir = tempfile::tempdir().unwrap();
    let at = free_port();
    let (host, media, name, tx1) = start(dir.path(), at);
    let before = via_within(&media, "process", Duration::from_secs(1));
    // A lookup started while the device runs its own daemon.
    let mut early = Instances::new();
    early.start(test_ipv4()).expect("the query thread");
    let api = free_port();
    let hub = Dmdns::start_with(at, dir.path(), 1, &["--api", &api.to_string()]);
    let moved = via_within(&media, "service", Duration::from_secs(20));
    let deadline = Instant::now() + BOUND;
    while early.lookup(&name, &tx1).is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let read = early.lookup(&name, &tx1).is_some();
    let relayed = api_status(api).map(|s| s["counts"]["relayed"].as_u64());
    // Its own daemon ends on a thread of its own.
    #[cfg(target_os = "linux")]
    let own = {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !own_5353_sockets().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        own_5353_sockets()
    };
    let stopped = host.stop(Duration::from_secs(5));
    let log = hub.text();
    drop(hub);
    // The lookup's thread closes its socket after its last wait: seen
    // gone, so the next test in this process counts its own sockets only.
    drop(early);
    drop(media); // it holds the device's RX sockets
    #[cfg(target_os = "linux")]
    let left = {
        let deadline = Instant::now() + Duration::from_secs(5);
        while own_udp_sockets(0).len() > sockets && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        own_udp_sockets(0).len()
    };
    assert_eq!(before, Ok(()), "no hub at the start");
    assert_eq!(moved, Ok(()), "moved to the hub by itself: {log}");
    assert!(read, "dmdns answers for the device: {log}");
    assert!(
        matches!(relayed, Ok(Some(n)) if n > 0),
        "the lookup went through the hub: {relayed:?}"
    );
    #[cfg(target_os = "linux")]
    {
        assert_eq!(own, Vec::<String>::new(), "its own 5353 socket closed");
        assert!(left <= sockets, "every socket closed: {left} of {sockets}");
    }
    assert!(matches!(stopped, host::Stopped::Done), "{stopped:?}");
}

#[test]
fn a_device_with_no_dmdns_runs_its_own_daemon_and_says_so() {
    let _one = one_device::hold();
    let dir = tempfile::tempdir().unwrap();
    let (host, media, name, tx1) = start(dir.path(), free_port());
    let via = via_within(&media, "process", Duration::from_secs(1));
    let read = read_record(&name, &tx1);
    let stopped = host.stop(Duration::from_secs(5));
    assert_eq!(via, Ok(()));
    assert_eq!(read, Ok(()), "the device's own daemon answers");
    assert!(matches!(stopped, host::Stopped::Done), "{stopped:?}");
}

/// Every UDP socket of this process (inodes), from `/proc/net/udp`
/// matched against `/proc/self/fd`, on a read that lists at least `least`
/// of them (a read can skip a row, #455), at most 3 s.
#[cfg(target_os = "linux")]
fn own_udp_sockets(least: usize) -> std::collections::BTreeSet<String> {
    use std::collections::{BTreeSet, HashSet};
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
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
        let found: BTreeSet<String> = table
            .lines()
            .skip(1)
            .filter_map(|line| line.split_whitespace().nth(9).map(str::to_string))
            .filter(|inode| ours.contains(inode))
            .collect();
        if found.len() >= least || Instant::now() >= deadline {
            return found;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A raw link to the hub at `hub` as another app that registers a fake
/// `_netaudio-arc` record (`relay-fake`, port 4440) and pings.
struct FakeApp(TcpStream);

impl FakeApp {
    fn send(&mut self, m: &dstack::announce::link::wire::ToHub) {
        dstack::announce::link::wire::write_frame(&mut self.0, &m.encode().unwrap()).unwrap();
    }

    fn start(hub: SocketAddr) -> FakeApp {
        use dstack::announce::link::wire::{Frames, PROTO, ToDevice, ToHub, read_into};
        let s = TcpStream::connect(hub).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut app = FakeApp(s);
        app.send(&ToHub::Hello {
            proto: PROTO,
            version: "test".into(),
            app: "relay-fake-app".into(),
            ip: test_ipv4(),
        });
        let mut frames = Frames::default();
        let welcome = loop {
            if let Some(f) = frames.take().unwrap() {
                break ToDevice::decode(&f).unwrap();
            }
            assert!(read_into(&mut app.0, &mut frames).unwrap() > 0, "closed");
        };
        assert!(matches!(welcome, ToDevice::Welcome { .. }), "{welcome:?}");
        app.send(&ToHub::Register(dstack::announce::ServiceRecord {
            service: dstack::announce::ARC_SERVICE,
            instance: "relay-fake".into(),
            host: "relay-fake.local.".into(),
            ip: test_ipv4(),
            port: 4440,
            txt: Vec::new(),
        }));
        app
    }
}

/// dstack #612's query relay, whole: a process linked to `dmdns` reads a
/// record through it and opens no socket for its lookups; unlinked, its
/// lookups leave from a socket of its own as before.
#[test]
fn a_linked_process_resolves_through_dmdns_with_no_socket_of_its_own() {
    use dstack::announce::link::Link;
    use dstack::announce::link::wire::ToHub;
    let _one = one_device::hold();
    let dir = tempfile::tempdir().unwrap();
    let at = free_port();
    let dmdns = Dmdns::start(at, dir.path(), 1);
    let mut fake = FakeApp::start(at);
    let link = Link::shared(test_ipv4(), at, "relay-test").expect("linked");
    #[cfg(target_os = "linux")]
    let before = own_udp_sockets(0);
    let mut instances = Instances::new();
    instances.start(test_ipv4()).expect("the query thread");
    let deadline = Instant::now() + BOUND;
    let srv = loop {
        if let Some(srv) = instances.record("relay-fake", dstack::announce::ARC_SERVICE) {
            break Some(srv);
        }
        if Instant::now() >= deadline {
            break None;
        }
        fake.send(&ToHub::Ping);
        std::thread::sleep(Duration::from_millis(50));
    };
    #[cfg(target_os = "linux")]
    let after = own_udp_sockets(before.len());
    let via_hub = instances.via_hub();
    drop(instances);
    // Unlinked (the process's link gone): a socket of its own, as before.
    drop(link);
    let mut own = Instances::new();
    own.start(test_ipv4()).expect("the query thread");
    #[cfg(target_os = "linux")]
    let unlinked = own_udp_sockets(before.len() + 1);
    let own_via_hub = own.via_hub();
    drop(own);
    let log = dmdns.text();
    drop(dmdns);
    assert!(via_hub, "the lookups go through the hub");
    let srv = srv.unwrap_or_else(|| panic!("never read through the hub: {log}"));
    assert_eq!((srv.port, srv.ips), (4440, vec![test_ipv4()]));
    // Against the sockets there before: one of an earlier test in this
    // process may close meanwhile.
    #[cfg(target_os = "linux")]
    let new = |now: &std::collections::BTreeSet<String>| now.difference(&before).count();
    #[cfg(target_os = "linux")]
    assert_eq!(new(&after), 0, "no socket of its own for the queries");
    assert!(!own_via_hub, "unlinked: its own socket");
    #[cfg(target_os = "linux")]
    assert_eq!(new(&unlinked), 1, "one socket more, unlinked");
}
