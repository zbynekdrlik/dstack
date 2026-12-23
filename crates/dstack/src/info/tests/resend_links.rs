// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack's resend-links requests (dstack #524): the bodies' codecs, the
//! requests' opcodes, the paging, the replies' bound and sequence, the
//! share relay, the server answering the asker alone (a member's reply
//! through its manager), and the client. Each reply is read back with the
//! independent walker (`tests/it/conformance/resend_links.rs`), never only
//! with our parser.

use std::sync::Mutex as StdMutex;

use super::*;

use crate::info::resend_links::{
    Ability, ENTRY_LEN, ENTRY_V1_LEN, HEAD_LEN, MAX_BODY, Name, Outcome, PAGE, ResendLinksError,
    ResendState, STATE_REPLY_OPCODE, STATE_VERSION, SWITCH_LEN, SWITCH_REPLY_OPCODE, SWITCHED_LEN,
    SlotEntry, SlotState, SwitchAsk, Switched, after_of, is_state_request, is_switch_request,
    page_of, parse_state, parse_switch, parse_switched, state_body, switch_body, switched_body,
    tag_of,
};
use crate::resend::asking::AskCounts;

#[path = "../../../tests/it/conformance/resend_links.rs"]
mod walk;

const STATE_REQUEST: [u8; 8] = [0x07, 0x31, 0xd5, 0xb7, 0, 0, 0, 0];
const SWITCH_REQUEST: [u8; 8] = [0x07, 0x31, 0xd5, 0xb9, 0, 0, 0, 0];

/// A state request after slot `after`, tagged `tag`.
fn state_ask(after: u32, tag: u32) -> Vec<u8> {
    let mut d = asking(STATE_REQUEST);
    d.extend_from_slice(&after.to_be_bytes());
    d.extend_from_slice(&tag.to_be_bytes());
    d
}

/// A switch request from the walker's table.
fn switch_ask(tag: u32, on: u8, receiver: &str, source: &str) -> Vec<u8> {
    let mut d = asking(SWITCH_REQUEST);
    d.extend_from_slice(&walk::switch_request(tag, on, receiver, source));
    d
}

/// Counts whose every field differs from every other in every byte.
fn counts(k: u64) -> AskCounts {
    let c = |n: u64| 0x0101_0101_0101_0101 * n + k;
    AskCounts {
        asked: c(1),
        lost: c(2),
        recovered: c(3),
        duplicated: c(4),
        too_late: c(5),
        nacks: c(6),
        nack_errors: c(7),
        dropped: c(8),
        hellos: c(9),
        granted: c(10),
        refused: c(11),
        given_up: c(12),
    }
}

fn entry(slot: u8) -> SlotEntry {
    SlotEntry {
        slot,
        state: SlotState::of(slot % 8).unwrap(),
        target: Some(SocketAddrV4::new(Ipv4Addr::new(10, 0, slot, 11), 31849)),
        lease_left_ms: 0x0a0b_0c00 + u32::from(slot),
        source: Name::new(&format!("source-{slot}")),
        counts: counts(u64::from(slot)),
    }
}

/// A device's state: `slots` listed slots from 1, three links.
fn full(slots: u8) -> ResendState {
    ResendState {
        version: STATE_VERSION,
        sequence: 0,
        tag: 0,
        after: 0,
        started_unix_ms: 0x0102_0304_0506,
        ability: Ability::Asks,
        serves: true,
        resend_port: 31850,
        more: false,
        links: vec![Name::new("alpha"), Name::new("beta"), Name::new("gamma")],
        links_total: 3,
        slots: (1..=slots).map(entry).collect(),
    }
}

/// `body` as a reply packet of `opcode`.
fn packet(opcode: [u8; 8], body: &[u8]) -> Vec<u8> {
    let mut mc = InfoBuilder::new(identity());
    mc.packet(START_INFO, opcode, body)
}

