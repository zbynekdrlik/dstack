// SPDX-License-Identifier: MIT OR Apache-2.0

use std::net::Ipv4Addr;

use super::*;

const S: u64 = 1_000_000_000;

fn target() -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 7), 31849)
}

fn ports() -> [u16; MAX_FLOWS] {
    std::array::from_fn(|k| 29800 + k as u16)
}

fn welcome(status: Status, flow_port: u16) -> Welcome {
    Welcome {
        flow_port,
        status,
        history: 256,
        lease_ms: 3000,
    }
}

/// The HELLOs and silences `due` gives at `now`.
fn due(c: &mut Client, now: u64) -> (Vec<(usize, SocketAddrV4)>, Vec<usize>) {
    let (mut h, mut s) = (Vec::new(), Vec::new());
    c.due(now, |slot, to| h.push((slot, to)), |slot, _| s.push(slot));
    (h, s)
}

#[test]
fn nothing_is_sent_without_a_target() {
    let mut c = Client::default();
    assert_eq!(due(&mut c, 0), (vec![], vec![]));
    assert_eq!(due(&mut c, 10 * S), (vec![], vec![]));
    assert_eq!(c.state(0), None);
}

#[test]
fn a_target_is_asked_at_once_then_every_second() {
    let mut c = Client::default();
    assert!(c.follow(2, Some(target()), 5 * S));
    assert!(!c.follow(2, Some(target()), 5 * S), "the same target");
    assert_eq!(due(&mut c, 5 * S).0, [(2, target())]);
    assert_eq!(c.state(2), Some(State::Asking));
    assert_eq!(due(&mut c, 6 * S - 1).0, []);
    assert_eq!(due(&mut c, 6 * S).0, [(2, target())]);
}

#[test]
fn a_granted_welcome_from_the_target_makes_the_lease_live() {
    let mut c = Client::default();
    c.follow(1, Some(target()), 0);
    due(&mut c, 0);
    let from = SocketAddr::V4(target());
    assert_eq!(
        c.welcome(S, from, &welcome(Status::Granted, 29801), &ports()),
        Some((1, Some(State::Granted)))
    );
    assert_eq!(c.until(1), 4 * S);
    // A renewal changes no state, and moves the lease.
    assert_eq!(
        c.welcome(2 * S, from, &welcome(Status::Granted, 29801), &ports()),
        Some((1, None))
    );
    assert_eq!(c.until(1), 5 * S);
    assert_eq!(c.resend_slot(5 * S - 1, from, 29801, &ports()), Some(1));
    assert_eq!(c.resend_slot(5 * S, from, 29801, &ports()), None, "ended");
}

#[test]
fn a_welcome_from_anyone_but_the_target_or_for_another_port_counts_nothing() {
    let mut c = Client::default();
    c.follow(1, Some(target()), 0);
    due(&mut c, 0);
    let other_port = SocketAddr::V4(SocketAddrV4::new(*target().ip(), 31850));
    let other_ip = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 8), 31849));
    let g = welcome(Status::Granted, 29801);
    assert_eq!(c.welcome(S, other_port, &g, &ports()), None);
    assert_eq!(c.welcome(S, other_ip, &g, &ports()), None);
    let from = SocketAddr::V4(target());
    assert_eq!(
        c.welcome(S, from, &welcome(Status::Granted, 29802), &ports()),
        None,
        "slot 2's port: slot 2 has no target"
    );
    assert_eq!(c.until(1), 0);
    assert_eq!(c.state(1), Some(State::Asking));
}

#[test]
fn a_refusal_keeps_its_reason_and_no_lease() {
    for status in [Status::NoFlow, Status::TooWide] {
        let mut c = Client::default();
        c.follow(0, Some(target()), 0);
        due(&mut c, 0);
        let from = SocketAddr::V4(target());
        c.welcome(S, from, &welcome(Status::Granted, 29800), &ports());
        assert_eq!(
            c.welcome(2 * S, from, &welcome(status, 29800), &ports()),
            Some((0, Some(State::Refused(status))))
        );
        assert_eq!(c.until(0), 0);
        assert_eq!(c.resend_slot(2 * S, from, 29800, &ports()), None);
    }
}

#[test]
fn no_welcome_within_a_lease_time_is_silent_once() {
    let mut c = Client::default();
    c.follow(0, Some(target()), 0);
    due(&mut c, 0);
    assert_eq!(due(&mut c, LEASE_NS - 1).1, Vec::<usize>::new());
    assert_eq!(due(&mut c, LEASE_NS).1, [0]);
    assert_eq!(c.state(0), Some(State::Silent));
    assert_eq!(due(&mut c, LEASE_NS + 5 * S).1, Vec::<usize>::new(), "once");
    // The HELLOs go on, and a WELCOME brings it back.
    assert_eq!(due(&mut c, LEASE_NS + 6 * S).0.len(), 1);
    let from = SocketAddr::V4(target());
    assert_eq!(
        c.welcome(9 * S, from, &welcome(Status::Granted, 29800), &ports()),
        Some((0, Some(State::Granted)))
    );
}

#[test]
fn a_lease_not_renewed_in_time_is_silent() {
    let mut c = Client::default();
    c.follow(0, Some(target()), 0);
    due(&mut c, 0);
    let from = SocketAddr::V4(target());
    c.welcome(0, from, &welcome(Status::Granted, 29800), &ports());
    assert_eq!(due(&mut c, 3 * S - 1).1, Vec::<usize>::new());
    assert_eq!(due(&mut c, 3 * S).1, [0]);
    assert_eq!((c.until(0), c.state(0)), (0, Some(State::Silent)));
}

#[test]
fn a_target_change_ends_the_lease_and_asks_the_new_one_at_once() {
    let mut c = Client::default();
    c.follow(0, Some(target()), 0);
    due(&mut c, 0);
    let from = SocketAddr::V4(target());
    c.welcome(0, from, &welcome(Status::Granted, 29800), &ports());
    let other = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 9), 31848);
    assert!(c.follow(0, Some(other), S / 2));
    assert_eq!((c.until(0), c.state(0)), (0, None));
    assert_eq!(due(&mut c, S / 2).0, [(0, other)]);
    assert!(c.follow(0, None, S));
    assert_eq!(due(&mut c, 9 * S), (vec![], vec![]));
    assert_eq!(c.target(0), None);
}

#[test]
fn a_slot_past_the_flows_is_ignored() {
    let mut c = Client::default();
    assert!(!c.follow(MAX_FLOWS, Some(target()), 0));
    assert_eq!((c.until(MAX_FLOWS), c.state(MAX_FLOWS)), (0, None));
}

#[test]
fn a_slot_with_no_socket_never_matches() {
    let mut c = Client::default();
    c.follow(0, Some(target()), 0);
    let mut p = ports();
    p[0] = 0;
    let from = SocketAddr::V4(target());
    assert_eq!(c.welcome(0, from, &welcome(Status::Granted, 0), &p), None);
}
