// SPDX-License-Identifier: MIT OR Apache-2.0
//! dstack #524: a device's media threads bring its resend server, as its
//! config says, and end it with them.
use super::*;
use crate::resend::wire::{self, Datagram, Status};

/// A port free on loopback now (the OS's pick, released at once).
fn free_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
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
    // The port is ours to bind while the device runs: nothing holds it.
    let held = std::net::UdpSocket::bind(("127.0.0.1", port)).expect("no resend socket");
    drop(held);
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
    std::net::UdpSocket::bind(("127.0.0.1", port)).expect("no endpoint");
    media.publish(&media.manager.lock().unwrap());
    assert!(media.rx.asking().is_none());
    assert!(threads.stop(&media, THREADS_WAIT).await);
}