#[test]
fn a_state_page_of_every_count_walks_and_reads_back() {
    for n in [0u8, 1, 3, 8] {
        let mut s = full(n);
        s.sequence = 0x1112_1314;
        s.tag = 0x2122_2324;
        s.after = 0x3132_3334;
        s.more = n == 3;
        let body = state_body(&s);
        assert_eq!(body.len(), HEAD_LEN + usize::from(n) * ENTRY_LEN);
        assert_eq!(parse_state(&body), Ok(s.clone()));
        let w = walk::state(&packet(STATE_REPLY_OPCODE, &body)).expect("walked");
        assert_eq!(w.device_id, identity().device_id);
        let h = &w.head;
        assert_eq!(
            (
                h.get("count"),
                h.get("sequence"),
                h.get("tag"),
                h.get("after"),
                h.get("started_unix_ms")
            ),
            (
                u64::from(n),
                0x1112_1314,
                0x2122_2324,
                0x3132_3334,
                0x0102_0304_0506
            )
        );
        assert_eq!(
            (
                h.get("ability"),
                h.get("serves"),
                h.get("resend_port"),
                h.get("more"),
                h.get("links"),
                h.get("links_total")
            ),
            (0, 1, 31850, u64::from(n == 3), 3, 3)
        );
        assert_eq!(h.names, ["alpha", "beta", "gamma"]);
        for (e, w) in s.slots.iter().zip(&w.entries) {
            let c = e.counts;
            assert_eq!(
                (w.get("slot"), w.get("state"), w.get("lease_left_ms")),
                (
                    u64::from(e.slot),
                    u64::from(e.state.code()),
                    u64::from(e.lease_left_ms)
                )
            );
            assert_eq!(
                (w.get("target_ip"), w.get("target_port")),
                (u64::from(u32::from(*e.target.unwrap().ip())), 31849)
            );
            assert_eq!(w.names, [e.source.as_str()]);
            assert_eq!(
                [
                    w.get("asked"),
                    w.get("lost"),
                    w.get("recovered"),
                    w.get("duplicated"),
                    w.get("too_late"),
                    w.get("nacks"),
                    w.get("nack_errors"),
                    w.get("dropped"),
                    w.get("hellos"),
                    w.get("granted"),
                    w.get("refused")
                ],
                [
                    c.asked,
                    c.lost,
                    c.recovered,
                    c.duplicated,
                    c.too_late,
                    c.nacks,
                    c.nack_errors,
                    c.dropped,
                    c.hellos,
                    c.granted,
                    c.refused
                ]
            );
        }
    }
}

#[test]
fn a_state_writes_one_page_eight_links_and_no_target_as_zeros() {
    let mut s = full(11);
    s.links = (0..10).map(|k| Name::new(&format!("l{k}"))).collect();
    s.links_total = 10;
    s.slots[0].target = None;
    s.ability = Ability::NoEndpoint;
    let body = state_body(&s);
    assert_eq!(body.len(), MAX_BODY);
    let read = parse_state(&body).unwrap();
    assert_eq!(
        (read.slots.len(), read.links.len(), read.links_total),
        (PAGE, 8, 10)
    );
    assert_eq!(
        (read.slots[0].target, read.ability),
        (None, Ability::NoEndpoint)
    );
    let w = walk::state(&packet(STATE_REPLY_OPCODE, &body)).unwrap();
    assert_eq!(
        (
            w.entries[0].get("target_ip"),
            w.entries[0].get("target_port")
        ),
        (0, 0)
    );
    assert_eq!(w.head.get("ability"), 2);
    // The longest reply goes through the share relay.
    assert_eq!(
        HEADER_LEN + MAX_BODY + share::ADDRESSED_LEN,
        1447,
        "under the relay's 1500"
    );
    assert_eq!(MAX_BODY, 288 + 8 * 140);
}

#[test]
fn the_state_reader_refuses_what_no_version_writes() {
    let good = state_body(&full(1));
    let at = |o: usize, b: u8| {
        let mut x = good.clone();
        x[o] = b;
        parse_state(&x)
    };
    assert_eq!(
        parse_state(&good[..HEAD_LEN - 1]),
        Err(ResendLinksError::Length(HEAD_LEN - 1))
    );
    assert_eq!(
        parse_state(&good[..good.len() - 1]),
        Err(ResendLinksError::Length(good.len() - 1))
    );
    let mut longer = good.clone();
    longer.push(0);
    assert_eq!(
        parse_state(&longer),
        Err(ResendLinksError::Length(good.len() + 1))
    );
    assert_eq!(at(1, 3), Err(ResendLinksError::Version(3)));
    assert_eq!(at(1, 0), Err(ResendLinksError::Version(0)));
    // Version 1 at version 2's length: refused by its own length.
    assert_eq!(at(1, 1), Err(ResendLinksError::Length(good.len())));
    assert_eq!(at(3, 9), Err(ResendLinksError::Count(9)));
    for (o, what) in [
        (0x18, "ability"),
        (0x19, "flag"),
        (0x1c, "flag"),
        (0x1d, "link count"),
        (HEAD_LEN, "slot"),
        (HEAD_LEN + 1, "state"),
    ] {
        let byte = match what {
            "ability" => 3,
            "flag" => 2,
            "link count" => 9,
            "slot" => 0,
            _ => 8,
        };
        assert_eq!(
            at(o, byte),
            Err(ResendLinksError::Byte { at: o, byte, what }),
            "{what}"
        );
    }
    assert_eq!(
        at(HEAD_LEN, 33),
        Err(ResendLinksError::Byte {
            at: HEAD_LEN,
            byte: 33,
            what: "slot"
        })
    );
    // A name: its length past its room, no UTF-8.
    assert_eq!(
        at(0x20, 32),
        Err(ResendLinksError::Byte {
            at: 0x20,
            byte: 32,
            what: "name length"
        })
    );
    assert_eq!(
        at(0x21, 0xff),
        Err(ResendLinksError::Byte {
            at: 0x21,
            byte: 0xff,
            what: "UTF-8 name"
        })
    );
    assert_eq!(
        at(HEAD_LEN + 0x0c, 32),
        Err(ResendLinksError::Byte {
            at: HEAD_LEN + 0x0c,
            byte: 32,
            what: "name length"
        })
    );
    // Slot 32 is the last.
    assert!(at(HEAD_LEN, 32).is_ok());
}

