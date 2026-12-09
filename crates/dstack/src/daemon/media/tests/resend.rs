// SPDX-License-Identifier: MIT OR Apache-2.0
//! dstack #524: a device's media threads bring its resend server, as its
//! config says, and end it with them.
use super::*;
use crate::resend::wire::{self, Datagram, Status};

/// A loopback port for one test's resend server, never one a port-0 bind
/// is handed by default: below every OS's default ephemeral range (Linux
/// from 32768, Windows and macOS from 49152), from a start spread over
/// 12000 ports by the test process's id (two test processes beside each
/// other share a port only when their starts fall within a few ports), a
/// port per call, the first of them free now. The OS's own pick, released
/// at once, was handed again to a test running beside this one (CI runs
/// 48287448215 and 48334080205, 9.12.2026: `AddrInUse`).
fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU16, Ordering};
    static NEXT: AtomicU16 = AtomicU16::new(0);
    const BASE: u32 = 20_000;
    const SPREAD: u32 = 12_000;
    let start = std::process::id().wrapping_mul(7_919) % SPREAD;
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        assert!(
            n < 200,
            "no free test port in 200 tries from {}",
            BASE + start
        );
        let port = (BASE + (start + u32::from(n)) % SPREAD) as u16;
        if std::net::UdpSocket::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

fn device_with(dir: &Path, serve: bool, port: u16) -> Device {
    let mut device = device_at(dir);
    device.cfg.resend_serve = Some(serve);
    device.cfg.resend_port = Some(port);
    device
}

/// A HELLO for `flow_port` from 127.0.0.1 to 127.0.0.1:`port`; the
/// answer, if any came within `wait`.
async fn hello(port: u16, flow_port: u16, wait: Duration) -> Option<Vec<u8>> {
    let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut b = Vec::new();
    wire::write_hello(&mut b, flow_port);
    s.send_to(&b, ("127.0.0.1", port)).await.unwrap();
    let mut buf = [0u8; 64];
    match tokio::time::timeout(wait, s.recv(&mut buf)).await {
        Ok(Ok(n)) => Some(buf[..n].to_vec()),
        _ => None,
    }
}

/// A TX flow of the device's TX 1 to a receiver socket on 127.0.0.1; the
/// socket (held for the flow's port).
fn a_flow(media: &Media) -> std::net::UdpSocket {
    let rx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let SocketAddr::V4(at) = rx.local_addr().unwrap() else {
        panic!("an IPv4 socket");
    };
    let mut c = media.tx.lock();
    let req = crate::flows::control::FlowRequest {
        rx_host: "peer-device".to_string(),
        rx_flow_name: "flow-1".to_string(),
        sample_rate: 96_000,
        bits: 24,
        channels: vec![Some(1)],
        fpp: 32,
        rx: at,
    };
    c.table.add(&req, media.tx.now_ns()).unwrap();
    media.tx.publish(&c);
    rx
}

#[tokio::test]
async fn the_threads_serve_resends_on_the_device_s_port_and_end_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let device = device_with(dir.path(), true, port);
    let media = media_on(&device, Arc::new(Unready));
    let rx = a_flow(&media);
    let flow_port = rx.local_addr().unwrap().port();
    let threads = media.spawn_threads().unwrap();
    let answer = hello(port, flow_port, BOUND).await.expect("a WELCOME");
    match wire::parse(&answer) {
        Ok(Datagram::Welcome(w)) => {
            assert_eq!((w.flow_port, w.status), (flow_port, Status::Granted));
        }
        other => panic!("not a WELCOME: {other:?}"),
    }
    assert!(threads.stop(&media, THREADS_WAIT).await);
    // The port is free again once the threads ended.
    std::net::UdpSocket::bind(("127.0.0.1", port)).expect("the resend port released");
}

