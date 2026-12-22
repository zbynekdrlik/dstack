// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use std::net::{Ipv4Addr, SocketAddrV4};

use super::super::RxDestinations;
use super::super::fixture::{TestDevice, TestRing, attached};
use super::*;

const IP: Ipv4Addr = Ipv4Addr::LOCALHOST;
const SEC: u64 = 1_000_000_000;

fn pair() -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::new(239, 69, 0, 1), 4321)
}

/// A source with `ring` open, its table holding [`pair`].
fn open_on(ring: &TestRing, device: &TestDevice) -> Shared {
    let s = Shared::default();
    assert!(s.attach(attached(ring, device)));
    s.program(&RxDestinations {
        generation: 1,
        pairs: vec![pair()],
    });
    s
}

fn closed(device: &TestDevice) -> bool {
    Arc::strong_count(&device.refuse) == 1
}

#[test]
fn a_stay_is_past_once_the_count_moved_on_or_when_there_was_none() {
    let s = Section::default();
    assert!(s.past(s.count()), "nobody inside");
    s.enter();
    let inside = s.count();
    assert!(!s.past(inside));
    s.leave();
    assert!(s.past(inside), "it left");
    // The reader's next stay is not the one seen.
    s.enter();
    assert!(s.past(inside));
    assert!(!s.past(s.count()));
}

#[test]
fn a_ring_stays_open_while_either_reader_is_inside_however_long() {
    for (name, section) in [
        ("drain", (|s| &s.drain) as fn(&Shared) -> &Section),
        ("look", |s| &s.look),
    ] {
        let ring = TestRing::new(64);
        let device = TestDevice::default();
        let s = open_on(&ring, &device);
        section(&s).enter();
        ring.detach();
        s.done_with(1);
        for at in [1, 2, 100] {
            assert!(!s.tend(at * SEC, IP));
            assert!(!closed(&device), "{name} inside at {at} s");
        }
        // A new stay gets no ring any more, so the first one's end is
        // enough.
        section(&s).leave();
        section(&s).enter();
        // SAFETY: inside a section; nothing of it is kept.
        assert!(unsafe { s.live() }.is_none());
        assert!(!s.tend(101 * SEC, IP));
        assert!(closed(&device), "{name} left");
    }
}

#[test]
fn each_reader_s_use_of_the_ring_is_one_stay() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let s = open_on(&ring, &device);
    assert!(s.copies(pair()));
    assert_eq!((s.look.count(), s.drain.count()), (2, 0), "in and out");
    let live = s.enter_ring().expect("open");
    assert_eq!((live.number, live.mem.bytes()), (1, ring.mem().bytes()));
    assert_eq!((s.look.count(), s.drain.count()), (2, 1), "inside");
    s.leave_ring();
    assert_eq!(s.drain.count(), 2);
    ring.detach();
    assert!(!s.copies(pair()), "no copy of a detached ring");
    s.done_with(1);
    s.tend(SEC, IP);
    assert!(closed(&device));
    // Without a ring too.
    assert!(!s.copies(pair()));
    assert!(s.enter_ring().is_none());
    s.leave_ring();
    assert_eq!((s.look.count(), s.drain.count()), (6, 4));
}

#[test]
fn a_table_for_a_closed_ring_goes_nowhere_and_the_next_ring_gets_it_whole() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let s = open_on(&ring, &device);
    ring.detach();
    s.done_with(1);
    assert!(!s.tend(0, IP));
    let dest = |generation| RxDestinations {
        generation,
        pairs: vec![pair()],
    };
    s.program(&dest(2));
    assert_eq!(s.view().unwrap().matches, 0);
    let (again, fresh) = (TestRing::new(64), TestDevice::default());
    s.offer(Ok(attached(&again, &fresh)));
    assert!(s.tend(5 * SEC, IP), "opened: its table is to be set");
    // The generation the closed ring had is news to this one.
    s.program(&dest(1));
    assert_eq!(
        super::super::fixture::tables(&fresh),
        vec![vec![pair()]],
        "set"
    );
    assert!(s.copies(pair()));
    // One ring at a time.
    assert!(!s.attach(attached(&ring, &TestDevice::default())));
    assert!(!s.tend(6 * SEC, IP), "open: nothing to do");
}