#[test]
fn a_device_s_state_is_paged_by_slot() {
    let all = full(19);
    let first = page_of(&all, 0);
    let slots = |p: &ResendState| p.slots.iter().map(|e| e.slot).collect::<Vec<_>>();
    assert_eq!((slots(&first), first.more), ((1..=8).collect(), true));
    let second = page_of(&all, 8);
    assert_eq!((slots(&second), second.more), ((9..=16).collect(), true));
    let last = page_of(&all, 16);
    assert_eq!((slots(&last), last.more), (vec![17, 18, 19], false));
    assert_eq!(slots(&page_of(&all, 19)), Vec::<u8>::new());
    // After a slot not listed: the next listed one.
    let mut gaps = full(0);
    gaps.slots = [2, 5, 30].map(entry).to_vec();
    assert_eq!(slots(&page_of(&gaps, 3)), vec![5, 30]);
    // Eight slots fill one page with nothing more.
    assert!(!page_of(&full(8), 0).more);
    assert_eq!(page_of(&all, 0).links, all.links);
    assert_eq!(page_of(&all, 0).after, 0);
    assert_eq!(page_of(&all, 8).after, 8);
}

#[test]
fn a_switch_request_and_its_reply_read_by_their_bytes() {
    let d = switch_ask(0x0102_0304, 1, "Stream-Obs", "dsg");
    assert_eq!(
        parse_switch(&d),
        Some(SwitchAsk {
            tag: 0x0102_0304,
            on: 1,
            receiver: Name::new("Stream-Obs"),
            source: Some(Name::new("dsg")),
        })
    );
    // Our writer writes the walker's bytes.
    assert_eq!(
        switch_body(
            0x0102_0304,
            true,
            &Name::new("Stream-Obs"),
            &Name::new("dsg")
        )[..],
        walk::switch_request(0x0102_0304, 1, "Stream-Obs", "dsg")[..]
    );
    assert_eq!(
        switch_body(9, false, &Name::new("a"), &Name::new("b"))[..],
        walk::switch_request(9, 0, "a", "b")[..]
    );
    // A shorter body or an unreadable receiver: no request.
    assert_eq!(parse_switch(&d[..d.len() - 1]), None);
    let mut long_receiver = d.clone();
    long_receiver[HEADER_LEN + 8] = 32;
    assert_eq!(parse_switch(&long_receiver), None);
    let mut bad_utf8 = d.clone();
    bad_utf8[HEADER_LEN + 9] = 0xff;
    assert_eq!(parse_switch(&bad_utf8), None);
    // An unreadable source is a request without one (a bad request).
    let mut bad_source = d.clone();
    bad_source[HEADER_LEN + 0x28] = 40;
    assert_eq!(parse_switch(&bad_source).unwrap().source, None);
    let mut bad_source = d.clone();
    bad_source[HEADER_LEN + 0x29] = 0xc3;
    assert_eq!(parse_switch(&bad_source).unwrap().source, None);
    // A longer body reads as its first SWITCH_LEN bytes.
    let mut longer = d.clone();
    longer.push(7);
    assert_eq!(parse_switch(&longer), parse_switch(&d));

    let s = Switched {
        outcome: Outcome::TooMany,
        on: 1,
        sequence: 0x1112_1314,
        tag: 0x2122_2324,
        linked: true,
        links_total: 0x0809,
        source: Name::new("dsg"),
    };
    let body = switched_body(&s);
    assert_eq!(body.len(), SWITCHED_LEN);
    assert_eq!(parse_switched(&body), Ok(s));
    let (id, w) = walk::switched(&packet(SWITCH_REPLY_OPCODE, &body)).expect("walked");
    assert_eq!(id, identity().device_id);
    assert_eq!(
        (
            w.get("outcome"),
            w.get("on"),
            w.get("sequence"),
            w.get("tag"),
            w.get("linked"),
            w.get("links_total")
        ),
        (4, 1, 0x1112_1314, 0x2122_2324, 1, 0x0809)
    );
    assert_eq!(w.names, ["dsg"]);
    let at = |o: usize, b: u8| {
        let mut x = body;
        x[o] = b;
        parse_switched(&x)
    };
    assert_eq!(
        parse_switched(&body[..SWITCHED_LEN - 1]),
        Err(ResendLinksError::Length(SWITCHED_LEN - 1))
    );
    assert_eq!(at(1, 2), Err(ResendLinksError::Version(2)));
    assert_eq!(
        at(2, 7),
        Err(ResendLinksError::Byte {
            at: 2,
            byte: 7,
            what: "outcome"
        })
    );
    assert_eq!(
        at(0x0c, 2),
        Err(ResendLinksError::Byte {
            at: 0x0c,
            byte: 2,
            what: "flag"
        })
    );
    assert_eq!(
        at(0x10, 32),
        Err(ResendLinksError::Byte {
            at: 0x10,
            byte: 32,
            what: "name length"
        })
    );
}

