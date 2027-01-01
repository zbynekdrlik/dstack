// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use super::*;

const S: u64 = 1_000_000_000;
const CARD: [u8; 4] = [192, 0, 2, 10];

/// A flow to `ip`:`port`, asked for and last heard at these seconds.
fn flow(ip: [u8; 4], port: u16, asked: u64, heard: u64) -> FlowTimes {
    FlowTimes {
        slot: 0,
        dest: SocketAddrV4::new(Ipv4Addr::from(ip), port),
        asked: asked * S,
        heard: heard * S,
        device: "card".to_string(),
    }
}

/// songs-snv on 1.1.2027: the card asked anew 1.5 s after each give-up, sent
/// one keepalive 1.9 s later, and was given up every 5.5 s; after a new
/// subscription it named another port.
#[test]
fn a_receiver_that_keeps_asking_is_told_from_its_second_give_up() {
    let mut u = Unheard::default();
    assert!(u.is_empty());
    let first = flow(CARD, 14593, 1, 3);
    assert_eq!(u.gave_up(&first, 7 * S), None, "one alone is ordinary");
    assert!(!u.is_empty());
    assert_eq!(u.first(), None);
    let again = flow(CARD, 14593, 8, 10);
    let told = Some(Change::Unheard(again.dest));
    assert_eq!(u.gave_up(&again, 14 * S), told);
    assert_eq!(u.first(), Some(again.dest));
    // Told once, and the address shown stays as it is whatever port it
    // names next: a changed record would be announced again each time.
    assert_eq!(u.gave_up(&flow(CARD, 14595, 16, 18), 22 * S), None);
    assert_eq!(u.first(), Some(again.dest));
    assert_eq!(u.look(&[], 22 * S + QUIET_NS - 1), []);
    assert_eq!(u.look(&[], 22 * S + QUIET_NS), [Change::Ended(CARD.into())]);
    assert_eq!(u.first(), None);
    assert!(u.is_empty(), "ended once");
}

/// A dstack receiver cut off waits longer each time: it asks at about 0, 9,
/// 27, 63 and 135 s and every 72 s from then on. It stays told.
#[test]
fn a_receiver_that_waits_longer_each_time_stays_told() {
    let mut u = Unheard::default();
    let mut changes = Vec::new();
    for asked in [0, 9, 27, 63, 135, 207, 279] {
        changes.extend(u.look(&[], asked * S));
        changes.extend(u.gave_up(&flow(CARD, 29800, asked, asked), (asked + 4) * S));
    }
    let dest = flow(CARD, 29800, 0, 0).dest;
    assert_eq!(changes, [Change::Unheard(dest)]);
    assert_eq!(u.first(), Some(dest));
}

/// Flows that were alive beside each other are one end, however far apart,
/// and a flow that had held is no sign of a cut path: two sources taken off
/// ten seconds apart, two apps on one PC closed one after the other, an app
/// started twice.
#[test]
fn ordinary_ends_are_never_told() {
    let mut u = Unheard::default();
    // Asked for together, neither heard: one end.
    assert_eq!(u.gave_up(&flow(CARD, 1, 9, 9), 13 * S), None);
    assert_eq!(u.gave_up(&flow(CARD, 2, 9, 9), 13 * S), None);
    // Asked for as the first was given up, and not after it.
    assert_eq!(u.gave_up(&flow(CARD, 3, 13, 13), 17 * S), None);
    // Long held, ended ten and more seconds later.
    assert_eq!(u.gave_up(&flow(CARD, 4, 2, 23), 27 * S), None);
    // Asked for after all of them, held for a minute, ended.
    assert_eq!(u.gave_up(&flow(CARD, 5, 30, 90), 94 * S), None);
    assert_eq!(u.first(), None);
    assert_eq!(u.look(&[], 13 * S + QUIET_NS), [], "never told");
    // The flows that held left nothing behind.
    assert!(u.is_empty());
}

#[test]
fn a_flow_heard_for_up_to_the_keepalive_timeout_counts_and_a_longer_one_does_not() {
    for (heard, told) in [(HARDLY_NS, true), (HARDLY_NS + 1, false)] {
        let mut u = Unheard::default();
        u.gave_up(&flow(CARD, 1, 0, 0), 4 * S);
        let again = FlowTimes {
            heard: 5 * S + heard,
            ..flow(CARD, 1, 5, 5)
        };
        assert_eq!(u.gave_up(&again, 14 * S).is_some(), told, "{heard}");
    }
}

/// A flow asked for after the last give-up that holds ends it; one that held
/// all along beside the cut one, one of another receiver, and one that holds
/// for less do not.
#[test]
fn a_flow_that_holds_ends_it() {
    let mut u = Unheard::default();
    u.gave_up(&flow(CARD, 1, 0, 0), 4 * S);
    assert!(u.gave_up(&flow(CARD, 1, 6, 6), 10 * S).is_some());
    // Another device on the same address.
    let neighbour = FlowTimes {
        device: "app".to_string(),
        ..flow(CARD, 3, 12, 42)
    };
    let beside = flow(CARD, 2, 1, 41);
    let other = flow([192, 0, 2, 11], 1, 12, 42);
    let short = FlowTimes {
        heard: 42 * S - 1,
        ..flow(CARD, 1, 12, 12)
    };
    assert_eq!(
        u.look(&[beside.clone(), neighbour, other, short], 42 * S),
        []
    );
    let holds = flow(CARD, 1, 12, 42);
    assert_eq!(
        u.look(&[beside, holds], 42 * S),
        [Change::Ended(CARD.into())]
    );
    assert_eq!(u.first(), None);
}

#[test]
fn receivers_are_apart_and_the_lowest_address_is_shown() {
    let low = [192, 0, 2, 9];
    let mut u = Unheard::default();
    u.gave_up(&flow(CARD, 1, 0, 0), 4 * S);
    assert_eq!(u.gave_up(&flow(low, 9, 5, 5), 9 * S), None, "its first");
    assert!(u.gave_up(&flow(CARD, 1, 5, 5), 9 * S).is_some());
    assert_eq!(u.first(), Some(flow(CARD, 1, 0, 0).dest));
    assert!(u.gave_up(&flow(low, 9, 11, 11), 15 * S).is_some());
    assert_eq!(u.first(), Some(flow(low, 9, 0, 0).dest));
    assert_eq!(u.look(&[], 9 * S + QUIET_NS), [Change::Ended(CARD.into())]);
    assert_eq!(u.first(), Some(flow(low, 9, 0, 0).dest));
}

#[test]
fn what_is_shown_reads_back() {
    let shown = Shown::default();
    assert_eq!(shown.now(), None);
    for (ip, port) in [([255; 4], 65535), ([0; 4], 0), (CARD, 14593)] {
        let d = flow(ip, port, 0, 0).dest;
        shown.set(Some(d));
        assert_eq!(shown.now(), Some(d));
    }
    shown.set(None);
    assert_eq!(shown.now(), None);
}
