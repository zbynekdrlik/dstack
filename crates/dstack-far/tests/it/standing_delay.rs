// SPDX-License-Identifier: MIT OR Apache-2.0

//! dstack #543: a real far sender and a real bridge with a path between
//! them whose delay goes from none to 2.2 s and stays there, past the
//! buffer's 1.5 s ceiling, as two notebooks' Wi-Fi did in December 2026.
//! The bridge starts the stream again and then conceals nothing more.

use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use dlink::{Clock, Place, Stopped};
use dstack_far::bridge::{Bridge, Options};
use dstack_far::send::{FRAMES, Sender};

use crate::one_device;

const RATE: u32 = 48_000;
const DELAY: Duration = Duration::from_millis(2_200);

/// Carries the sender's datagrams to the bridge, each [`DELAY`] after it
/// came once `slow`, and the bridge's NACKs back at once.
fn relay(sock: UdpSocket, bridge: SocketAddr, slow: Arc<AtomicBool>, stop: Arc<AtomicBool>) {
    sock.set_read_timeout(Some(Duration::from_millis(1)))
        .expect("the relay's timeout");
    let mut buf = [0u8; 2048];
    let mut sender: Option<SocketAddr> = None;
    let mut held: VecDeque<(Instant, Vec<u8>)> = VecDeque::new();
    while !stop.load(Ordering::Relaxed) {
        if let Ok((n, from)) = sock.recv_from(&mut buf) {
            if from == bridge {
                if let Some(s) = sender {
                    let _ = sock.send_to(&buf[..n], s);
                }
            } else {
                sender = Some(from);
                let wait = if slow.load(Ordering::Relaxed) {
                    DELAY
                } else {
                    Duration::ZERO
                };
                held.push_back((Instant::now() + wait, buf[..n].to_vec()));
            }
        }
        while held.front().is_some_and(|h| h.0 <= Instant::now()) {
            if let Some((_, d)) = held.pop_front() {
                let _ = sock.send_to(&d, bridge);
            }
        }
    }
}

#[test]
fn a_bridge_plays_on_when_the_path_s_delay_stays_past_the_ceiling() {
    let _one = one_device::hold();
    let lo = Ipv4Addr::LOCALHOST;
    let any = SocketAddr::new(lo.into(), 0);
    let dir = tempfile::tempdir().unwrap();
    let options = Options::new(dir.path().join("bridge.toml"));
    let bridge = Bridge::start_on(
        &Place::Ip(lo),
        any,
        lo.into(),
        "far-delay-test",
        &options,
        Clock::System,
    )
    .expect("the bridge started");
    let sock = UdpSocket::bind(any).unwrap();
    let relay_addr = sock.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let slow = Arc::new(AtomicBool::new(false));
    let relaying = {
        let (slow, stop, to) = (Arc::clone(&slow), Arc::clone(&stop), bridge.stream_addr());
        std::thread::spawn(move || relay(sock, to, slow, stop))
    };
    let sending = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut s = Sender::new(any, relay_addr, RATE).expect("the sender");
            let mut next = Instant::now();
            while !stop.load(Ordering::Relaxed) {
                next += Duration::from_millis(5);
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
                s.send(&[0.5f32; FRAMES * 2]);
            }
        })
    };
    std::thread::sleep(Duration::from_secs(3));
    let calm = bridge.status().far;
    assert!(calm.playing, "{}", bridge.status().line());
    slow.store(true, Ordering::Relaxed);
    // The hold (2.2 s), a second of late datagrams, the new start's
    // buffer (1.5 s), and room for a loaded box.
    std::thread::sleep(Duration::from_secs(8));
    let back = bridge.status().far;
    std::thread::sleep(Duration::from_secs(5));
    let after = bridge.status().far;
    let line = bridge.status().line();
    stop.store(true, Ordering::Relaxed);
    sending.join().expect("the sender thread");
    relaying.join().expect("the relay thread");
    assert!(matches!(bridge.stop(), Stopped::Done));
    println!("{line}");
    assert_eq!(calm.counts.restarts, 0);
    assert_eq!(after.counts.restarts, 1, "{line}");
    assert!(after.playing && after.fill_ms > 1_000.0, "{line}");
    let received = after.counts.received - back.counts.received;
    assert!(received > 900, "{received} of 1000 in 5 s: {line}");
    assert_eq!(after.counts.concealed, back.counts.concealed, "{line}");
}
