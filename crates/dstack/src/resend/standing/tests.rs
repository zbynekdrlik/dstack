// SPDX-License-Identifier: MIT OR Apache-2.0
//! dstack #524: a link without a lease is told after a minute, once per
//! change, on fake times.

use std::net::{Ipv4Addr, SocketAddrV4};

use super::*;

const S: u64 = 1_000_000_000;

fn link() -> ResendLink {
    ResendLink {
        flow: 4,
        on: true,
        multicast: false,
        target: Some(SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 11), 31849)),
    }
}

#[test]
fn each_word_reads_back_and_other_text_reads_none() {
    let words = ["silent", "no_flow", "too_wide", "no_record", "not_asked"];
    for (m, word) in Missing::ALL.into_iter().zip(words) {
        assert_eq!((m.word(), Missing::from_word(word)), (word, Some(m)));
    }
    for other in ["", "Silent", "granted", "x"] {
        assert_eq!(Missing::from_word(other), None, "{other}");
    }
}

#[test]
fn only_a_linked_unicast_flow_is_judged() {
    let off = ResendLink {
        on: false,
        ..link()
    };
    let multicast = ResendLink {
        multicast: true,
        ..link()
    };
    for none in [None, Some(off), Some(multicast)] {
        assert_eq!(seen(none, false, Some(State::Silent)), Seen::Nothing);
    }
    assert_eq!(seen(Some(link()), true, None), Seen::Leased);
    let gone = ResendLink {
        target: None,
        ..link()
    };
    assert_eq!(
        seen(Some(gone), true, Some(State::Granted)),
        Seen::Without(Some(Missing::NoRecord)),
        "the endpoint's state of a target gone is not the slot's"
    );
    for (client, why) in [
        (None, None),
        (Some(State::Asking), None),
        (Some(State::Granted), None),
        (Some(State::Silent), Some(Missing::Silent)),
        (Some(State::Refused(Status::NoFlow)), Some(Missing::NoFlow)),
        (
            Some(State::Refused(Status::TooWide)),
            Some(Missing::TooWide),
        ),
    ] {
        assert_eq!(
            seen(Some(link()), false, client),
            Seen::Without(why),
            "{client:?}"
        );
    }
}

#[test]
fn a_link_is_told_after_a_minute_once_and_ends_with_its_lease() {
    let silent = Seen::Without(Some(Missing::Silent));
    let mut s = Standing::default();
    assert_eq!(s.look(0, 4, silent, 5 * S), None);
    assert_eq!(s.look(0, 4, silent, 65 * S - 1), None);
    assert_eq!(s.worst(), None);
    assert_eq!(
        s.look(0, 4, silent, 65 * S),
        Some(Change::Missing(Missing::Silent)),
        "at 60 s without a lease"
    );
    assert_eq!(s.worst(), Some(Missing::Silent));
    assert_eq!(s.look(0, 4, silent, 66 * S), None, "told once");
    // Asked again (the record came back): the reason told stays.
    assert_eq!(s.look(0, 4, Seen::Without(None), 67 * S), None);
    assert_eq!(s.worst(), Some(Missing::Silent));
    // The reason moved: told once more.
    let refused = Seen::Without(Some(Missing::NoFlow));
    assert_eq!(
        s.look(0, 4, refused, 68 * S),
        Some(Change::Missing(Missing::NoFlow))
    );
    assert_eq!(s.look(0, 4, refused, 69 * S), None);
    // The lease is back.
    assert_eq!(s.look(0, 4, Seen::Leased, 70 * S), Some(Change::Back));
    assert_eq!(s.worst(), None);
    assert_eq!(s.look(0, 4, Seen::Leased, 71 * S), None);
    // Lost again: a whole minute again, so nothing flaps.
    assert_eq!(s.look(0, 4, silent, 72 * S), None);
    assert_eq!(s.look(0, 4, silent, 131 * S), None);
    assert_eq!(s.look(0, 4, Seen::Leased, 132 * S), None, "never told");
}

#[test]
fn an_endpoint_that_never_asks_is_told_too() {
    let mut s = Standing::default();
    assert_eq!(s.look(3, 1, Seen::Without(None), 0), None);
    assert_eq!(
        s.look(3, 1, Seen::Without(None), 60 * S),
        Some(Change::Missing(Missing::NotAsked))
    );
}

#[test]
fn a_link_off_or_another_flow_ends_what_was_told() {
    let silent = Seen::Without(Some(Missing::Silent));
    let mut s = Standing::default();
    s.look(0, 4, silent, 0);
    s.look(0, 4, silent, 60 * S);
    assert_eq!(s.look(0, 4, Seen::Nothing, 61 * S), Some(Change::Ended));
    assert_eq!(s.look(0, 4, Seen::Nothing, 62 * S), None);
    s.look(0, 4, silent, 100 * S);
    s.look(0, 4, silent, 160 * S);
    assert_eq!(s.worst(), Some(Missing::Silent));
    // Another flow in the slot waits a minute of its own.
    assert_eq!(s.look(0, 5, silent, 161 * S), Some(Change::Ended));
    assert_eq!(s.worst(), None);
    assert_eq!(s.look(0, 5, silent, 220 * S), None);
    assert_eq!(
        s.look(0, 5, silent, 221 * S),
        Some(Change::Missing(Missing::Silent))
    );
    // An untold flow replaced tells nothing.
    s.look(1, 1, silent, 0);
    assert_eq!(s.look(1, 2, silent, 1), None);
    assert_eq!(s.look(MAX_FLOWS, 1, silent, 0), None);
}

#[test]
fn the_worst_of_several_links_is_shown() {
    let shown = Shown::default();
    assert_eq!(shown.now(), None);
    for m in Missing::ALL {
        shown.set(Some(m));
        assert_eq!(shown.now(), Some(m));
    }
    shown.set(None);
    assert_eq!(shown.now(), None);
    let mut s = Standing::default();
    for (slot, why) in [(0, Missing::NoRecord), (1, Missing::Silent)] {
        s.look(slot, 1, Seen::Without(Some(why)), 0);
        s.look(slot, 1, Seen::Without(Some(why)), 60 * S);
    }
    assert_eq!(s.worst(), Some(Missing::Silent));
    s.look(1, 1, Seen::Leased, 61 * S);
    assert_eq!(s.worst(), Some(Missing::NoRecord));
}