#[tokio::test]
async fn a_low_latency_device_serves_no_resends_unless_set() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let mut device = device_at(dir.path());
    assert_eq!(device.cfg.timing, crate::device::TimingProfile::LowLatency);
    device.cfg.resend_port = Some(port);
    let media = media_on(&device, Arc::new(Unready));
    let rx = a_flow(&media);
    let threads = media.spawn_threads().unwrap();
    let flow_port = rx.local_addr().unwrap().port();
    assert!(
        hello(port, flow_port, Duration::from_millis(300))
            .await
            .is_none()
    );
    assert!(
        media.tx.resend_history().is_none(),
        "the TX pass keeps nothing"
    );
    assert!(threads.stop(&media, THREADS_WAIT).await);
}

#[tokio::test]
async fn a_device_with_resend_serve_off_opens_no_port() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let device = device_with(dir.path(), false, port);
    let media = media_on(&device, Arc::new(Unready));
    let threads = media.spawn_threads().unwrap();
    // No resend server runs, so nothing holds the port. Asked of the
    // threads, never by binding the port again: `free_port` let it go, and
    // a test running beside this one may hold it then (CI run 48287448215,
    // 9.12.2026: `AddrInUse`).
    assert!(threads.resend.is_none(), "no resend server");
    let rx = a_flow(&media);
    let flow_port = rx.local_addr().unwrap().port();
    assert!(
        hello(port, flow_port, Duration::from_millis(300))
            .await
            .is_none()
    );
    assert!(
        media.tx.resend_history().is_none(),
        "the TX pass keeps nothing"
    );
    assert!(threads.stop(&media, THREADS_WAIT).await);
}

#[tokio::test]
async fn a_resend_port_already_taken_leaves_the_device_running() {
    let dir = tempfile::tempdir().unwrap();
    let taken = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let device = device_with(dir.path(), true, port);
    let media = media_on(&device, Arc::new(Unready));
    let threads = media
        .spawn_threads()
        .expect("the media threads start anyway");
    assert!(
        media.tx.resend_history().is_none(),
        "no server, nothing kept"
    );
    assert!(threads.stop(&media, THREADS_WAIT).await);
}

/// dstack #524: the state's links count on the `normal` profile only; a
/// `low_latency` device never asks.
#[test]
fn links_ask_on_the_normal_profile_only() {
    use crate::device::TimingProfile;
    let links = vec!["program-sender".to_string()];
    assert_eq!(resend_links(TimingProfile::Normal, &links), &links[..]);
    assert!(resend_links(TimingProfile::LowLatency, &links).is_empty());
    assert!(resend_links(TimingProfile::Normal, &[]).is_empty());
}

/// dstack #524: a device whose state turns a link on (`normal` profile)
/// knows the link and starts its endpoint on its resend port even when it
/// serves none; with every link off it makes no resend state.
#[tokio::test]
async fn a_linked_device_asks_from_its_resend_port_and_an_unlinked_one_makes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let mut device = device_with(dir.path(), false, port);
    device.cfg.timing = crate::device::TimingProfile::Normal;
    device.state.resend_from = vec!["Program-Sender".to_string()];
    let media = media_on(&device, Arc::new(Unready));
    assert!(media.manager.lock().unwrap().resend_from("program-sender"));
    let threads = media.spawn_threads().unwrap();
    assert_eq!(
        threads.resend.as_ref().map(|r| r.port()),
        Some(port),
        "the endpoint runs on the resend port"
    );
    assert!(
        std::net::UdpSocket::bind(("127.0.0.1", port)).is_err(),
        "the endpoint holds the resend port"
    );
    assert!(threads.stop(&media, THREADS_WAIT).await);
    // Every link off, serving none: no port, no resend state.
    let dir = tempfile::tempdir().unwrap();
    let mut device = device_with(dir.path(), false, port);
    device.cfg.timing = crate::device::TimingProfile::Normal;
    let media = media_on(&device, Arc::new(Unready));
    let threads = media.spawn_threads().unwrap();
    assert!(threads.resend.is_none(), "no endpoint");
    media.publish(&media.manager.lock().unwrap());
    assert!(media.rx.asking().is_none());
    assert!(threads.stop(&media, THREADS_WAIT).await);
}

/// A switch for the test device, on or off, from `source`.
fn switch_ask(on: u8, source: &str) -> crate::info::resend_links::SwitchAsk {
    use crate::info::resend_links::Name;
    crate::info::resend_links::SwitchAsk {
        tag: 3,
        on,
        receiver: Name::new("test-device"),
        source: Some(Name::new(source)),
    }
}

