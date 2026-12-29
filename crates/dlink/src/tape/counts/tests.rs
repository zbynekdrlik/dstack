// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use super::*;

/// A look `ms` after the start.
fn at(start: Instant, ms: u64) -> Instant {
    start + Duration::from_millis(ms)
}

#[test]
fn the_time_without_any_sound_is_lost_too() {
    let start = Instant::now();
    let mut still = Still::default();
    let mut look = |passed, ms| {
        let time = still.look(passed, start + Duration::from_millis(ms));
        time.as_millis()
    };
    assert_eq!([look(0, 0), look(0, 5000)], [0, 0], "nothing came yet");
    assert_eq!([look(50, 6000), look(90, 7500), look(90, 8499)], [0; 3]);
    assert_eq!([look(90, 8500), look(90, 9500)], [1000, 2000]);
    // There is no device, and then a new one, which counts from 0.
    assert_eq!([look(0, 9700), look(0, 10_000)], [2200, 2500]);
    assert_eq!([look(40, 10_500), look(40, 11_499)], [2500, 2500]);
    assert_eq!([look(40, 11_600), look(41, 12_000)], [3600, 3600]);
    assert_eq!(
        [look(0, 12_500), look(5, 12_900)],
        [3600, 3600],
        "too short"
    );
}

#[test]
fn what_is_lost_is_told_in_our_samples() {
    let still = Duration::from_millis;
    assert_eq!(lost(0, 48_000, still(0)), 0);
    assert_eq!(lost(480, 48_000, still(0)), 480);
    assert_eq!(lost(100, 96_000, still(0)), 50);
    // A single one is not nothing.
    assert_eq!(lost(1, 96_000, still(0)), 1);
    assert_eq!(lost(480, 48_000, still(1500)), 72_480);
}

#[test]
fn a_packet_without_both_sides_is_missing_once() {
    let sides = |both: &[(u64, u64)]| of_sides(both.iter().copied());
    assert_eq!(sides(&[]), (0, 0), "there is no device");
    assert_eq!(sides(&[(960, 0), (960, 0)]), (0, 960));
    assert_eq!(sides(&[(912, 48), (912, 48)]), (48, 960));
    // The one that stands still says that nothing comes.
    assert_eq!(sides(&[(960, 0), (400, 48)]), (48, 448));
    assert_eq!(sides(&[(400, 48), (960, 0)]), (48, 448));
}

#[test]
fn a_device_that_began_anew_goes_on_counting() {
    let counts = |packets, lost, gaps| Run {
        packets,
        lost,
        gaps,
    };
    let mut sum = Sum::default();
    assert_eq!(sum.all(), counts(0, 0, 0));
    sum.add(counts(10, 5, 1));
    sum.add(counts(20, 6, 3));
    sum.add(counts(20, 7, 3));
    assert_eq!(sum.all(), counts(20, 7, 3));
    // It counts from 0, and may have more than the one before at once.
    sum.gone();
    sum.gone();
    assert_eq!(sum.all(), counts(20, 7, 4), "one gap");
    sum.add(counts(30, 2, 2));
    assert_eq!(sum.all(), counts(50, 9, 6));
    sum.gone();
    sum.add(counts(1, 1, 1));
    assert_eq!(sum.all(), counts(51, 10, 8));
}

#[test]
fn a_sound_that_stops_is_lost() {
    let start = Instant::now();
    let after = |ms| start + Duration::from_millis(ms);
    let mut watch = Watch::default();
    // Whether it comes.
    assert!(!watch.look(vec![], after(0)), "no device");
    assert!(!watch.look(vec![], after(2000)));
    assert!(!watch.look(vec![5, 5], after(2100)));
    assert!(!watch.look(vec![5, 5], after(4100)));
    assert!(!watch.look(vec![9, 5], after(4200)), "one side");
    assert!(watch.look(vec![10, 6], after(4300)));
    assert!(watch.look(vec![10, 6], after(4301)), "too soon");
    assert!(watch.look(vec![12, 6], after(6299)));
    assert!(!watch.look(vec![12, 6], after(6300)));
    assert!(watch.look(vec![13, 7], after(6400)));
    // The device began anew.
    assert!(watch.look(vec![1, 1], after(6500)));
    assert!(!watch.look(vec![2, 2], after(8400)));
    assert!(watch.look(vec![3, 3], after(8500)));
}

#[test]
fn a_tally_tells_all_of_it_at_once() {
    let start = Instant::now();
    let mut tally = Tally::default();
    let mut look = |device, ms| tally.look(device, 96_000, at(start, ms));
    let run = |packets, lost, gaps| Run {
        packets,
        lost,
        gaps,
    };
    assert_eq!(look(None, 0), (Counts::default(), false));
    look(Some((run(1, 0, 0), 96, vec![96, 96])), 100);
    let (counts, comes) = look(Some((run(3, 20, 1), 300, vec![280, 280])), 200);
    assert!(comes);
    let told = Counts {
        packets: 3,
        lost: 10,
        gaps: 1,
        jumps: 0,
    };
    assert_eq!(counts, told);
    // No device for two seconds, and then the next start of it.
    let (counts, comes) = look(None, 2200);
    assert!(!comes);
    let lost = 10 + 96_000;
    let gone = Counts {
        lost,
        gaps: 2,
        ..told
    };
    assert_eq!(counts, gone);
    let (counts, _) = look(Some((run(2, 2, 0), 50, vec![48, 48])), 2300);
    let all = Counts {
        packets: 5,
        lost: lost + 1,
        gaps: 2,
        jumps: 0,
    };
    assert_eq!(counts, all);
}

/// The counts out of a device's own receiving side: two rings, one flow.
#[test]
fn a_device_that_received_nothing_counts_nothing() {
    use dstack::media::ring::Ring;
    use std::net::Ipv4Addr;
    let rings: std::sync::Arc<[Ring]> = (0..2).map(|_| Ring::new()).collect::<Vec<_>>().into();
    let rx = RxShared::new(96_000, Ipv4Addr::LOCALHOST, rings).unwrap();
    assert_eq!(of(&rx), (Run::default(), 0, vec![0, 0]));
}
