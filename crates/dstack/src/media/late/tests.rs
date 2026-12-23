use super::*;
use std::cell::RefCell;

const S: u64 = EVERY_NS;

/// Counts and peaks a test sets per slot; a take empties the peak and the
/// time since an escape.
struct Lanes {
    counts: RefCell<[LateCounts; MAX_FLOWS]>,
}

impl Lanes {
    fn new() -> Self {
        Lanes {
            counts: RefCell::new([LateCounts::default(); MAX_FLOWS]),
        }
    }
    fn set(&self, slot: usize, count: u64, peak: u64) {
        let mut c = self.counts.borrow_mut();
        c[slot].packets = count;
        c[slot].age_peak_ns = peak;
    }
    fn set_relayed(&self, slot: usize, relayed: u64, since_escape_ns: u64) {
        let mut c = self.counts.borrow_mut();
        c[slot].relayed = relayed;
        c[slot].since_escape_ns = Some(since_escape_ns);
    }
    fn look(&self, w: &mut LateWatch, now: u64) -> Vec<Late> {
        w.look(now, |s| {
            let mut c = self.counts.borrow_mut();
            let now = c[s];
            c[s].age_peak_ns = 0;
            c[s].since_escape_ns = None;
            now
        })
    }
}

#[test]
fn the_first_look_only_learns_the_counts() {
    let lanes = Lanes::new();
    // Late packets from before the watch started (a flow already running).
    lanes.set(3, 500, 12_000_000);
    let mut w = LateWatch::new();
    assert_eq!(lanes.look(&mut w, 7 * S), []);
    assert_eq!(lanes.look(&mut w, 8 * S), [], "nothing new");
}

#[test]
fn a_rise_is_reported_once_with_its_second_s_peak() {
    let lanes = Lanes::new();
    let mut w = LateWatch::new();
    lanes.look(&mut w, 0);
    lanes.set(2, 24, 17_448_000);
    lanes.set(5, 0, 900_000);
    assert_eq!(
        lanes.look(&mut w, S),
        [Late {
            slot: 2,
            packets: 24,
            age_peak_ns: 17_448_000,
            relayed: 0,
            since_escape_ns: None
        }]
    );
    // The next second: no rise, nothing (the peak taken was this second's).
    lanes.set(2, 24, 800_000);
    assert_eq!(lanes.look(&mut w, 2 * S), []);
    // A second rise counts only the new packets.
    lanes.set(2, 30, 11_000_000);
    lanes.set(31, 1, 10_001_000);
    assert_eq!(
        lanes.look(&mut w, 3 * S),
        [
            Late {
                slot: 2,
                packets: 6,
                age_peak_ns: 11_000_000,
                relayed: 0,
                since_escape_ns: None
            },
            Late {
                slot: 31,
                packets: 1,
                age_peak_ns: 10_001_000,
                relayed: 0,
                since_escape_ns: None
            }
        ]
    );
}

#[test]
fn a_report_says_how_many_late_packets_the_relay_sent_and_how_soon_after_an_escape() {
    // dstack #177: a pass ~1 ms late on every slot at once; whose was it?
    let lanes = Lanes::new();
    let mut w = LateWatch::new();
    lanes.set(4, 10, 0);
    lanes.set_relayed(4, 3, 0);
    lanes.look(&mut w, 0);
    // Two late packets, one sent by the relay, 600 us after an escape began.
    lanes.set(4, 12, 1_088_000);
    lanes.set_relayed(4, 4, 600_000);
    assert_eq!(
        lanes.look(&mut w, S),
        [Late {
            slot: 4,
            packets: 2,
            age_peak_ns: 1_088_000,
            relayed: 1,
            since_escape_ns: Some(600_000),
        }]
    );
    // The TX thread's own late packet a second later: none relayed, and the
    // time since the escape is that second's, not the last report's.
    lanes.set(4, 13, 1_016_000);
    assert_eq!(
        lanes.look(&mut w, 2 * S),
        [Late {
            slot: 4,
            packets: 1,
            age_peak_ns: 1_016_000,
            relayed: 0,
            since_escape_ns: None,
        }]
    );
}

#[test]
fn the_watch_looks_once_a_second_and_keeps_counts_between() {
    let lanes = Lanes::new();
    let mut w = LateWatch::new();
    lanes.look(&mut w, 10 * S);
    lanes.set(0, 4, 2_000_000);
    // Ticks inside the second: no look, the peak not taken.
    assert_eq!(lanes.look(&mut w, 10 * S + S / 10), []);
    assert_eq!(lanes.look(&mut w, 11 * S - 1), []);
    assert_eq!(lanes.counts.borrow()[0].age_peak_ns, 2_000_000);
    assert_eq!(
        lanes.look(&mut w, 11 * S),
        [Late {
            slot: 0,
            packets: 4,
            age_peak_ns: 2_000_000,
            relayed: 0,
            since_escape_ns: None
        }]
    );
    assert_eq!(lanes.counts.borrow()[0].age_peak_ns, 0, "taken at the look");
}