#[test]
fn the_requests_are_known_by_their_opcodes_and_their_words() {
    assert!(is_state_request(&STATE_REQUEST) && is_switch_request(&SWITCH_REQUEST));
    assert!(is_state_request(&[0x07, 0x2a, 0xd5, 0xb7, 0, 0, 0, 0]));
    for other in [
        [0x07, 0x31, 0xd5, 0xb6, 0, 0, 0, 0],
        [0x07, 0x31, 0xd5, 0xb8, 0, 0, 0, 0],
        [0x07, 0x31, 0xd5, 0xb7, 0, 0, 0, 1],
        [0x06, 0x31, 0xd5, 0xb7, 0, 0, 0, 0],
        [0x07, 0x31, 0xd4, 0xb7, 0, 0, 0, 0],
    ] {
        assert!(!is_state_request(&other), "{other:02x?}");
    }
    assert!(!is_switch_request(&[0x07, 0x31, 0xd5, 0xb9, 1, 0, 0, 0]));
    assert!(!is_switch_request(&STATE_REQUEST));
    assert_eq!(
        parse_request(&asking(STATE_REQUEST)).map(|r| r.kind),
        Some(Kind::ResendState)
    );
    assert_eq!(
        parse_request(&asking(SWITCH_REQUEST)).map(|r| r.kind),
        Some(Kind::ResendSwitch)
    );
    let d = state_ask(0x0a0b_0c0d, 0x0102_0304);
    assert_eq!((after_of(&d), tag_of(&d)), (0x0a0b_0c0d, 0x0102_0304));
    assert_eq!((after_of(&d[..35]), tag_of(&d[..39])), (0, 0));
    assert_eq!(
        (after_of(&d[..36]), tag_of(&d[..40])),
        (0x0a0b_0c0d, 0x0102_0304)
    );
    assert_eq!(SWITCH_LEN, 0x48);
}

