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