#[test]
fn a_count_that_starts_again_is_no_rise() {
    // A device restart in a test or a counter read back lower: no report,
    // the lower count learned.
    let lanes = Lanes::new();
    let mut w = LateWatch::new();
    lanes.set(1, 100, 0);
    lanes.look(&mut w, 0);
    lanes.set(1, 3, 5_000_000);
    assert_eq!(lanes.look(&mut w, S), []);
    lanes.set(1, 5, 6_000_000);
    assert_eq!(
        lanes.look(&mut w, 2 * S),
        [Late {
            slot: 1,
            packets: 2,
            age_peak_ns: 6_000_000,
            relayed: 0,
            since_escape_ns: None
        }]
    );
}

#[test]
fn the_loss_watch_reports_a_rise_in_gaps_or_drops_once_a_second() {
    let counts = RefCell::new([(0u64, 0u64, 0u64); MAX_FLOWS]);
    let mut w = RxWatch::new();
    let look = |w: &mut RxWatch, now| w.look(now, |s| counts.borrow()[s]);
    // Losses from before the watch started: learnt, not reported.
    counts.borrow_mut()[4] = (3, 96, 1);
    assert_eq!(look(&mut w, 0), []);
    // A gap of one packet on slot 4, drops on slot 9 only.
    counts.borrow_mut()[4] = (4, 128, 1);
    counts.borrow_mut()[9] = (0, 0, 2);
    assert_eq!(look(&mut w, S / 2), [], "inside the second");
    assert_eq!(
        look(&mut w, S),
        [
            Loss {
                slot: 4,
                gaps: 1,
                frames: 32,
                drops: 0
            },
            Loss {
                slot: 9,
                gaps: 0,
                frames: 0,
                drops: 2
            },
        ]
    );
    // Nothing new: quiet. A count read back lower is no loss.
    assert_eq!(look(&mut w, 2 * S), []);
    counts.borrow_mut()[4] = (0, 0, 0);
    assert_eq!(look(&mut w, 3 * S), []);
    counts.borrow_mut()[4] = (1, 8, 0);
    assert_eq!(
        look(&mut w, 4 * S),
        [Loss {
            slot: 4,
            gaps: 1,
            frames: 8,
            drops: 0
        }]
    );
}

/// dasio (2.11.2026): failed sends are named once a second with their
/// count and the last OS error; quiet seconds say nothing.
#[test]
fn the_send_watch_names_each_flow_s_new_failed_sends_with_the_os_error() {
    let mut w = SendWatch::new();
    let counts = |errors: [u64; 2], code: i32| {
        move |s: usize| match s {
            0 => (errors[0], 0, code),
            1 => (errors[1], 0, code),
            _ => (0, 0, 0),
        }
    };
    // The first look only learns.
    assert!(w.look(0, counts([5, 9], 0)).is_empty());
    // Within the second: nothing.
    assert!(w.look(EVERY_NS - 1, counts([50, 9], 10055)).is_empty());
    // A second on: slot 0 rose by 95.
    assert_eq!(
        w.look(EVERY_NS, counts([100, 9], 10055)),
        vec![SendErrors {
            slot: 0,
            errors: 95,
            retried: 0,
            os_error: 10055
        }]
    );
    // Both rise: one line each.
    let both = w.look(2 * EVERY_NS, counts([101, 12], 10035));
    assert_eq!(
        both.iter()
            .map(|e| (e.slot, e.errors, e.os_error))
            .collect::<Vec<_>>(),
        [(0, 1, 10035), (1, 3, 10035)]
    );
    // Quiet: nothing.
    assert!(w.look(3 * EVERY_NS, counts([101, 12], 10035)).is_empty());
}

/// dstack #1: a flow whose refused packets all went out on a retry is
/// reported too (not lost); one that lost packets as well is lost.
#[test]
fn the_send_watch_reports_retried_sends_apart_from_lost_ones() {
    let mut w = SendWatch::new();
    let counts = |errors: u64, retries: u64| {
        move |s: usize| match s {
            3 => (errors, retries, 10055),
            _ => (0, 0, 0),
        }
    };
    assert!(w.look(0, counts(2, 10)).is_empty());
    // Retries alone: reported, nothing lost.
    let r = w.look(EVERY_NS, counts(2, 14));
    assert_eq!(
        r,
        vec![SendErrors {
            slot: 3,
            errors: 0,
            retried: 4,
            os_error: 10055
        }]
    );
    assert!(!r[0].lost());
    // Both: lost.
    let r = w.look(2 * EVERY_NS, counts(3, 15));
    assert_eq!((r[0].errors, r[0].retried), (1, 1));
    assert!(r[0].lost());
    // Lost alone.
    let r = w.look(3 * EVERY_NS, counts(5, 15));
    assert_eq!((r[0].errors, r[0].retried), (2, 0));
    assert!(r[0].lost());
    // Quiet.
    assert!(w.look(4 * EVERY_NS, counts(5, 15)).is_empty());
}

