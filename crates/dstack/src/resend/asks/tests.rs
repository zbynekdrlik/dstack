// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

const FPP: u64 = 32;
const GRACE: u64 = 96;
const RETRY: u64 = 240;

fn due(a: &mut Asks, now: u64) -> (Vec<(u64, u64)>, Due) {
    let mut out = [(0, 0); MAX_ASKS];
    let d = a.due(now, RETRY, FPP, 0, &mut out);
    (out[..d.ranges].to_vec(), d)
}

#[test]
fn a_hole_is_asked_only_after_its_grace_then_every_retry() {
    let mut a = Asks::default();
    a.follow(&[(1000, 1064)], 5000, GRACE, 0, FPP);
    assert_eq!(due(&mut a, 5000 + GRACE - 1).1, Due::default());
    let (ranges, d) = due(&mut a, 5000 + GRACE);
    assert_eq!(ranges, [(1000, 1064)]);
    assert_eq!(
        d,
        Due {
            ranges: 1,
            packets: 2,
            first: 2
        }
    );
    // Not again before the retry; then again, no longer a first ask.
    a.follow(&[(1000, 1064)], 5000 + GRACE + 1, GRACE, 0, FPP);
    assert_eq!(due(&mut a, 5000 + GRACE + RETRY - 1).1.ranges, 0);
    let d = due(&mut a, 5000 + GRACE + RETRY).1;
    assert_eq!((d.ranges, d.packets, d.first), (1, 2, 0));
}

#[test]
fn a_hole_filled_within_its_grace_is_never_asked() {
    let mut a = Asks::default();
    a.follow(&[(1000, 1032)], 5000, GRACE, 0, FPP);
    a.follow(&[], 5000 + 10, GRACE, 0, FPP);
    assert_eq!(a.open().count(), 0);
    assert_eq!(due(&mut a, 9000).1, Due::default());
    assert!(!a.given_up(1000));
}

#[test]
fn a_split_or_trimmed_hole_keeps_its_ask_state() {
    let mut a = Asks::default();
    a.follow(&[(1000, 1128)], 5000, GRACE, 0, FPP);
    assert_eq!(due(&mut a, 5000 + GRACE).1.first, 4);
    // A packet landed in the middle: two holes, both already asked, both
    // asked next at the old retry.
    a.follow(&[(1000, 1032), (1064, 1128)], 5100, GRACE, 0, FPP);
    assert_eq!(a.open().collect::<Vec<_>>(), [(1000, 1032), (1064, 1128)]);
    assert_eq!(due(&mut a, 5000 + GRACE + RETRY - 1).1.ranges, 0);
    let (ranges, d) = due(&mut a, 5000 + GRACE + RETRY);
    assert_eq!(ranges, [(1000, 1032), (1064, 1128)]);
    assert_eq!((d.packets, d.first), (3, 0));
}

#[test]
fn an_asked_hole_gone_behind_the_playout_is_given_up_a_filled_one_is_not() {
    let mut a = Asks::default();
    a.follow(&[(1000, 1032), (2000, 2032)], 5000, GRACE, 0, FPP);
    due(&mut a, 5000 + GRACE);
    // The first expired (its end at the playout point), the second was
    // filled in time.
    a.follow(&[], 6000, GRACE, 1032, FPP);
    assert!(a.given_up(1000) && a.given_up(1031));
    assert!(!a.given_up(1032) && !a.given_up(999));
    assert!(!a.given_up(2000), "filled in time: not given up");
}

#[test]
fn a_hole_never_asked_is_not_given_up() {
    let mut a = Asks::default();
    a.follow(&[(1000, 1032)], 5000, GRACE, 0, FPP);
    a.follow(&[], 9000, GRACE, 5000, FPP);
    assert!(!a.given_up(1000));
}

#[test]
fn the_given_up_list_keeps_the_newest() {
    let mut a = Asks::default();
    for k in 0..(GIVEN_UP as u64 + 1) {
        let hole = (k * 100, k * 100 + 32);
        a.follow(&[hole], k * 1000, 0, 0, FPP);
        due(&mut a, k * 1000);
        a.follow(&[], k * 1000 + 1, 0, u64::MAX, FPP);
    }
    assert!(!a.given_up(0), "the oldest pushed out");
    assert!(a.given_up(100) && a.given_up(GIVEN_UP as u64 * 100));
}

#[test]
fn a_due_round_writes_at_most_its_room_and_the_rest_stay_due() {
    let mut a = Asks::default();
    a.follow(&[(0, 32), (100, 132), (200, 232)], 0, 0, 0, FPP);
    let mut two = [(0, 0); 2];
    let d = a.due(10, RETRY, FPP, 0, &mut two);
    assert_eq!((d.ranges, two), (2, [(0, 32), (100, 132)]));
    let (ranges, d) = due(&mut a, 11);
    assert_eq!((ranges, d.first), (vec![(200, 232)], 1));
}

