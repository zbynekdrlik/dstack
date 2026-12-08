// SPDX-License-Identifier: MIT OR Apache-2.0

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::*;

/// A source of resends.
fn src(k: u8) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, k), 31848 + u16::from(k))
}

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
        assert!(a.push(slot, src(slot as u8), &p));
        assert_eq!(a.pop(&mut out), Some((slot, Some(src(slot as u8)), len)));
        assert_eq!(&out[..len], &p[..]);
    }
    assert_eq!(a.pop(&mut out), None);
}

#[test]
fn a_full_queue_refuses_and_keeps_its_order() {
    let a = Asking::new();
    for k in 0..QUEUE {
        assert!(a.push(1, src(1), &bytes(20, k as u8)), "packet {k}");
    }
    assert!(!a.push(1, src(1), &bytes(20, 99)), "full");
    let mut out = [0u8; MAX_RESENT_PACKET];
    assert_eq!(a.pop(&mut out), Some((1, Some(src(1)), 20)));
    assert_eq!(&out[..20], &bytes(20, 0)[..]);
    assert!(a.push(1, src(1), &bytes(20, 100)), "room again");
    for k in 1..QUEUE {
        assert_eq!(a.pop(&mut out), Some((1, Some(src(1)), 20)));
        assert_eq!(&out[..20], &bytes(20, k as u8)[..], "packet {k}");
    }
    assert_eq!(a.pop(&mut out), Some((1, Some(src(1)), 20)));
    assert_eq!(&out[..20], &bytes(20, 100)[..]);
    assert_eq!(a.pop(&mut out), None);
}

#[test]
fn a_packet_too_long_or_a_slot_past_the_flows_is_refused() {
    let a = Asking::new();
    assert!(!a.push(0, src(1), &bytes(MAX_RESENT_PACKET + 1, 0)));
    assert!(!a.push(MAX_FLOWS, src(1), &bytes(10, 0)));
    assert!(a.push(MAX_FLOWS - 1, src(1), &bytes(10, 0)));
    let mut out = [0u8; MAX_RESENT_PACKET];
    assert_eq!(a.pop(&mut out), Some((MAX_FLOWS - 1, Some(src(1)), 10)));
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
                if a.push(k % MAX_FLOWS, src(k as u8), &p) {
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
            Some((slot, from, len)) => {
                assert_eq!(
                    (slot, from, len),
                    (k % MAX_FLOWS, Some(src(k as u8)), 100 + k % 900),
                    "packet {k}"
                );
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
    a.set_target(MAX_FLOWS, Some(to));
    a.set_lease(MAX_FLOWS, Some(to), 100);
    assert!(a.leased(MAX_FLOWS, 0).is_none());
}

#[test]
fn a_lease_lives_only_for_the_target_that_granted_it() {
    let a = Asking::new();
    let (one, two) = (src(1), src(2));
    a.set_target(4, Some(one));
    assert!(a.leased(4, 0).is_none(), "no lease yet");
    a.set_lease(4, Some(one), 100);
    assert!(a.leased(4, 99).is_some() && a.leased(4, 100).is_none());
    // The control side moved the slot to another source: the lease of the
    // first never counts for it, until the second grants its own.
    a.set_target(4, Some(two));
    assert!(a.leased(4, 0).is_none(), "another source");
    a.set_lease(4, Some(two), 0);
    assert!(a.leased(4, 0).is_none(), "not granted yet");
    a.set_lease(4, Some(two), 50);
    assert!(a.leased(4, 49).is_some());
    // Back to the first: its old lease does not come back with it.
    a.set_target(4, Some(one));
    assert!(a.leased(4, 0).is_none());
    // A lease of no target never lives, even for a target of no address.
    let zero = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0);
    a.set_target(5, Some(zero));
    a.set_lease(5, None, 100);
    assert!(a.leased(5, 0).is_none());
    a.set_lease(5, Some(zero), 100);
    assert!(a.leased(5, 0).is_some());
}

#[test]
fn stats_past_the_slots_read_the_last_slot_s_and_never_panic() {
    let a = Asking::new();
    assert!(std::ptr::eq(a.stats(MAX_FLOWS), a.stats(MAX_FLOWS - 1)));
    assert!(std::ptr::eq(a.stats(usize::MAX), a.stats(MAX_FLOWS - 1)));
    assert!(!std::ptr::eq(a.stats(0), a.stats(1)));
}

#[test]
fn a_lent_socket_sends_without_waiting_and_leaves_the_endpoint_s_read_timed() {
    let s = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    s.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
    let lent = lend(&s).unwrap();
    assert_eq!(lent.local_addr().unwrap(), s.local_addr().unwrap());
    let mut buf = [0u8; 8];
    if cfg!(windows) {
        // Non-blocking: nothing to read is at once an error.
        let t = Instant::now();
        assert!(lent.recv_from(&mut buf).is_err());
        assert!(t.elapsed() < Duration::from_millis(15), "{:?}", t.elapsed());
    } else {
        // The endpoint's read still waits its timeout (the file status is
        // shared on Linux: never made non-blocking).
        let t = Instant::now();
        assert!(s.recv_from(&mut buf).is_err());
        assert!(
            t.elapsed() >= Duration::from_millis(15),
            "{:?}",
            t.elapsed()
        );
    }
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

#[test]
fn leased_names_the_target_that_granted_the_lease() {
    let a = Asking::new();
    a.set_target(2, Some(src(1)));
    assert_eq!(a.leased(2, 0), None);
    a.set_lease(2, Some(src(1)), 10);
    assert_eq!((a.leased(2, 9), a.leased(2, 10)), (Some(src(1)), None));
    a.set_target(2, Some(src(2)));
    assert_eq!(a.leased(2, 0), None, "the target moved");
    assert_eq!(a.leased(MAX_FLOWS, 0), None);
}

/// dstack #524: the endpoint's client state of each slot, for the info
/// port's state read, and the lease's end as set.
#[test]
fn a_slot_s_client_state_and_lease_end_are_read_back() {
    use super::super::client::State;
    use super::super::wire::Status;
    let a = Asking::new();
    let states = [
        State::Asking,
        State::Granted,
        State::Refused(Status::NoFlow),
        State::Refused(Status::TooWide),
        State::Silent,
    ];
    for (k, s) in states.into_iter().enumerate() {
        assert_eq!(state_code(Some(s)), k as u8 + 1);
        assert_eq!(state_of_code(k as u8 + 1), Some(s));
        a.set_state(k, Some(s));
    }
    for (k, s) in states.into_iter().enumerate() {
        assert_eq!(a.state(k), Some(s), "slot {k}");
    }
    assert_eq!(a.state(7), None, "never set");
    a.set_state(1, None);
    assert_eq!(a.state(1), None);
    assert_eq!(state_code(None), 0);
    assert_eq!(state_code(Some(State::Refused(Status::Granted))), 0);
    assert_eq!((state_of_code(0), state_of_code(6)), (None, None));
    a.set_state(MAX_FLOWS, Some(State::Granted));
    assert_eq!(a.state(MAX_FLOWS), None, "past the slots: ignored");
    a.set_lease(4, Some(src(1)), 1234);
    assert_eq!((a.lease_until(4), a.lease_until(5)), (1234, 0));
    assert_eq!(a.lease_until(MAX_FLOWS), 0);
}