/// dstack #524: a serving `normal` device's endpoint asks from its start,
/// so a link switched on while it runs (the info port's switch through the
/// running device's beat) is saved, handed to the manager and read back in
/// the state, with no restart; the switch moves no latency.
#[tokio::test]
async fn a_serving_normal_device_takes_a_link_switched_at_run_time() {
    use crate::info::Beat;
    use crate::resend::links::{Ability, Outcome};
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let mut device = device_with(dir.path(), true, port);
    device.cfg.timing = crate::device::TimingProfile::Normal;
    let latency = device.cfg.latency_ns;
    let started = crate::stream::wake::unix_ms_now();
    let media = media_on(&device, Arc::new(Unready));
    let ended = crate::stream::wake::unix_ms_now();
    let threads = media.spawn_threads().unwrap();
    let links = &media.resend_links;
    assert!(
        (started..=ended).contains(&links.started_unix_ms()),
        "the counters' base is the device's start"
    );
    assert_eq!(
        (links.ability(), links.serves(), links.port()),
        (Ability::Asks, true, port)
    );
    let beat = crate::info::Sources {
        device: Some(Arc::new(std::sync::Mutex::new(device))),
        ..media.beat()
    };
    let before = beat.resend_state().expect("a running device's state");
    assert_eq!(
        (before.ability, before.links_total, before.resend_port),
        (Ability::Asks, 0, port)
    );
    let s = beat
        .resend_switch(&switch_ask(1, "Program-Sender"), None)
        .expect("our name");
    assert_eq!(
        (s.outcome, s.linked, s.links_total),
        (Outcome::Done, true, 1)
    );
    assert!(media.manager.lock().unwrap().resend_from("program-sender"));
    let after = beat.resend_state().unwrap();
    assert_eq!(after.links_total, 1);
    assert_eq!(after.links[0].as_str(), "program-sender");
    let saved = std::fs::read_to_string(dir.path().join("state.toml")).unwrap();
    assert!(
        saved.contains("resend_from = [\"program-sender\"]"),
        "{saved}"
    );
    assert_eq!(media.manager.lock().unwrap().latency_ns(), latency);
    assert!(threads.stop(&media, THREADS_WAIT).await);
}

/// dstack #524: a `normal` device that serves none and had no link at its
/// start runs no endpoint: a switch is refused `no_endpoint`; a
/// `low_latency` device refuses it `low_latency`, whatever it serves; the
/// beat without the device answers no switch.
#[tokio::test]
async fn a_device_whose_endpoint_does_not_ask_refuses_a_switch() {
    use crate::info::Beat;
    use crate::resend::links::{Ability, Outcome};
    for (timing, serve, ability) in [
        (
            crate::device::TimingProfile::Normal,
            false,
            Ability::NoEndpoint,
        ),
        (
            crate::device::TimingProfile::LowLatency,
            true,
            Ability::LowLatency,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut device = device_with(dir.path(), serve, free_port());
        device.cfg.timing = timing;
        let media = media_on(&device, Arc::new(Unready));
        let threads = media.spawn_threads().unwrap();
        assert_eq!(media.resend_links.ability(), ability);
        assert_eq!(media.resend_links.serves(), serve);
        assert!(
            media
                .beat()
                .resend_switch(&switch_ask(1, "x"), None)
                .is_none()
        );
        let beat = crate::info::Sources {
            device: Some(Arc::new(std::sync::Mutex::new(device))),
            ..media.beat()
        };
        let s = beat.resend_switch(&switch_ask(1, "x"), None).unwrap();
        let refused = match ability {
            Ability::NoEndpoint => Outcome::NoEndpoint,
            _ => Outcome::LowLatency,
        };
        assert_eq!((s.outcome, s.linked), (refused, false));
        assert!(!media.manager.lock().unwrap().resend_from("x"));
        assert_eq!(beat.resend_state().unwrap().ability, ability);
        assert!(threads.stop(&media, THREADS_WAIT).await);
    }
}
