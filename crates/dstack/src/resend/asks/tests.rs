// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

const FPP: u64 = 32;
const GRACE: u64 = 96;
const RETRY: u64 = 240;

fn due(a: &mut Asks, now: u64) -> (Vec<(u64, u64)>, Due) {
    let mut out = [(0, 0); MAX_ASKS];
    let d = a.due(now, RETRY, FPP, &mut out);
    (out[..d.ranges].to_vec(), d)
}

#[test]
fn a_hole_is_asked_only_after_its_grace_then_every_retry() {
    let mut a = Asks::default();
    a.follow(&[(1000, 1064)], 5000, GRACE, 0);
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
    a.follow(&[(1000, 1064)], 5000 + GRACE + 1, GRACE, 0);
    assert_eq!(due(&mut a, 5000 + GRACE + RETRY - 1).1.ranges, 0);
    let d = due(&mut a, 5000 + GRACE + RETRY).1;
    assert_eq!((d.ranges, d.packets, d.first), (1, 2, 0));
}

#[test]
fn a_hole_filled_within_its_grace_is_never_asked() {
    let mut a = Asks::default();
    a.follow(&[(1000, 1032)], 5000, GRACE, 0);
    a.follow(&[], 5000 + 10, GRACE, 0);
    assert_eq!(a.open().count(), 0);
    assert_eq!(due(&mut a, 9000).1, Due::default());
    assert!(!a.given_up(1000));
}

#[test]
fn a_split_or_trimmed_hole_keeps_its_ask_state() {
    let mut a = Asks::default();
    a.follow(&[(1000, 1128)], 5000, GRACE, 0);
    assert_eq!(due(&mut a, 5000 + GRACE).1.first, 4);
    // A packet landed in the middle: two holes, both already asked, both
    // asked next at the old retry.
    a.follow(&[(1000, 1032), (1064, 1128)], 5100, GRACE, 0);
    assert_eq!(a.open().collect::<Vec<_>>(), [(1000, 1032), (1064, 1128)]);
    assert_eq!(due(&mut a, 5000 + GRACE + RETRY - 1).1.ranges, 0);
    let (ranges, d) = due(&mut a, 5000 + GRACE + RETRY);
    assert_eq!(ranges, [(1000, 1032), (1064, 1128)]);
    assert_eq!((d.packets, d.first), (3, 0));
}

#[test]
fn a_hole_over_two_asks_takes_the_earliest_next_and_any_asked() {
    let mut a = Asks::default();
    a.follow(&[(1000, 1032)], 5000, GRACE, 0);
    assert_eq!(due(&mut a, 5000 + GRACE).1.first, 1);
    a.follow(&[(1000, 1032), (1064, 1096)], 6000, GRACE, 0);
    // One hole now spans both (as a test of the merge rule): asked next at
    // the first ask's retry (the earlier), and already asked.
    a.follow(&[(1000, 1096)], 6001, GRACE, 0);
    let d = due(&mut a, 5000 + GRACE + RETRY).1;
    assert_eq!((d.ranges, d.packets, d.first), (1, 3, 0));
}

#[test]
fn a_hole_over_two_asks_where_the_later_is_due_first() {
    let mut a = Asks::default();
    a.follow(&[(1000, 1032), (1064, 1096)], 5000, GRACE, 0);
    // Only the first is asked: the second's next stays at 5000 + GRACE,
    // the first's moves to 5000 + GRACE + RETRY.
    let mut one = [(0, 0); 1];
    assert_eq!(a.due(5000 + GRACE, RETRY, FPP, &mut one).ranges, 1);
    a.follow(&[(1000, 1096)], 5000 + GRACE + 1, GRACE, 0);
    assert_eq!(
        due(&mut a, 5000 + GRACE + 1).1.ranges,
        1,
        "the earliest next"
    );
}

#[test]
fn an_asked_hole_gone_behind_the_playout_is_given_up_a_filled_one_is_not() {
    let mut a = Asks::default();
    a.follow(&[(1000, 1032), (2000, 2032)], 5000, GRACE, 0);
    due(&mut a, 5000 + GRACE);
    // The first expired (its end at the playout point), the second was
    // filled in time.
    a.follow(&[], 6000, GRACE, 1032);
    assert!(a.given_up(1000) && a.given_up(1031));
    assert!(!a.given_up(1032) && !a.given_up(999));
    assert!(!a.given_up(2000), "filled in time: not given up");
}

#[test]
fn a_hole_never_asked_is_not_given_up() {
    let mut a = Asks::default();
    a.follow(&[(1000, 1032)], 5000, GRACE, 0);
    a.follow(&[], 9000, GRACE, 5000);
    assert!(!a.given_up(1000));
}

#[test]
fn the_given_up_list_keeps_the_newest() {
    let mut a = Asks::default();
    for k in 0..(GIVEN_UP as u64 + 1) {
        let hole = (k * 100, k * 100 + 32);
        a.follow(&[hole], k * 1000, 0, 0);
        due(&mut a, k * 1000);
        a.follow(&[], k * 1000 + 1, 0, u64::MAX);
    }
    assert!(!a.given_up(0), "the oldest pushed out");
    assert!(a.given_up(100) && a.given_up(GIVEN_UP as u64 * 100));
}

#[test]
fn a_due_round_writes_at_most_its_room_and_the_rest_stay_due() {
    let mut a = Asks::default();
    a.follow(&[(0, 32), (100, 132), (200, 232)], 0, 0, 0);
    let mut two = [(0, 0); 2];
    let d = a.due(10, RETRY, FPP, &mut two);
    assert_eq!((d.ranges, two), (2, [(0, 32), (100, 132)]));
    let (ranges, d) = due(&mut a, 11);
    assert_eq!((ranges, d.first), (vec![(200, 232)], 1));
}

#[test]
fn clear_forgets_asks_and_the_given_up() {
    let mut a = Asks::default();
    a.follow(&[(0, 32)], 0, 0, 0);
    due(&mut a, 0);
    a.follow(&[], 1, 0, 100);
    a.follow(&[(500, 532)], 2, 0, 0);
    a.clear();
    assert_eq!(a, Asks::default());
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
    a.follow(&holes, 0, 0, 0);
    assert_eq!(a.open().count(), MAX_ASKS);
    assert_eq!(a.open().next(), Some((0, 32)));
}
