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
    device.cfg.resend_serve = serve;
    device.cfg.resend_port = Some(port);
    device
}

/// A HELLO for flow port 1 to 127.0.0.1:`port`; the answer, if any came
/// within `wait`.
async fn hello(port: u16, wait: Duration) -> Option<Vec<u8>> {
    let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut b = Vec::new();
    wire::write_hello(&mut b, 1);
    s.send_to(&b, ("127.0.0.1", port)).await.unwrap();
    let mut buf = [0u8; 64];
    match tokio::time::timeout(wait, s.recv(&mut buf)).await {
        Ok(Ok(n)) => Some(buf[..n].to_vec()),
        _ => None,
    }
}

#[tokio::test]
async fn the_threads_serve_resends_on_the_device_s_port_and_end_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let device = device_with(dir.path(), true, port);
    let media = media_on(&device, Arc::new(Unready));
    let threads = media.spawn_threads().unwrap();
    let answer = hello(port, BOUND).await.expect("a WELCOME");
    match wire::parse(&answer) {
        Ok(Datagram::Welcome(w)) => {
            assert_eq!((w.flow_port, w.status), (1, Status::NoFlow));
        }
        other => panic!("not a WELCOME: {other:?}"),
    }
    assert!(threads.stop(&media, THREADS_WAIT).await);
    // The port is free again once the threads ended.
    std::net::UdpSocket::bind(("127.0.0.1", port)).expect("the resend port released");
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
    assert!(hello(port, Duration::from_millis(300)).await.is_none());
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