#[test]
fn clear_forgets_asks_and_the_given_up() {
    let mut a = Asks::default();
    a.follow(&[(0, 32)], 0, 0, 0, FPP);
    due(&mut a, 0);
    a.follow(&[], 1, 0, 100, FPP);
    a.follow(&[(500, 532)], 2, 0, 0, FPP);
    assert!(a.given_up(0) && a.open().count() == 1);
    a.clear();
    assert_eq!((a.open().count(), a.given_up(0)), (0, false));
    // A cleared one follows anew.
    a.follow(&[(500, 532)], 3, 0, 0, FPP);
    assert_eq!(a.open().collect::<Vec<_>>(), [(500, 532)]);
}

#[test]
fn packets_round_up_and_survive_a_zero_fpp() {
    assert_eq!((packets(64, 32), packets(65, 32), packets(5, 0)), (2, 3, 5));
}

#[test]
fn more_holes_than_asks_keep_the_oldest() {
    let holes: Vec<(u64, u64)> = (0..MAX_ASKS as u64 + 2)
        .map(|k| (k * 100, k * 100 + 32))
        .collect();
    let mut a = Asks::default();
    a.follow(&holes, 0, 0, 0, FPP);
    assert_eq!(a.open().count(), MAX_ASKS);
    assert_eq!(a.open().next(), Some((0, 32)));
}

#[test]
fn a_hole_keeps_the_state_of_the_one_ask_it_overlaps() {
    let mut a = Asks::default();
    a.follow(&[(1000, 1032), (2000, 2032)], 5000, GRACE, 0, FPP);
    let mut one = [(0, 0); 1];
    assert_eq!(a.due(5000 + GRACE, RETRY, FPP, 0, &mut one).first, 1);
    // The second was not asked (no room): trimmed, it is still due at
    // its old time and still a first ask; the first keeps its retry.
    a.follow(
        &[(1000, 1032), (2000, 2016)],
        5000 + GRACE + 1,
        GRACE,
        0,
        FPP,
    );
    let (ranges, d) = due(&mut a, 5000 + GRACE + 1);
    assert_eq!((ranges, d.first), (vec![(2000, 2016)], 1));
}

#[test]
fn a_packet_behind_the_playout_point_is_never_asked() {
    let mut a = Asks::default();
    a.follow(&[(1000, 1128), (2000, 2032)], 5000, GRACE, 0, FPP);
    let mut out = [(0, 0); MAX_ASKS];
    // The playout point inside the first hole's second packet: its first
    // two packets are behind it, the rest asked from the third.
    let d = a.due(5000 + GRACE, RETRY, FPP, 1033, &mut out);
    assert_eq!(&out[..d.ranges], &[(1064, 1128), (2000, 2032)]);
    assert_eq!((d.packets, d.first), (3, 3));
    // Exactly on a packet's start: that packet is asked.
    let mut a = Asks::default();
    a.follow(&[(1000, 1128)], 5000, GRACE, 0, FPP);
    let d = a.due(5000 + GRACE, RETRY, FPP, 1032, &mut out);
    assert_eq!((out[0], d.packets), ((1032, 1128), 3));
    // A hole wholly behind it: nothing.
    let mut a = Asks::default();
    a.follow(&[(1000, 1032)], 5000, GRACE, 0, FPP);
    assert_eq!(
        a.due(5000 + GRACE, RETRY, FPP, 1032, &mut out),
        Due::default()
    );
    assert!(!a.given_up(1000), "never asked, so never given up");
}

#[test]
fn asked_at_is_an_asked_ask_still_held_or_one_given_up() {
    let mut a = Asks::default();
    a.follow(&[(1000, 1064), (2000, 2032)], 0, GRACE, 0, FPP);
    assert!(!a.asked_at(1000), "held, never asked");
    let mut one = [(0, 0); 1];
    a.due(GRACE, RETRY, FPP, 0, &mut one);
    assert!(a.asked_at(1000) && a.asked_at(1063));
    assert!(!a.asked_at(1064) && !a.asked_at(999) && !a.asked_at(2000));
    // Gone behind the playout point: given up, still asked at.
    a.follow(&[(2000, 2032)], GRACE + 1, GRACE, 1064, FPP);
    assert!(a.asked_at(1000) && !a.asked_at(2000));
}

