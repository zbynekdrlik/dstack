// SPDX-License-Identifier: MIT OR Apache-2.0
//! dstack #670 (iemmixer#175): a device that needs 4 frames a packet from
//! one transmitter asks another, with more playout, for 8.

use super::*;

/// RX 1 on "stage", RX 2 on "Card", both read through ARC at the device's
/// `arc_rx_fpp` 4.
fn receiver(card: Advertised, arc_rx_fpp: Option<u16>) -> (Manager, Fake) {
    let net = Fake::default();
    let arc = Advertised {
        fpp_min: 4,
        fpp_max: 4,
        ..adv(PEER_IP, 1)
    };
    net.add("stage", "TX 1", arc);
    net.add("Card", "TX 1", card);
    let mut cfg = cfg();
    cfg.arc_rx_fpp = arc_rx_fpp;
    cfg.rx_fpp_override.insert("cARD".to_string(), 8);
    let mut m = Manager::new(&cfg, "test-device", OUR_IP, ports());
    m.set(0, Some(sub("TX 1", "stage")));
    m.set(1, Some(sub("TX 1", "Card")));
    (m, net)
}

fn card(fpp_min: u16, fpp_max: u16) -> Advertised {
    Advertised {
        fpp_min,
        fpp_max,
        ..adv(Ipv4Addr::new(192, 0, 2, 77), 1)
    }
}

/// The fpps asked of (stage, card) in `seconds`, `answer` for the card's.
fn asked(m: &mut Manager, net: &Fake, answer: impl Fn(u16) -> Answer) -> (Vec<u16>, Vec<u16>) {
    let mut out = (vec![], vec![]);
    for tick in 0..=100 {
        let t = tick * 100 * MS;
        for (flow, to, req) in requests(&m.tick(t, &NONE, net)) {
            if to == card(4, 4).control {
                out.1.push(req.fpp);
                m.answered(flow, answer(req.fpp), t);
            } else {
                out.0.push(req.fpp);
                m.answered(flow, Answer::Granted([0, 0, 0, 9, 0, 9]), t);
            }
        }
    }
    out
}

#[test]
fn only_the_named_transmitter_is_asked_for_its_value() {
    // Above the record, below it, and inside it; also where #656 would
    // ask for 16.
    for record in [card(4, 4), card(16, 16), card(2, 32)] {
        for arc in [Some(4), None] {
            let (mut m, net) = receiver(record, arc);
            let got = asked(&mut m, &net, |_| Answer::Granted([0, 0, 0, 8, 0, 8]));
            assert_eq!((got.0[0], got.1[0]), (4, 8), "{record:?} {arc:?}");
        }
    }
}

#[test]
fn a_transmitter_that_refuses_it_is_asked_for_its_record_s() {
    // Past the record's most, under its least, and inside its range.
    for (record, own) in [(card(2, 4), 4), (card(16, 16), 16), (card(2, 32), 32)] {
        for code in [0x0302, 0x0314] {
            let (mut m, net) = receiver(record, Some(4));
            let got = asked(&mut m, &net, |fpp| {
                if fpp == 8 {
                    Answer::Refused(code)
                } else {
                    Answer::Granted([0, 0, 0, 8, 0, 8])
                }
            });
            assert_eq!(got.1[0], 8);
            let after = &got.1[1..];
            assert!(
                !after.is_empty() && after.iter().all(|&f| f == own),
                "{got:?}"
            );
        }
    }
}

/// The channel is on the transmitter's 32-frame multicast flow (#297): a
/// refused override asks for the record's size once, then stays there.
#[test]
fn on_a_multicast_flow_a_refused_value_is_followed_by_the_record_s() {
    let net = Shared::default();
    net.records.add(
        "peer-device",
        "TX 1",
        Advertised {
            fpp_min: 4,
            fpp_max: 4,
            ..adv(PEER_IP, 1)
        },
    );
    net.set("peer-device", mics());
    for (arc, want) in [(Some(4), vec![8, 4]), (None, vec![])] {
        let mut cfg = cfg();
        cfg.arc_rx_fpp = arc;
        cfg.rx_fpp_override.insert("peer-device".to_string(), 8);
        let mut m = Manager::new(&cfg, "test-device", OUR_IP, ports());
        m.set(0, Some(sub("TX 1", "peer-device")));
        let mut fpps = vec![];
        let mut heard = NONE;
        for t in 0..60 {
            for (flow, _, req) in requests(&m.tick(t * S, &heard, &net)) {
                fpps.push(req.fpp);
                m.answered(flow, Answer::Refused(0x0302), t * S);
            }
            heard[0] += 1;
        }
        // Without `arc_rx_fpp` the key opts in to no unicast flow.
        assert_eq!(fpps, want);
        assert_eq!(m.status(0), Some(SubStatus::ReceivingMulticast));
    }
}