/// dstack #1: the host frame sender's whole-batch refusals, once a second,
/// never per packet.
#[test]
fn the_host_watch_reports_refused_batches_once_a_second() {
    let mut w = HostWatch::new();
    // The first look only learns.
    assert_eq!(w.look(0, 4), None);
    assert_eq!(w.look(S - 1, 9), None, "between looks");
    assert_eq!(w.look(S, 9), Some(5));
    assert_eq!(w.look(2 * S, 9), None, "none since");
    assert_eq!(w.look(3 * S, 10), Some(1));
    assert_eq!(w.look(3 * S + 1, 12), None, "the next look is a second on");
    assert_eq!(w.look(4 * S, 12), Some(2));
}

/// dstack #485: at the same once-a-second look, the packets the passes
/// sent themselves because the relay thread's queue was full.
#[test]
fn the_host_watch_reports_a_full_relay_queue_once_a_second() {
    let mut w = HostWatch::new();
    assert_eq!(w.look_both(0, 0, 7), (None, None), "the first look learns");
    assert_eq!(w.look_both(S - 1, 0, 9), (None, None), "between looks");
    assert_eq!(w.look_both(S, 0, 9), (None, Some(2)));
    assert_eq!(w.look_both(2 * S, 3, 9), (Some(3), None), "none since");
    assert_eq!(w.look_both(3 * S, 4, 10), (Some(1), Some(1)));
    assert_eq!(w.look_both(4 * S, 4, 10), (None, None));
}

/// dstack #266: an empty peer name reads `-` in a line, any other as is.
#[test]
fn an_empty_peer_name_reads_a_dash() {
    assert_eq!(named(""), "-");
    assert_eq!(named("FOH-Card"), "FOH-Card");
}

/// dstack #278: the RX minute watch learns at its first look and then
/// gives each slot's reorders of the minute, once a minute.
#[test]
fn the_rx_minute_watch_gives_each_minute_s_reorders() {
    use super::{MINUTE_NS, RxMinute};
    use crate::media::rx::MAX_FLOWS;
    let counts = RefCell::new([0u64; MAX_FLOWS]);
    let mut w = RxMinute::default();
    let look = |w: &mut RxMinute, now| w.look(now, |s| counts.borrow()[s]);
    counts.borrow_mut()[2] = 7;
    let (first, rose) = look(&mut w, 5).unwrap();
    assert!(first);
    assert_eq!(rose[2], 7, "the first look learns all");
    counts.borrow_mut()[2] = 10;
    counts.borrow_mut()[31] = 1;
    assert_eq!(look(&mut w, 5 + MINUTE_NS - 1), None, "inside the minute");
    let (first, rose) = look(&mut w, 5 + MINUTE_NS).unwrap();
    assert!(!first);
    let mut want = [0u64; MAX_FLOWS];
    want[2] = 3;
    want[31] = 1;
    assert_eq!(rose, want);
    // A count read back lower is no reorder.
    counts.borrow_mut()[2] = 0;
    let (_, rose) = look(&mut w, 5 + 2 * MINUTE_NS).unwrap();
    assert_eq!(rose, [0; MAX_FLOWS]);
}

