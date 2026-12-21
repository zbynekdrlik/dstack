// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use super::*;
use crate::media::rx::kring::RingInfo;

fn state(packets: u64, lost: u64, full_reads: u64, bad_slots: u64, unrouted: u64) -> KernelRing {
    KernelRing {
        info: RingInfo {
            if_index: 7,
            slots: 4096,
            steal: false,
        },
        detached: false,
        matches: 2,
        packets,
        unrouted,
        bad_slots,
        lost,
        full_reads,
        copies: 0,
    }
}

#[test]
fn a_minute_s_rise_is_each_count_against_the_last_look() {
    let mut m = RingMinute::new();
    assert_eq!(m.rose(None), None, "no ring, no line");
    let first = m.rose(Some(state(10, 1, 2, 3, 4))).unwrap();
    assert_eq!(
        first,
        RingRise {
            packets: 10,
            lost: 1,
            full_reads: 2,
            bad_slots: 3,
            unrouted: 4,
            detached: false
        }
    );
    let r = m.rose(Some(state(25, 7, 2, 4, 9))).unwrap();
    assert_eq!(
        r,
        RingRise {
            packets: 15,
            lost: 6,
            full_reads: 0,
            bad_slots: 1,
            unrouted: 5,
            detached: false
        }
    );
    let mut gone = state(25, 7, 2, 4, 9);
    gone.detached = true;
    assert!(m.rose(Some(gone)).unwrap().detached, "the detach once");
    assert!(!m.rose(Some(gone)).unwrap().detached);
}

#[test]
fn a_loss_a_full_ring_or_a_bad_slot_warns_packets_of_no_flow_inform() {
    crate::test_log::undecided();
    let quiet = RingRise {
        packets: 100,
        ..RingRise::default()
    };
    let at = |r: RingRise| crate::test_log::capture_at(tracing::Level::INFO, || log(&r));
    assert_eq!(at(quiet), "");
    for r in [
        RingRise { lost: 1, ..quiet },
        RingRise {
            full_reads: 1,
            ..quiet
        },
        RingRise {
            bad_slots: 1,
            ..quiet
        },
    ] {
        let text = at(r);
        assert!(text.contains("WARN"), "{text}");
        assert!(text.contains("packets lost or at risk"), "{text}");
    }
    let text = at(RingRise {
        lost: 6,
        unrouted: 2,
        ..quiet
    });
    assert!(
        text.contains("lost=6 full_reads=0 bad_slots=0 unrouted=2 packets=100"),
        "{text}"
    );
    let text = at(RingRise {
        unrouted: 3,
        ..quiet
    });
    assert!(text.contains("INFO"), "{text}");
    assert!(text.contains("packets of no flow"), "{text}");
    assert!(!text.contains("WARN"), "{text}");
    let text = at(RingRise {
        detached: true,
        ..quiet
    });
    assert!(
        text.contains("RX kernel ring detached by the filter"),
        "{text}"
    );
    assert_eq!(text.lines().count(), 1, "{text}");
}

/// dstack #464: `ahead` falls by what only the sockets got, and keeps when
/// neither side got it.
#[test]
fn the_sides_tell_a_ring_s_loss_from_one_before_it() {
    let at = |packets, copies| {
        let mut k = state(packets, 0, 0, 0, 0);
        k.copies = copies;
        Some(k)
    };
    let mut s = RingSides::new();
    let first = s.look(at(100, 95)).unwrap();
    assert_eq!(
        (first.ahead, first.ahead_1s, first.ahead_2s),
        (5, None, None)
    );
    let kept = s.look(at(200, 195)).unwrap();
    assert_eq!(
        (kept.ahead, kept.ahead_1s, kept.ahead_2s),
        (5, Some(5), None)
    );
    let fell = s.look(at(290, 295)).unwrap();
    assert_eq!(
        (fell.ahead, fell.ahead_1s, fell.ahead_2s),
        (-5, Some(5), Some(5))
    );
    // The loss counted a look later still shows against two looks back.
    let later = s.look(at(390, 395)).unwrap();
    assert_eq!(
        (later.ahead, later.ahead_1s, later.ahead_2s),
        (-5, Some(-5), Some(5))
    );
    assert_eq!((fell.packets, fell.copies), (290, 295));
}

#[test]
fn a_ring_without_socket_copies_has_no_sides_and_starts_over() {
    let mut s = RingSides::new();
    assert!(s.look(None).is_none());
    s.look(Some(state(9, 0, 0, 0, 0))).unwrap();
    let mut gone = state(9, 0, 0, 0, 0);
    gone.detached = true;
    assert!(s.look(Some(gone)).is_none());
    let back = s.look(Some(state(9, 0, 0, 0, 0))).unwrap();
    assert_eq!((back.ahead_1s, back.ahead_2s), (None, None));
    let mut steal = state(9, 0, 0, 0, 0);
    steal.info.steal = true;
    assert!(s.look(Some(steal)).is_none());
}