#[test]
fn follow_returns_the_packets_of_the_asked_holes_it_gave_up() {
    // dstack #583: only asked holes gone behind the playout point count.
    let mut a = Asks::default();
    assert_eq!(
        a.follow(&[(1000, 1080), (2000, 2032)], 5000, GRACE, 0, FPP),
        0
    );
    due(&mut a, 5000 + GRACE);
    // A new hole not yet asked, gone behind the playout point: not counted.
    assert_eq!(
        a.follow(
            &[(1000, 1080), (2000, 2032), (3000, 3032)],
            5100,
            GRACE,
            0,
            FPP
        ),
        0
    );
    // The first (80 frames = 3 packets) and the unasked third go behind
    // the playout point; the second is still open.
    assert_eq!(a.follow(&[(2000, 2032)], 5200, GRACE, 4000, FPP), 3);
    // The second filled before the playout point: not given up.
    assert_eq!(a.follow(&[], 5300, GRACE, 1500, FPP), 0);
    // A gone hole ending past the playout point is not given up.
    let mut b = Asks::default();
    b.follow(&[(1000, 1032)], 5000, GRACE, 0, FPP);
    due(&mut b, 5000 + GRACE);
    assert_eq!(b.follow(&[], 5200, GRACE, 1031, FPP), 0);
    let mut c = Asks::default();
    c.follow(&[(1000, 1032)], 5000, GRACE, 0, FPP);
    due(&mut c, 5000 + GRACE);
    assert_eq!(c.follow(&[], 5200, GRACE, 1032, FPP), 1);
    // A frame a packet at least, for an fpp of 0.
    let mut d = Asks::default();
    d.follow(&[(1000, 1003)], 5000, GRACE, 0, 0);
    due(&mut d, 5000 + GRACE);
    assert_eq!(d.follow(&[], 5200, GRACE, 2000, 0), 3);
}

#[test]
fn a_hole_first_asked_past_its_start_gives_up_only_what_it_lost() {
    // Review of #583: lost counts the packets at and after the playout
    // point at the first ask; given_up must not count more.
    let mut a = Asks::default();
    a.follow(&[(1000, 1128)], 5000, GRACE, 0, FPP);
    let mut out = [(0, 0); MAX_ASKS];
    // The first ask comes with the playout point at 1064: two packets.
    let d = a.due(5000 + GRACE, RETRY, FPP, 1064, &mut out);
    assert_eq!((d.ranges, d.first), (1, 2));
    assert_eq!(
        a.follow(&[], 5300, GRACE, 1128, FPP),
        2,
        "never more than lost"
    );
    // Trimmed at its front after the first ask: the rest is given up.
    let mut b = Asks::default();
    b.follow(&[(1000, 1128)], 5000, GRACE, 0, FPP);
    let d = b.due(5000 + GRACE, RETRY, FPP, 0, &mut out);
    assert_eq!(d.first, 4);
    b.follow(&[(1032, 1128)], 5100, GRACE, 0, FPP);
    assert_eq!(b.follow(&[], 5300, GRACE, 1128, FPP), 3);
}

#[test]
fn a_hole_left_only_behind_its_first_ask_gives_up_nothing() {
    // Asked from 1064 (the playout point then); packets 1064.. came, and
    // the rest (1000..1064, never counted lost) passes the playout point.
    let mut a = Asks::default();
    a.follow(&[(1000, 1128)], 5000, GRACE, 0, FPP);
    let mut out = [(0, 0); MAX_ASKS];
    assert_eq!(a.due(5000 + GRACE, RETRY, FPP, 1064, &mut out).first, 2);
    a.follow(&[(1000, 1064)], 5100, GRACE, 1000, FPP);
    assert_eq!(a.follow(&[], 5300, GRACE, 1128, FPP), 0);
}

/// dstack #753: every `normal` device asks, a `low_latency` one from the
/// floor on.
#[test]
fn the_latency_decides_who_asks() {
    use TimingProfile::{LowLatency, Normal};
    assert!(may_ask(Normal, 0) && may_ask(Normal, 4_000_000));
    assert!(may_ask(LowLatency, 4_000_000) && may_ask(LowLatency, LOW_LATENCY_ASK_NS));
    assert!(!may_ask(LowLatency, LOW_LATENCY_ASK_NS - 1) && !may_ask(LowLatency, 250_000));
}

#[test]
fn a_tight_flow_s_waits_are_shares_of_its_latency_and_never_longer() {
    // 48 kHz: 4 ms is 192 samples, 10 ms 480.
    assert_eq!(
        waits(false, 192, 48_000),
        (48, 120),
        "normal: the constants"
    );
    assert_eq!(waits(true, 192, 48_000), (19, 48), "4 ms: 0.4 and 1 ms");
    assert_eq!(waits(true, 480, 48_000), (48, 120), "10 ms: the constants");
    assert_eq!(waits(true, 4_800, 48_000), (48, 120), "never longer");
    assert_eq!(waits(true, 0, 48_000), (1, 1), "never each pass");
}