/// dstack #234: the holes line's counts are each a minute's rise of the
/// channels routed to the flow now, each ring's own rise (a channel routed
/// in brings none of its past), never below 0; the engine's re-bootstraps
/// too.
#[test]
fn the_rx_minute_watch_gives_each_flow_s_hole_rises() {
    use super::{HoleCounts, RxMinute};
    use crate::media::ring::Counters;
    let ring = |holes, late| Counters {
        holes,
        late,
        written: 1_000,
        duplicate: 9,
        early: 8,
        start_holes: 77,
    };
    let at = |holes, written_late, rx_late| HoleCounts {
        holes,
        written_late,
        rx_late,
    };
    let late = RefCell::new([0u64; 32]);
    let mut w = RxMinute::new();
    // RX 1 and 2 feed slot 3, RX 3 slot 4, RX 4 none.
    late.borrow_mut()[3] = 2;
    let rose = w.holes_rose(
        &[
            (Some(3), ring(10, 7)),
            (Some(3), ring(1, 1)),
            (Some(4), ring(2, 0)),
            (None, ring(50, 50)),
        ],
        |s| late.borrow()[s],
    );
    assert_eq!(
        (rose[3], rose[4], rose[0]),
        (at(11, 8, 2), at(2, 0, 0), at(0, 0, 0))
    );
    // RX 2 moves to slot 4 with its past: only its rise counts there.
    late.borrow_mut()[3] = 5;
    let rose = w.holes_rose(
        &[
            (Some(3), ring(15, 8)),
            (Some(4), ring(4, 3)),
            (Some(4), ring(2, 0)),
            (Some(4), ring(60, 50)),
        ],
        |s| late.borrow()[s],
    );
    assert_eq!((rose[3], rose[4]), (at(5, 1, 3), at(3 + 10, 2, 0)));
    // A count that fell rises by 0; a channel past the slots counts nowhere.
    let rose = w.holes_rose(&[(Some(3), ring(1, 1)), (Some(99), ring(500, 5))], |_| 0);
    assert_eq!(rose[3], at(0, 0, 0));
    assert!(rose.iter().all(|r| *r == at(0, 0, 0)), "{rose:?}");
    assert_eq!(w.rebootstraps_rose(4), 4);
    assert_eq!(w.rebootstraps_rose(6), 2);
    assert_eq!(w.rebootstraps_rose(1), 0, "an engine attached anew");
    assert_eq!(w.rebootstraps_rose(3), 2);
}

/// dstack #408: a lost packet's wall time from its media position, and no
/// date for a position ahead of now, past the age bound or unread.
#[test]
fn a_lost_packet_is_dated_on_the_wall_clock() {
    use super::{LOST_AGE_MAX_MS, lost_unix_ms};
    let wall = 1_800_000_000_000;
    // 48000 samples behind at 48 kHz: 1 s before the wall read.
    assert_eq!(
        lost_unix_ms(Some(1_000), Some(49_000), 48_000, wall),
        Some(wall - 1_000)
    );
    // 47 samples is 0.979 ms: whole ms, rounded down.
    assert_eq!(
        lost_unix_ms(Some(1_000), Some(1_047), 48_000, wall),
        Some(wall)
    );
    assert_eq!(
        lost_unix_ms(Some(1_000), Some(1_048), 48_000, wall),
        Some(wall - 1)
    );
    // The same position as now: 0 ms.
    assert_eq!(lost_unix_ms(Some(5), Some(5), 96_000, wall), Some(wall));
    // At the bound and one ms past it.
    let bound = LOST_AGE_MAX_MS * 48;
    assert_eq!(
        lost_unix_ms(Some(0), Some(bound), 48_000, wall),
        Some(wall - LOST_AGE_MAX_MS)
    );
    assert_eq!(lost_unix_ms(Some(0), Some(bound + 48), 48_000, wall), None);
    // Ahead of now, unread, no clock.
    assert_eq!(lost_unix_ms(Some(10), Some(9), 48_000, wall), None);
    assert_eq!(lost_unix_ms(None, Some(9), 48_000, wall), None);
    assert_eq!(lost_unix_ms(Some(1), None, 48_000, wall), None);
    // A rate of 0 (never configured) reads as 1, never a division by 0.
    assert_eq!(
        lost_unix_ms(Some(0), Some(30), 0, wall),
        Some(wall - 30_000)
    );
}

/// dstack #673: a loss is dated for the loss figures by its media time or
/// the look's; drops alone lost nothing yet.
#[test]
fn a_loss_has_a_date_and_drops_alone_have_none() {
    let loss = |gaps| Loss {
        slot: 0,
        gaps,
        frames: 32 * gaps,
        drops: 1,
    };
    assert_eq!(loss(1).lost_unix_ms(Some(7), 9), Some(7));
    assert_eq!(loss(1).lost_unix_ms(None, 9), Some(9));
    assert_eq!(loss(0).lost_unix_ms(Some(7), 9), None);
}

/// dstack #673: a table read that misses a slot's row, or no table, leaves
/// the slot's count: the next read adds nothing that did not drop.
#[test]
fn a_missed_row_keeps_the_slot_s_drops() {
    let mut seen = [0; MAX_FLOWS];
    (seen[0], seen[1]) = (500, 7);
    let mut read = [Some(0); MAX_FLOWS];
    (read[0], read[1]) = (None, Some(9));
    let kept = kept_drops(Some(read), &seen);
    assert_eq!((kept[0], kept[1], kept[2]), (500, 9, 0));
    assert_eq!(kept_drops(None, &seen), seen);
}
