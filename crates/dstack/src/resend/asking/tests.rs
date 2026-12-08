// SPDX-License-Identifier: MIT OR Apache-2.0

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::*;

fn bytes(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|k| (k as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

#[test]
fn a_packet_comes_out_as_it_went_in_with_its_slot() {
    let a = Asking::new();
    let mut out = [0u8; MAX_RESENT_PACKET];
    assert_eq!(a.pop(&mut out), None);
    for (slot, len) in [(0, 9), (31, 1464), (7, MAX_RESENT_PACKET), (3, 13)] {
        let p = bytes(len, slot as u8);
        assert!(a.push(slot, &p));
        assert_eq!(a.pop(&mut out), Some((slot, len)));
        assert_eq!(&out[..len], &p[..]);
    }
    assert_eq!(a.pop(&mut out), None);
}

#[test]
fn a_full_queue_refuses_and_keeps_its_order() {
    let a = Asking::new();
    for k in 0..QUEUE {
        assert!(a.push(1, &bytes(20, k as u8)), "packet {k}");
    }
    assert!(!a.push(1, &bytes(20, 99)), "full");
    let mut out = [0u8; MAX_RESENT_PACKET];
    assert_eq!(a.pop(&mut out), Some((1, 20)));
    assert_eq!(&out[..20], &bytes(20, 0)[..]);
    assert!(a.push(1, &bytes(20, 100)), "room again");
    for k in 1..QUEUE {
        assert_eq!(a.pop(&mut out), Some((1, 20)));
        assert_eq!(&out[..20], &bytes(20, k as u8)[..], "packet {k}");
    }
    assert_eq!(a.pop(&mut out), Some((1, 20)));
    assert_eq!(&out[..20], &bytes(20, 100)[..]);
    assert_eq!(a.pop(&mut out), None);
}

#[test]
fn a_packet_too_long_or_a_slot_past_the_flows_is_refused() {
    let a = Asking::new();
    assert!(!a.push(0, &bytes(MAX_RESENT_PACKET + 1, 0)));
    assert!(!a.push(MAX_FLOWS, &bytes(10, 0)));
    assert!(a.push(MAX_FLOWS - 1, &bytes(10, 0)));
    let mut out = [0u8; MAX_RESENT_PACKET];
    assert_eq!(a.pop(&mut out), Some((MAX_FLOWS - 1, 10)));
}

#[test]
fn one_producer_and_one_consumer_lose_and_tear_nothing() {
    let a = Arc::new(Asking::new());
    const N: usize = 20_000;
    let producer = {
        let a = Arc::clone(&a);
        std::thread::spawn(move || {
            let mut k = 0usize;
            let deadline = Instant::now() + Duration::from_secs(20);
            while k < N && Instant::now() < deadline {
                let p = bytes(100 + k % 900, k as u8);
                if a.push(k % MAX_FLOWS, &p) {
                    k += 1;
                } else {
                    std::thread::yield_now();
                }
            }
            k
        })
    };
    let mut out = [0u8; MAX_RESENT_PACKET];
    let mut k = 0usize;
    let deadline = Instant::now() + Duration::from_secs(20);
    while k < N && Instant::now() < deadline {
        match a.pop(&mut out) {
            Some((slot, len)) => {
                assert_eq!((slot, len), (k % MAX_FLOWS, 100 + k % 900), "packet {k}");
                assert_eq!(&out[..len], &bytes(len, k as u8)[..], "packet {k}");
                k += 1;
            }
            None => std::thread::yield_now(),
        }
    }
    assert_eq!((producer.join().unwrap(), k), (N, N));
}

#[test]
fn a_target_and_a_lease_are_read_back() {
    let a = Asking::new();
    let to = SocketAddrV4::new(Ipv4Addr::new(10, 1, 2, 3), 31850);
    assert_eq!(a.target(4), None);
    a.set_target(4, Some(to));
    assert_eq!((a.target(4), a.target(5)), (Some(to), None));
    let zero = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0);
    a.set_target(5, Some(zero));
    assert_eq!(a.target(5), Some(zero), "no address is still a target");
    a.set_target(4, None);
    assert_eq!(a.target(4), None);
    a.set_target(MAX_FLOWS, Some(to));
    assert_eq!(a.target(MAX_FLOWS), None);
    assert!(!a.live(4, 0));
    a.set_lease(4, 100);
    assert!(a.live(4, 99) && !a.live(4, 100));
    a.set_lease(MAX_FLOWS, 100);
    assert!(!a.live(MAX_FLOWS, 0));
}

#[test]
fn counts_rise_per_slot() {
    let a = Asking::new();
    AskStats::add(&a.stats(3).recovered, 2);
    AskStats::add(&a.stats(3).asked, 5);
    let before = a.counts(3);
    AskStats::add(&a.stats(3).recovered, 1);
    let d = a.counts(3).since(&before);
    assert_eq!(
        d,
        AskCounts {
            recovered: 1,
            ..AskCounts::default()
        }
    );
    assert!(!d.is_zero() && a.counts(2).is_zero());
    assert_eq!(a.counts(MAX_FLOWS), AskCounts::default());
}

#[test]
fn send_now_sends_and_the_socket_is_kept_once() {
    let a = Asking::new();
    let to = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    to.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let SocketAddr::V4(dest) = to.local_addr().unwrap() else {
        panic!("v4")
    };
    let first = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = first.local_addr().unwrap().port();
    a.set_socket(first);
    a.set_socket(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap());
    let s = a.socket().unwrap();
    assert_eq!(s.local_addr().unwrap().port(), port, "the first kept");
    assert_eq!(send_now(s, b"nack", dest).unwrap(), 4);
    let mut buf = [0u8; 16];
    let (n, from) = to.recv_from(&mut buf).unwrap();
    assert_eq!((&buf[..n], from.port()), (&b"nack"[..], port));
}
