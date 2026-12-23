// SPDX-License-Identifier: MIT OR Apache-2.0
//! dstack #656: an Audinate card set to 0.25 ms states `fpp=4,2` in its
//! channel record and grants 16 (strih-snv, 23.12.2026). A receiver with
//! room in its latency asks for 16, so the card sends a quarter of the
//! packets; one without the room keeps the record's most.

use super::*;

/// The card's record: 4 slots, 2 to 4 frames a packet, 0.25 ms.
fn card(ip: Ipv4Addr) -> Advertised {
    Advertised {
        fpp_min: 2,
        fpp_max: 4,
        latency_ns: 250_000,
        ..adv(ip, 1)
    }
}

/// A device at `latency_ns` with RX 1 on the card's channel.
fn receiver(latency_ns: u64, arc_rx_fpp: Option<u16>) -> (Manager, Fake) {
    let net = Fake::default();
    net.add("card", "TX 1", card(PEER_IP));
    let mut cfg = cfg();
    cfg.latency_ns = latency_ns;
    cfg.arc_rx_fpp = arc_rx_fpp;
    let mut m = Manager::new(&cfg, "test-device", OUR_IP, ports());
    m.set(0, Some(sub("TX 1", "card")));
    (m, net)
}

/// The fpp of the first request of a device at `latency_ns`.
fn first(latency_ns: u64, arc_rx_fpp: Option<u16>) -> u16 {
    let (mut m, net) = receiver(latency_ns, arc_rx_fpp);
    requests(&m.tick(0, &NONE, &net))[0].2.fpp
}

/// The fpps asked in `seconds`, each request answered by its number and
/// its fpp.
fn asked(
    m: &mut Manager,
    net: &Fake,
    seconds: u64,
    answer: impl Fn(usize, u16) -> Answer,
) -> Vec<(u64, u16)> {
    let mut out = Vec::new();
    for tick in 0..=seconds * 10 {
        let t = tick * 100 * MS;
        for (flow, _, req) in requests(&m.tick(t, &NONE, net)) {
            m.answered(flow, answer(out.len(), req.fpp), t);
            out.push((t / S, req.fpp));
        }
    }
    out
}

fn fpps(asked: &[(u64, u16)]) -> Vec<u16> {
    asked.iter().map(|&(_, fpp)| fpp).collect()
}

#[test]
fn a_receiver_with_room_asks_a_card_for_16_frames_a_packet() {
    assert_eq!(first(9 * MS, None), 16);
}

#[test]
fn room_is_sixteen_packets_of_the_flow_s_latency() {
    // 256 samples at 96 kHz.
    assert_eq!(first(2_666_667, None), 16);
    assert_eq!(first(2_656_250, None), 4, "255 samples");
    assert_eq!(first(MS, None), 4);
    // The transmitter's own latency counts too: the flow is read there.
    let (mut m, net) = receiver(MS, None);
    let slow = Advertised {
        latency_ns: 10 * MS,
        ..card(PEER_IP)
    };
    net.add("card", "TX 1", slow);
    assert_eq!(requests(&m.tick(0, &NONE, &net))[0].2.fpp, 16);
}

#[test]
fn a_device_that_sets_arc_rx_fpp_keeps_the_record_s_most() {
    assert_eq!(first(9 * MS, Some(4)), 4);
}

#[test]
fn a_record_above_16_keeps_its_most() {
    let (mut m, net) = receiver(9 * MS, None);
    let big = Advertised {
        fpp_max: 32,
        ..card(PEER_IP)
    };
    net.add("card", "TX 1", big);
    assert_eq!(requests(&m.tick(0, &NONE, &net))[0].2.fpp, 32);
}

#[test]
fn a_card_that_refuses_16_is_asked_for_its_record_s_most() {
    for code in [0x0302, 0x0314] {
        let (mut m, net) = receiver(9 * MS, None);
        let got = asked(&mut m, &net, 40, |_, fpp| {
            if fpp > 4 {
                Answer::Refused(code)
            } else {
                Answer::Granted([0, 0, 0, 9, 0, 9])
            }
        });
        // The next round comes after 9 s as ever; the size is kept (no
        // audio here, so a granted flow expires and is asked for again).
        assert_eq!(got[0], (0, 16), "{got:?}");
        assert_eq!(got[1], (9, 4), "{got:?}");
        assert!(got.len() > 2, "{got:?}");
        assert!(got[1..].iter().all(|&(_, fpp)| fpp == 4), "{got:?}");
    }
}

#[test]
fn a_refused_16_is_no_failure_of_the_channel() {
    let (mut m, net) = receiver(9 * MS, None);
    let r = requests(&m.tick(0, &NONE, &net));
    m.answered(r[0].0, Answer::Refused(0x0302), 0);
    assert_eq!(m.status(0), Some(SubStatus::Unresolved));
}