#[test]
fn only_the_unicast_path_answers_each_within_its_own_bound() {
    let mut mc = InfoBuilder::new(identity());
    let mut limit = Limit::default();
    let now = Instant::now();
    for d in [state_ask(0, 0), switch_ask(1, 1, "test-device", "dsg")] {
        assert_eq!(mc.answer(&d), None, "never to the info group");
        assert_eq!(mc.answer_within(&mut limit, now, &d), None);
    }
    let read = || Some(full(2));
    let mut read_count = 0;
    for k in 1..=limit::PER_SPAN as u32 {
        let reply = mc
            .resend_state_within(&mut limit, now, &state_ask(0, 40 + k), || {
                read_count += 1;
                read()
            })
            .expect("within the bound");
        let w = walk::state(&reply).unwrap();
        assert_eq!(
            (w.head.get("sequence"), w.head.get("tag")),
            (u64::from(k), u64::from(40 + k))
        );
    }
    assert_eq!(
        mc.resend_state_within(&mut limit, now, &state_ask(0, 0), || panic!(
            "not read past the bound"
        )),
        None
    );
    assert_eq!(read_count, limit::PER_SPAN);
    // The switch's bound is its own; the switch is made only within it.
    let ask = switch_ask(5, 1, "test-device", "dsg");
    let switched = |a: &SwitchAsk| {
        Some(Switched {
            outcome: Outcome::Done,
            on: a.on,
            sequence: 0,
            tag: a.tag,
            linked: true,
            links_total: 1,
            source: a.source.unwrap(),
        })
    };
    for k in 1..=limit::PER_SPAN as u32 {
        let reply = mc
            .resend_switch_within(&mut limit, now, &ask, switched)
            .unwrap();
        let (_, w) = walk::switched(&reply).unwrap();
        assert_eq!(
            (w.get("sequence"), w.get("tag"), w.get("on")),
            (u64::from(k), 5, 1)
        );
    }
    assert_eq!(
        mc.resend_switch_within(&mut limit, now, &ask, |_| panic!(
            "no switch past the bound"
        )),
        None
    );
    // Neither answers the other's request or another device's.
    let mut fresh = Limit::default();
    assert_eq!(
        mc.resend_state_within(&mut fresh, now, &ask, || panic!("not a state request")),
        None
    );
    assert_eq!(
        mc.resend_switch_within(&mut fresh, now, &state_ask(0, 0), |_| panic!(
            "not a switch"
        )),
        None
    );
    assert_eq!(
        mc.resend_switch_within(&mut fresh, now, &ask, |_| None),
        None
    );
    assert_eq!(
        mc.resend_state_within(&mut fresh, now, &state_ask(0, 0), || None),
        None
    );
    // A switch that does not read is not answered and switches nothing.
    let short = &ask[..ask.len() - 1];
    assert_eq!(
        mc.resend_switch_within(&mut fresh, now, short, |_| panic!("not read")),
        None
    );
}

#[test]
fn the_state_read_answers_the_page_past_the_asker_s_slot() {
    let mut mc = InfoBuilder::new(identity());
    let mut limit = Limit::default();
    let reply = mc
        .resend_state_within(&mut limit, Instant::now(), &state_ask(8, 3), || {
            Some(full(11))
        })
        .unwrap();
    let w = walk::state(&reply).unwrap();
    assert_eq!(
        (w.head.get("count"), w.head.get("more"), w.head.get("after")),
        (3, 0, 8)
    );
    assert_eq!(w.entries[0].get("slot"), 9);
}

#[test]
fn both_replies_go_through_the_share_relay_and_nothing_else_of_their_opcode() {
    let state = packet(STATE_REPLY_OPCODE, &state_body(&full(2)));
    let switched = packet(
        SWITCH_REPLY_OPCODE,
        &switched_body(&Switched {
            outcome: Outcome::Done,
            on: 0,
            sequence: 1,
            tag: 2,
            linked: false,
            links_total: 0,
            source: Name::new("x"),
        }),
    );
    assert!(share::is_direct_reply(&state) && share::is_direct_reply(&switched));
    assert!(share::is_resend_reply(&state) && share::is_resend_reply(&switched));
    // Cut, a length field that lies, another start code, a body that does
    // not read: dropped.
    let mut lies = state.clone();
    lies[3] ^= 1;
    let mut start = switched.clone();
    start[1] = 0xfe;
    let mut bad = switched.clone();
    bad[HEADER_LEN + 2] = 9;
    // Framed whole with the state opcode, a body that does not read (the
    // review's finding: each opcode's body is checked by its own reader).
    let mut bad_state = state.clone();
    bad_state[HEADER_LEN + 1] = 9;
    // Each opcode with the other's body.
    let mut crossed = state.clone();
    crossed[24..32].copy_from_slice(&SWITCH_REPLY_OPCODE);
    for p in [
        &state[..state.len() - 1],
        &lies[..],
        &start[..],
        &bad[..],
        &bad_state[..],
        &crossed[..],
        &switched[..40],
    ] {
        assert!(!share::is_resend_reply(p) && !share::is_direct_reply(p));
    }
    // The manager relays both requests with their asker.
    let peer: SocketAddr = "127.0.0.9:4000".parse().unwrap();
    for d in [state_ask(0, 0), switch_ask(1, 1, "a", "b")] {
        assert_eq!(
            server::relay_of(&d, peer),
            share::Msg::Ask(v4(peer), d.clone())
        );
    }
}

/// A beat with a resend state and a switch that records what it got.
struct Linked {
    state: ResendState,
    name: &'static str,
    switched: StdMutex<Vec<(SwitchAsk, Option<SocketAddrV4>)>>,
}

impl Linked {
    fn new(name: &'static str, slots: u8) -> Linked {
        Linked {
            state: full(slots),
            name,
            switched: StdMutex::new(Vec::new()),
        }
    }
}

impl Beat for Linked {
    fn records(&self) -> Option<Records> {
        None
    }

