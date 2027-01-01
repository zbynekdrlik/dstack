// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use super::*;

const S: u64 = 1_000_000_000;

fn at(ip: [u8; 4], port: u16) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::from(ip), port)
}

/// songs-snv on 1.1.2027: the card asked anew 1.5 s after each give-up, sent
/// one keepalive 1.9 s later at most, and was given up every 5.5 s; after a
/// new subscription it named another port.
#[test]
fn a_receiver_that_keeps_asking_is_told_from_its_second_give_up() {
    let mut u = Unheard::default();
    let card = at([192, 0, 2, 10], 14593);
    assert_eq!(u.gave_up(card, S, 5 * S), None, "one alone is ordinary");
    assert_eq!(u.first(), None);
    assert_eq!(
        u.gave_up(card, 6 * S, 10 * S),
        Some(Change::Unheard(card)),
        "asked for again and given up again"
    );
    assert_eq!(u.first(), Some(card));
    assert_eq!(u.gave_up(card, 12 * S, 16 * S), None, "told once");
    let moved = at([192, 0, 2, 10], 14595);
    assert_eq!(u.gave_up(moved, 18 * S, 22 * S), None, "the same receiver");
    assert_eq!(u.first(), Some(moved), "the port it named last");
    assert_eq!(u.look(52 * S - 1), []);
    assert_eq!(u.look(52 * S), [Change::Ended(*card.ip())]);
    assert_eq!(u.first(), None);
    assert_eq!(u.look(53 * S), [], "ended once");
}

/// A receiver switched off takes all its flows along within moments: none
/// was asked for after another was given up.
#[test]
fn several_flows_that_end_together_are_one_give_up() {
    let mut u = Unheard::default();
    let ip = [192, 0, 2, 10];
    assert_eq!(u.gave_up(at(ip, 1), 9 * S, 13 * S), None);
    assert_eq!(u.gave_up(at(ip, 2), 9 * S, 13 * S), None);
    assert_eq!(
        u.gave_up(at(ip, 3), 13 * S, 17 * S),
        None,
        "heard as the first went"
    );
    assert_eq!(u.first(), None);
    assert_eq!(u.look(43 * S), [], "never told, so nothing ends");
    // Forgotten: the next one is a first again.
    assert_eq!(u.gave_up(at(ip, 1), 44 * S, 48 * S), None);
}

#[test]
fn a_give_up_long_after_the_last_is_a_first_one_even_before_a_look() {
    let mut u = Unheard::default();
    let card = at([192, 0, 2, 10], 14593);
    assert_eq!(u.gave_up(card, 0, 4 * S), None);
    assert_eq!(u.gave_up(card, 30 * S, 34 * S), None);
    assert_eq!(u.first(), None);
    assert_eq!(
        u.gave_up(card, 60 * S, 64 * S - 1),
        Some(Change::Unheard(card))
    );
}

#[test]
fn receivers_are_apart_and_the_lowest_address_is_shown() {
    let mut u = Unheard::default();
    let (low, high) = (at([192, 0, 2, 9], 9), at([192, 0, 2, 10], 1));
    u.gave_up(high, 0, 4 * S);
    assert_eq!(
        u.gave_up(low, 5 * S, 9 * S),
        None,
        "another receiver's first"
    );
    assert_eq!(u.gave_up(high, 5 * S, 9 * S), Some(Change::Unheard(high)));
    assert_eq!(u.first(), Some(high));
    assert_eq!(u.gave_up(low, 11 * S, 15 * S), Some(Change::Unheard(low)));
    assert_eq!(u.first(), Some(low));
    assert_eq!(u.look(39 * S), [Change::Ended(*high.ip())]);
    assert_eq!(u.first(), Some(low));
}

#[test]
fn what_is_shown_reads_back() {
    let shown = Shown::default();
    assert_eq!(shown.now(), None);
    for d in [
        at([255, 255, 255, 255], 65535),
        at([0, 0, 0, 0], 0),
        at([192, 0, 2, 10], 14593),
    ] {
        shown.set(Some(d));
        assert_eq!(shown.now(), Some(d));
    }
    shown.set(None);
    assert_eq!(shown.now(), None);
}
