// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A running device asked for its loss figures over the info port, as the
//! rig test and dcontroller ask every dstack device (dstack #673): the
//! reply comes back to the asking socket and reads with the strict walker
//! (`conformance/loss_figures.rs`) and with the client. The device has no
//! engine and no flow: its counts are 0, its app's are what was handed
//! over.
//!
//! The device runs on loopback (dstack #366).

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use dstack::daemon::{Options, Place};
use dstack::host::{self, ClockSource, Signals};
use dstack::info::AppLosses;
use dstack::info::client;

use crate::{conformance::loss_figures as walk, one_device};

const TEST_DEVICE: &str = include_str!("../../../../config/test-device.toml");
/// How long the device may take to answer once started.
const BOUND: Duration = Duration::from_secs(10);
/// The info port (Dante's; written here, not taken from the crate).
const PORT: u16 = 8700;

/// The test device's config with its state file in `dir`.
fn config_in(dir: &Path) -> PathBuf {
    let text: Vec<String> = TEST_DEVICE
        .lines()
        .map(|l| {
            if l.starts_with("state_file") {
                format!(
                    "state_file = {:?}",
                    dir.join("state.toml").display().to_string()
                )
            } else {
                l.to_string()
            }
        })
        .collect();
    let path = dir.join("device.toml");
    std::fs::write(&path, text.join("\n")).unwrap();
    path
}

#[test]
fn a_running_device_answers_its_loss_figures_to_the_asker() {
    let _one = one_device::hold();
    let dir = tempfile::tempdir().unwrap();
    let ip = Ipv4Addr::LOCALHOST;
    let opts = Options {
        config: config_in(dir.path()),
        place: Place::Ip(ip),
        control: dir.path().join("control.sock"),
    };
    let prepared = host::prepare_with(&opts, &[], ClockSource::System).expect("the device set up");
    let ours = dstack::cmc::device_id(ip, prepared.config().process_id);
    let before = unix_ms();
    let app = AppLosses {
        missed: 3,
        late: 5,
        startup_missed: 7,
    };
    prepared.media().loss_figures().set_app(app);
    let stop = Arc::new(AtomicBool::new(false));
    let host = prepared
        .start(Signals::Report(Arc::clone(&stop)))
        .expect("the device started");
    let sock = UdpSocket::bind(SocketAddrV4::new(ip, 0)).unwrap();
    sock.set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut request = vec![0xff, 0xff, 0x00, 0x20, 0x12, 0x34, 0x00, 0x00];
    request.extend_from_slice(&[0; 8]);
    request.extend_from_slice(b"Audinate");
    request.extend_from_slice(&[0x07, 0x31, 0xd5, 0xbb, 0, 0, 0, 0]);
    let to = SocketAddrV4::new(ip, PORT);
    let mut replies = Vec::new();
    let mut buf = [0u8; 2048];
    let start = Instant::now();
    let mut next = start;
    while replies.len() < 2 && start.elapsed() < BOUND {
        if Instant::now() >= next {
            sock.send_to(&request, to).unwrap();
            next = Instant::now() + Duration::from_millis(250);
        }
        let Ok((n, SocketAddr::V4(from))) = sock.recv_from(&mut buf) else {
            continue;
        };
        if *from.ip() != ip || buf.get(8..16) != Some(&ours[..]) {
            continue;
        }
        replies.push(walk::reply(&buf[..n]).unwrap_or_else(|e| panic!("our reply: {e}")));
    }
    let client_sock = client::unicast_socket(ip).unwrap();
    let read = client::loss_figures(&client_sock, ip, Some(ours), BOUND);
    // dstack #710: its losses per flow: it has none.
    let flows = client::flow_losses(&client_sock, ip, Some(ours), BOUND);
    let stopped = host.stop(Duration::from_secs(5));
    assert!(matches!(stopped, host::Stopped::Done), "{stopped:?}");

    assert_eq!(replies.len(), 2, "replies within {BOUND:?}");
    for (k, r) in replies.iter().enumerate() {
        assert_eq!(r.get("sequence"), k as u64 + 1);
        for (key, want) in [
            ("rx_packets", 0),
            ("rx_gaps", 0),
            ("rx_last_lost_unix_ms", 0),
            ("tx_packets", 0),
            ("engine", 0),
            ("app", 1),
            ("app_missed", 3),
            ("app_late", 5),
            ("app_startup_missed", 7),
        ] {
            assert_eq!(r.get(key), want, "{key}");
        }
    }
    let flows = flows.expect("the client reads the losses per flow");
    assert_eq!((flows.sequence, flows.flows.len()), (1, 0), "{flows:?}");
    let f = read.expect("the client reads the figures");
    assert_eq!((f.app, f.engine), (Some(app), None), "{f:?}");
    assert!(f.sequence > 2, "{f:?}");
    let start = replies[0].get("run_start_unix_ms");
    assert_eq!(f.run_start_unix_ms, start, "one run");
    assert!(
        start <= f.read_unix_ms && f.read_unix_ms >= before && f.read_unix_ms <= unix_ms(),
        "{f:?}"
    );
}

fn unix_ms() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    now.as_millis() as u64
}