    fn resend_state(&self) -> Option<ResendState> {
        Some(self.state.clone())
    }

    fn resend_switch(&self, ask: &SwitchAsk, asker: Option<SocketAddrV4>) -> Option<Switched> {
        if !ask.receiver.as_str().eq_ignore_ascii_case(self.name) {
            return None;
        }
        self.switched.lock().unwrap().push((*ask, asker));
        Some(Switched {
            outcome: Outcome::Done,
            on: ask.on,
            sequence: 0,
            tag: ask.tag,
            linked: ask.on == 1,
            links_total: 1,
            source: ask.source.unwrap_or(Name::new("")),
        })
    }
}

#[test]
fn a_beat_has_no_resend_links_by_default() {
    assert_eq!(NoClock.resend_state(), None);
    assert_eq!(
        NoClock.resend_switch(&parse_switch(&switch_ask(1, 1, "a", "b")).unwrap(), None),
        None
    );
}

/// The server answers the state and the switch to the asker alone, and
/// names the asker to the switch; a switch for another device is not
/// answered.
#[tokio::test]
async fn the_server_answers_the_links_to_the_asker_alone() {
    let (at, info_rx, beat_rx, to, sock) = loopback(NEVER).await;
    let beat = Arc::new(Linked::new("test-device", 2));
    let task = tokio::spawn(serve_info(
        sock,
        InfoBuilder::new(identity()),
        to,
        Arc::clone(&beat) as Arc<dyn Beat>,
        Arc::new(Changes::default()),
        Arc::new(Requests::default()),
    ));
    recv(&info_rx).await;
    recv(&info_rx).await;
    recv(&beat_rx).await;
    let asker = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    asker.send_to(&state_ask(0, 9), at).await.unwrap();
    let mut buf = [0u8; 2048];
    let (n, from) = tokio::time::timeout(BOUND, asker.recv_from(&mut buf))
        .await
        .expect("the state")
        .unwrap();
    assert_eq!(from, at);
    let w = walk::state(&buf[..n]).expect("walked");
    assert_eq!((w.head.get("count"), w.head.get("tag")), (2, 9));
    asker
        .send_to(&switch_ask(4, 1, "someone-else", "dsg"), at)
        .await
        .unwrap();
    asker
        .send_to(&switch_ask(5, 1, "TEST-device", "dsg"), at)
        .await
        .unwrap();
    let (n, _) = tokio::time::timeout(BOUND, asker.recv_from(&mut buf))
        .await
        .expect("the switch")
        .unwrap();
    let (_, w) = walk::switched(&buf[..n]).unwrap();
    assert_eq!((w.get("tag"), w.get("outcome"), w.get("linked")), (5, 0, 1));
    let got = beat.switched.lock().unwrap().clone();
    assert_eq!(got.len(), 1, "another device's switch is not ours");
    assert_eq!(
        got[0].1,
        Some(v4(asker.local_addr().unwrap())),
        "the asker named"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(200), info_rx.recv_from(&mut buf))
            .await
            .is_err(),
        "nothing to the info group"
    );
    task.abort();
}

/// A member gets both requests with their sender through its manager, and
/// its replies go back to that sender; the member's switch names the
/// asker.
#[tokio::test]
async fn a_member_s_links_go_to_the_asker_through_the_manager() {
    let (at, info_rx, beat_rx, to, sock) = loopback(NEVER).await;
    let share = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let manager_at = share.local_addr().unwrap();
    let mut b_cfg = cfg();
    b_cfg.process_id = 1;
    let b = Identity::new(&b_cfg, net());
    let manager = tokio::spawn(serve_info_with(
        sock,
        Some(share),
        InfoBuilder::new(identity()),
        to,
        Arc::new(NoClock),
        Arc::new(Changes::default()),
        Arc::new(Requests::default()),
    ));
    recv(&info_rx).await;
    recv(&info_rx).await;
    recv(&beat_rx).await;
    let beat = Arc::new(Linked::new("member-b", 1));
    let member = tokio::spawn(serve_member(
        UdpSocket::bind("127.0.0.1:0").await.unwrap(),
        manager_at,
        v4(at),
        InfoBuilder::new(b.clone()),
        to,
        Arc::clone(&beat) as Arc<dyn Beat>,
        Arc::new(Changes::default()),
        Arc::new(Requests::default()),
    ));
    recv(&info_rx).await;
    recv(&info_rx).await;
    recv(&beat_rx).await;
    let asker = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut buf = [0u8; 2048];
    asker.send_to(&state_ask(0, 1), at).await.unwrap();
    let (n, from) = tokio::time::timeout(BOUND, asker.recv_from(&mut buf))
        .await
        .expect("the member's state")
        .unwrap();
    assert_eq!(from, at);
    let w = walk::state(&buf[..n]).unwrap();
    assert_eq!((w.device_id, w.head.get("count")), (b.device_id, 1));
    asker
        .send_to(&switch_ask(2, 0, "member-b", "dsg"), at)
        .await
        .unwrap();
    let (n, _) = tokio::time::timeout(BOUND, asker.recv_from(&mut buf))
        .await
        .expect("the member's switch")
        .unwrap();
    let (id, w) = walk::switched(&buf[..n]).unwrap();
    assert_eq!((id, w.get("tag"), w.get("linked")), (b.device_id, 2, 0));
    assert_eq!(
        beat.switched.lock().unwrap()[0].1,
        Some(v4(asker.local_addr().unwrap()))
    );
    member.abort();
    manager.abort();
}

