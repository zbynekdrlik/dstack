// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Who changed a running device's RX subscriptions, the whole path (dstack
//! #533): a controller's UDP socket subscribes an RX channel over ARC and
//! unsubscribes it, then the device is asked over the info port and names
//! that socket's address and port, the opcodes, the channel and the
//! source before and after, read with the strict walker
//! (`conformance/sub_changes.rs`) and with the client.
//!
//! The device runs on loopback (dstack #366).

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use dstack::arc::control::{subscribe_request, unsubscribe_request};
use dstack::daemon::{Options, Place};
use dstack::host::{self, ClockSource, Signals};
use dstack::info::client;
use dstack::info::sub_changes::Source;

use crate::{conformance::sub_changes as walk, one_device};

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

/// Sends `request` from `sock` to `to` until a reply with its sequence
/// (bytes 4-5) comes, within [`BOUND`].
fn call(sock: &UdpSocket, to: SocketAddrV4, request: &[u8]) {
    let mut buf = [0u8; 2048];
    let start = Instant::now();
    let mut next = start;
    while start.elapsed() < BOUND {
        if Instant::now() >= next {
            sock.send_to(request, to).unwrap();
            next = Instant::now() + Duration::from_millis(250);
        }
        if let Ok((n, _)) = sock.recv_from(&mut buf)
            && n >= 6
            && buf[4..6] == request[4..6]
        {
            return;
        }
    }
    panic!("no ARC reply within {BOUND:?}");
}

#[test]
fn a_running_device_names_who_changed_a_subscription() {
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
    let arc = SocketAddrV4::new(ip, prepared.config().arc_port);
    let stop = Arc::new(AtomicBool::new(false));
    let host = prepared
        .start(Signals::Report(Arc::clone(&stop)))
        .expect("the device started");
    let controller = UdpSocket::bind(SocketAddrV4::new(ip, 0)).unwrap();
    controller
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let SocketAddr::V4(me) = controller.local_addr().unwrap() else {
        panic!("an IPv4 socket");
    };
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    call(
        &controller,
        arc,
        &subscribe_request(0x0101, 3, "TX 1", "far-device"),
    );
    call(&controller, arc, &unsubscribe_request(0x0102, 3));
    // The info request, written here: after serial 0, tag 0x0a0b0c0d.
    let mut request = vec![0xff, 0xff, 0x00, 0x28, 0x12, 0x34, 0x00, 0x00];
    request.extend_from_slice(&[0; 8]);
    request.extend_from_slice(b"Audinate");
    request.extend_from_slice(&[0x07, 0x31, 0xd5, 0xb5, 0, 0, 0, 0]);
    request.extend_from_slice(&[0, 0, 0, 0, 0x0a, 0x0b, 0x0c, 0x0d]);
    let asker = UdpSocket::bind(SocketAddrV4::new(ip, 0)).unwrap();
    asker
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut walked = None;
    let mut buf = [0u8; 2048];
    let start = Instant::now();
    let mut next = start;
    while walked.is_none() && start.elapsed() < BOUND {
        if Instant::now() >= next {
            asker
                .send_to(&request, SocketAddrV4::new(ip, PORT))
                .unwrap();
            next = Instant::now() + Duration::from_millis(250);
        }
        let Ok((n, SocketAddr::V4(from))) = asker.recv_from(&mut buf) else {
            continue;
        };
        if *from.ip() != ip || buf.get(8..16) != Some(&ours[..]) {
            continue;
        }
        walked = Some(walk::reply(&buf[..n]).unwrap_or_else(|e| panic!("our reply: {e}")));
    }
    let client_sock = client::unicast_socket(ip).unwrap();
    let read = client::sub_changes(&client_sock, ip, ours, None, BOUND);
    let after_first = read.as_ref().ok().map(|r| {
        let first = client::Cursor {
            started_unix_ms: r.started_unix_ms,
            serial: 1,
        };
        client::sub_changes(&client_sock, ip, ours, Some(first), BOUND)
    });
    let stopped = host.stop(Duration::from_secs(5));
    assert!(matches!(stopped, host::Stopped::Done), "{stopped:?}");

    let w = walked.expect("a reply within the bound");
    assert_eq!(
        (
            w.get("tag"),
            w.get("after"),
            w.get("newest"),
            w.get("oldest"),
            w.get("count")
        ),
        (0x0a0b_0c0d, 0, 2, 1, 2)
    );
    // The record began at the device's start, before the changes.
    assert!(w.get("started_unix_ms") <= before, "{w:?}");
    for (c, serial, op, from, to) in [
        (&w.changes[0], 1, 0x3010, 0, 1),
        (&w.changes[1], 2, 0x3014, 1, 0),
    ] {
        assert_eq!(c.get("serial"), serial);
        assert_eq!(c.get("peer_ip"), u64::from(u32::from(*me.ip())));
        assert_eq!(c.get("peer_port"), u64::from(me.port()));
        assert_eq!(c.get("op"), op);
        assert_eq!(c.get("rx_channel"), 3);
        assert_eq!((c.get("from"), c.get("to")), (from, to));
        assert!(c.get("time_unix_ms") >= before, "{c:?}");
    }
    assert_eq!(
        (
            w.changes[0].name("to_tx_channel"),
            w.changes[0].name("to_tx_device")
        ),
        ("TX 1", "far-device")
    );
    assert_eq!(
        (
            w.changes[1].name("from_tx_channel"),
            w.changes[1].name("from_tx_device")
        ),
        ("TX 1", "far-device")
    );
    let read = read.expect("the client reads the changes");
    assert_eq!((read.newest, read.oldest), (2, 1));
    assert_eq!(read.started_unix_ms, w.get("started_unix_ms"));
    assert!(!read.dropped && !read.restarted);
    let source = Some(Source::new("TX 1", "far-device"));
    let seen: Vec<_> = read
        .changes
        .iter()
        .map(|c| (c.serial, c.peer, c.op, c.rx_channel, c.from, c.to))
        .collect();
    assert_eq!(
        seen,
        [
            (1, me, 0x3010, 3, None, source),
            (2, me, 0x3014, 3, source, None),
        ]
    );
    let after_first = after_first
        .expect("a first read")
        .expect("the client reads after a serial");
    assert_eq!(
        after_first
            .changes
            .iter()
            .map(|c| c.serial)
            .collect::<Vec<_>>(),
        [2]
    );
}