#[test]
fn both_sizes_refused_is_one_lasting_failure() {
    let (mut m, net) = receiver(9 * MS, None);
    let got = asked(&mut m, &net, 60, |_, _| Answer::Refused(0x0302));
    // 16 is not tried again: the status would change with every round.
    assert_eq!(got[0].1, 16, "{got:?}");
    assert!(got.len() > 2, "{got:?}");
    assert!(got[1..].iter().all(|&(_, fpp)| fpp == 4), "{got:?}");
    assert_eq!(m.status(0), Some(SubStatus::TxFail));
}

#[test]
fn a_full_card_s_refusal_says_nothing_about_the_size() {
    let (mut m, net) = receiver(9 * MS, None);
    let got = asked(&mut m, &net, 20, |_, _| {
        Answer::Refused(status::TOO_MANY_TX_FLOWS)
    });
    assert!(
        got.len() > 1 && fpps(&got).iter().all(|&f| f == 16),
        "{got:?}"
    );
    assert_eq!(m.status(0), Some(SubStatus::TooManyTxFlows));
}

#[test]
fn a_record_s_most_refused_as_too_small_still_steps_up() {
    let (mut m, net) = receiver(9 * MS, None);
    let got = asked(&mut m, &net, 60, |_, fpp| {
        if fpp == 8 {
            Answer::Granted([0, 0, 0, 9, 0, 9])
        } else {
            Answer::Refused(0x0314)
        }
    });
    assert_eq!(&fpps(&got)[..3], [16, 4, 8], "{got:?}");
    assert!(fpps(&got)[3..].iter().all(|&f| f == 8), "{got:?}");
}

#[test]
fn two_flows_refused_in_one_round_both_ask_the_record_s_most() {
    let net = Fake::default();
    let mut cfg = cfg();
    cfg.latency_ns = 9 * MS;
    let mut m = Manager::new(&cfg, "test-device", OUR_IP, ports());
    for id in 1..=8u16 {
        let a = Advertised {
            tx_channel_id: id,
            ..card(PEER_IP)
        };
        net.add("card", &format!("TX {id}"), a);
        m.set(usize::from(id) - 1, Some(sub(&format!("TX {id}"), "card")));
    }
    let got = asked(&mut m, &net, 9, |_, fpp| {
        if fpp > 4 {
            Answer::Refused(0x0302)
        } else {
            Answer::Granted([0, 0, 0, 9, 0, 9])
        }
    });
    assert_eq!(got, [(0, 16), (0, 16), (9, 4), (9, 4)]);
}

#[test]
fn at_most_64_refusals_are_kept_and_then_none_is_asked_past_its_record() {
    let net = Fake::default();
    let mut cfg = cfg();
    cfg.latency_ns = 9 * MS;
    let mut m = Manager::new(&cfg, "test-device", OUR_IP, ports());
    let other = |i: u8| Ipv4Addr::new(10, 0, 1, i);
    // Transmitters one after another on RX 1, each refusing 16.
    let mut firsts = Vec::new();
    for i in 0..66u8 {
        let name = format!("card-{i}");
        net.add(&name, "TX 1", card(other(i)));
        m.set(0, Some(sub("TX 1", &name)));
        let r = requests(&m.tick(u64::from(i) * S, &NONE, &net));
        firsts.push(r[0].2.fpp);
        m.answered(r[0].0, Answer::Refused(0x0302), u64::from(i) * S);
    }
    assert!(firsts[..64].iter().all(|&f| f == 16), "{firsts:?}");
    // The 65th asks its record's 4; that refusal frees no other's place.
    assert_eq!(firsts[64..], [4, 4], "{firsts:?}");
}

#[test]
fn a_step_kept_from_a_low_latency_is_not_passed_for_good() {
    // Takes 8 only: 4 is too small for it (0x0314), 16 refused otherwise.
    let answer = |_: usize, fpp: u16| match fpp {
        8 => Answer::Granted([0, 0, 0, 9, 0, 9]),
        4 => Answer::Refused(0x0314),
        _ => Answer::Refused(0x0302),
    };
    let (mut m, net) = receiver(MS, None);
    let low = asked(&mut m, &net, 12, answer);
    assert_eq!(&fpps(&low)[..2], [4, 8], "{low:?}");
    // The device's latency is raised: 16 is tried once, then 8 again.
    m.set_latency(9 * MS);
    let mut high = Vec::new();
    for tick in 0..=600 {
        let t = 100 * S + tick * 100 * MS;
        for (flow, _, req) in requests(&m.tick(t, &NONE, &net)) {
            m.answered(flow, answer(0, req.fpp), t);
            high.push(req.fpp);
        }
    }
    assert_eq!(&high[..2], [16, 8], "{high:?}");
    assert!(high[2..].iter().all(|&f| f == 8), "{high:?}");
}