/// The client reads every page of a device's state from a server on a
/// 8700 of its own address (127.0.39.5), and switches a link.
#[tokio::test]
async fn the_client_reads_every_page_and_switches_a_link() {
    let ip = Ipv4Addr::new(127, 0, 39, 5);
    let (_, info_rx, beat_rx, to, _) = loopback(NEVER).await;
    let sock = UdpSocket::bind((ip, REQUEST_PORT)).await.unwrap();
    let beat = Arc::new(Linked::new("test-device", 19));
    let task = tokio::spawn(serve_info(
        sock,
        InfoBuilder::new(identity()),
        to,
        Arc::clone(&beat) as Arc<dyn Beat>,
        Arc::new(Changes::default()),
        Arc::new(Requests::default()),
    ));
    recv(&info_rx).await;
    recv(&info_rx).await;
    recv(&beat_rx).await;
    let id = identity().device_id;
    let got = tokio::task::spawn_blocking(move || {
        let s = client::unicast_socket(Ipv4Addr::LOCALHOST).unwrap();
        let state = client::resend_state(&s, ip, id, BOUND);
        let other = client::resend_state(&s, ip, [7; 8], Duration::from_millis(300));
        let on = client::resend_switch(&s, ip, Some(id), "Test-Device", "DSG", true, BOUND);
        let not_ours = client::resend_switch(
            &s,
            ip,
            Some(id),
            "nobody",
            "dsg",
            true,
            Duration::from_millis(300),
        );
        (state, other, on, not_ours)
    })
    .await
    .unwrap();
    let state = got.0.expect("read");
    let mut want = full(19);
    want.sequence = 3;
    assert_eq!(
        (
            state.slots.len(),
            state.more,
            state.links_total,
            state.links.len()
        ),
        (19, false, 3, 3)
    );
    assert_eq!(state.slots, want.slots);
    assert_eq!(state.started_unix_ms, want.started_unix_ms);
    assert!(matches!(got.1, Err(client::InfoError::Timeout { .. })));
    let on = got.2.expect("switched");
    assert_eq!((on.outcome, on.on, on.linked), (Outcome::Done, 1, true));
    assert!(matches!(got.3, Err(client::InfoError::Timeout { .. })));
    let switched = beat.switched.lock().unwrap().clone();
    assert_eq!(
        (switched[0].0.receiver, switched[0].0.source),
        (Name::new("Test-Device"), Some(Name::new("DSG")))
    );
    task.abort();
}

/// Against a stand-in device (127.0.39.6:8700), the client refuses a read
/// that never ends or does not belong together, at the page where it
/// shows, never a silent partial state (the reviews' findings): the same
/// slot again, an empty page that says more, pages from two starts, more
/// still at the page bound; a read that moves on and ends is taken whole.
#[test]
fn the_client_refuses_pages_that_never_end() {
    use std::sync::atomic::{AtomicU8, AtomicU32};
    let ip = Ipv4Addr::new(127, 0, 39, 6);
    let device = std::net::UdpSocket::bind((ip, REQUEST_PORT)).unwrap();
    device
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stopped = Arc::clone(&stop);
    let mode = Arc::new(AtomicU8::new(0));
    let shape = Arc::clone(&mode);
    let asks = Arc::new(AtomicU32::new(0));
    let asked = Arc::clone(&asks);
    let stand_in = std::thread::spawn(move || {
        let mut buf = [0u8; 2048];
        while !stopped.load(Ordering::Relaxed) {
            let Ok((n, from)) = device.recv_from(&mut buf) else {
                continue;
            };
            let d = &buf[..n];
            let first = asked.fetch_add(1, Ordering::Relaxed) == 0;
            let mut page = full(0);
            page.tag = tag_of(d);
            page.after = after_of(d);
            let next = u8::try_from(after_of(d)).unwrap() + 1;
            let (slots, more, restarted) = match (shape.load(Ordering::Relaxed), first) {
                // The same slot 1 every page, always more.
                (0, _) => (vec![1], true, false),
                // A new slot every page, always more.
                (1, _) => (vec![next], true, false),
                // An empty page that says more, always.
                (2, _) => (vec![], true, false),
                // Slot 1 with more, then slot 1 again as the last page.
                (3, true) => (vec![1], true, false),
                (3, false) => (vec![1], false, false),
                // An empty page that says more, then a last page.
                (4, true) => (vec![], true, false),
                (4, false) => (vec![2], false, false),
                // Slot 1 with more, then a last page of another start.
                (5, true) => (vec![1], true, false),
                (5, false) => (vec![2], false, true),
                // Slot 1 with more, then slot 2 as the last page.
                (_, true) => (vec![1], true, false),
                (_, false) => (vec![2], false, false),
            };
            page.slots = slots.into_iter().map(entry).collect();
            page.more = more;
            page.started_unix_ms += u64::from(restarted);
            let reply = packet(STATE_REPLY_OPCODE, &state_body(&page));
            device.send_to(&reply, from).unwrap();
        }
    });
    let s = client::unicast_socket(Ipv4Addr::LOCALHOST).unwrap();
    let id = identity().device_id;
    // Each refused shape and the ask it is refused at.
    for (k, at) in [(0u8, 2), (1, 5), (2, 1), (3, 2), (4, 1), (5, 2)] {
        mode.store(k, Ordering::Relaxed);
        asks.store(0, Ordering::Relaxed);
        let read = client::resend_state(&s, ip, id, BOUND);
        assert!(
            matches!(read, Err(client::InfoError::Malformed { .. })),
            "shape {k}: {read:?}"
        );
        assert_eq!(asks.load(Ordering::Relaxed), at, "shape {k}");
    }
    mode.store(6, Ordering::Relaxed);
    asks.store(0, Ordering::Relaxed);
    let whole = client::resend_state(&s, ip, id, BOUND).expect("a read that ends");
    let slots: Vec<u8> = whole.slots.iter().map(|e| e.slot).collect();
    assert_eq!((slots, whole.more), (vec![1, 2], false));
    stop.store(true, Ordering::Relaxed);
    stand_in.join().unwrap();
}

/// `body` (version 2, from our writer) as the version 1 body dstack
/// v0.6.276 and older wrote: version 1, each entry without its last 8
/// bytes (`given_up`).
fn as_version_1(body: &[u8]) -> Vec<u8> {
    let mut v1 = body[..HEAD_LEN].to_vec();
    v1[0..2].copy_from_slice(&1u16.to_be_bytes());
    for e in body[HEAD_LEN..].chunks(ENTRY_LEN) {
        v1.extend_from_slice(&e[..ENTRY_V1_LEN]);
    }
    v1
}

#[test]
fn an_entry_carries_its_given_up_count_and_a_version_1_body_still_reads() {
    let s = full(3);
    let body = state_body(&s);
    assert_eq!(u16::from_be_bytes([body[0], body[1]]), 2);
    // given_up sits at 0x84 of each entry, after the 11 counts.
    let e = HEAD_LEN + ENTRY_LEN;
    assert_eq!(
        u64::from_be_bytes(body[e + 0x84..e + 0x8c].try_into().unwrap()),
        s.slots[1].counts.given_up
    );
    let w = walk::state(&packet(STATE_REPLY_OPCODE, &body)).unwrap();
    assert_eq!(w.entries[2].get("given_up"), s.slots[2].counts.given_up);
    // A version 1 body: every field as before, given_up 0, version 1.
    let old = parse_state(&as_version_1(&body)).unwrap();
    assert_eq!(old.version, 1);
    let mut want = s.clone();
    want.version = 1;
    for e in &mut want.slots {
        e.counts.given_up = 0;
    }
    assert_eq!(old, want);
    // Version 2 at version 1's length is refused, and the reverse above.
    let mut short = as_version_1(&body);
    short[0..2].copy_from_slice(&2u16.to_be_bytes());
    assert_eq!(
        parse_state(&short),
        Err(ResendLinksError::Length(short.len()))
    );
    // An empty page of either version.
    assert_eq!(
        parse_state(&as_version_1(&state_body(&full(0))))
            .unwrap()
            .version,
        1
    );
    assert!(crate::info::share::is_resend_reply(&packet(
        STATE_REPLY_OPCODE,
        &as_version_1(&body)
    )));
}
