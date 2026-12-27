// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The losses per RX flow (dstack #710): the body's codec read back with
//! the independent walker (`tests/it/conformance/flow_losses.rs`), the
//! request's opcode, the reply's bound, the server, the relay and the
//! client. What the counts are taken from: `daemon/media/tests.rs`.

use super::*;

use crate::info::flow_losses::{
    ENTRY_LEN, FlowLoss, FlowLosses, FlowLossesError, FlowState, HEAD_LEN, REPLY_OPCODE, body_of,
    parse,
};
use crate::media::rx::MAX_FLOWS;

#[path = "../../../tests/it/conformance/flow_losses.rs"]
mod walk;

const REQUEST: [u8; 8] = [0x07, 0x31, 0xd5, 0xbd, 0, 0, 0, 0];

/// Eight bytes from `first` up.
fn word(first: u8) -> u64 {
    u64::from_be_bytes(std::array::from_fn(|i| first + i as u8))
}

/// A flow whose every field differs from every other in every byte.
fn flow(slot: u8, state: FlowState) -> FlowLoss {
    FlowLoss {
        slot,
        state,
        loss_asks: 0x5152,
        transmitter: SocketAddrV4::new(Ipv4Addr::new(0x61, 0x62, 0x63, 0x64), 0x4142),
        number: 0x7172_7374,
        began_s: 0x8182_8384,
        packets: word(0x91 + slot),
        gaps: word(0xa1 + slot),
        lost_frames: word(0xb1 + slot),
        fpp: 0x3132,
    }
}

fn distinct() -> FlowLosses {
    FlowLosses {
        sequence: 0xc1c2_c3c4,
        run_start_unix_ms: word(0x11),
        read_unix_ms: word(0x21),
        flows: vec![
            flow(3, FlowState::Unicast),
            flow(4, FlowState::Multicast),
            flow(32, FlowState::Asked),
        ],
    }
}

fn keyed(f: &FlowLoss) -> walk::Fields {
    vec![
        ("slot", u64::from(f.slot)),
        (
            "state",
            match f.state {
                FlowState::Asked => 0,
                FlowState::Unicast => 1,
                FlowState::Multicast => 2,
            },
        ),
        ("loss_asks", u64::from(f.loss_asks)),
        ("transmitter", u64::from(u32::from(*f.transmitter.ip()))),
        ("number", u64::from(f.number)),
        ("began_s", u64::from(f.began_s)),
        ("packets", f.packets),
        ("gaps", f.gaps),
        ("lost_frames", f.lost_frames),
        ("fpp", u64::from(f.fpp)),
        ("transmitter_port", u64::from(f.transmitter.port())),
    ]
}

/// The walked reply is `f`.
fn same(r: &walk::Reply, f: &FlowLosses) {
    let head = vec![
        ("version", 1),
        ("count", f.flows.len() as u64),
        ("sequence", u64::from(f.sequence)),
        ("run_start_unix_ms", f.run_start_unix_ms),
        ("read_unix_ms", f.read_unix_ms),
    ];
    assert_eq!(r.head, head);
    assert_eq!(r.flows, f.flows.iter().map(keyed).collect::<Vec<_>>());
}

fn datagram(body: &[u8]) -> Vec<u8> {
    let mut d = header(0xffff, 32 + body.len(), 9, REPLY_OPCODE);
    d.extend_from_slice(body);
    d
}

#[test]
fn each_field_sits_at_its_key_and_reads_back() {
    let full = FlowLosses {
        flows: (1..=32).map(|s| flow(s, FlowState::Unicast)).collect(),
        ..distinct()
    };
    for f in [distinct(), FlowLosses::default(), full] {
        let body = body_of(&f);
        same(&walk::reply(&datagram(&body)).expect("walked"), &f);
        assert_eq!(parse(&body), Ok(f));
    }
}

/// Past every slot nothing is written: the reply stays one datagram.
#[test]
fn no_more_flows_than_slots() {
    let f = FlowLosses {
        flows: vec![flow(1, FlowState::Unicast); MAX_FLOWS + 1],
        ..distinct()
    };
    assert_eq!(parse(&body_of(&f)).unwrap().flows.len(), MAX_FLOWS);
}

#[test]
fn another_version_length_count_or_state_is_refused() {
    let body = body_of(&distinct());
    for n in [0, 1, 2, HEAD_LEN - 1, HEAD_LEN, body.len() - 1] {
        assert_eq!(parse(&body[..n]), Err(FlowLossesError::Length(n)));
    }
    let mut second = body.clone();
    second[1] = 2;
    assert_eq!(parse(&second), Err(FlowLossesError::Version(2)));
    let mut state = body;
    state[HEAD_LEN + ENTRY_LEN + 1] = 3;
    assert_eq!(parse(&state), Err(FlowLossesError::State(3)));
    // More flows than a device has slots, at the right length for them.
    let mut many = vec![0u8; HEAD_LEN + (MAX_FLOWS + 1) * ENTRY_LEN];
    many[1] = 1;
    many[3] = MAX_FLOWS as u8 + 1;
    assert_eq!(parse(&many), Err(FlowLossesError::Length(many.len())));
}

#[test]
fn the_request_is_known_by_its_opcode_whatever_its_second_byte() {
    for second in [0x00, 0x31, 0x2a, 0xff] {
        let mut op = REQUEST;
        op[1] = second;
        assert_eq!(parse_request(&asking(op)).unwrap().kind, Kind::FlowLosses);
        assert!(!never_answered(&asking(op)));
    }
    for (at, v) in [(0, 8), (2, 0xd4), (3, 0xbc), (3, 0xbb), (4, 1), (7, 1)] {
        let mut op = REQUEST;
        op[at] = v;
        assert_ne!(parse_request(&asking(op)).unwrap().kind, Kind::FlowLosses);
    }
}

/// Only this request reads the counts, and only within its own bound; each
/// reply has the next sequence.
#[test]
fn ten_replies_a_second_each_with_the_next_sequence() {
    let mut mc = InfoBuilder::new(identity());
    let mut limit = Limit::default();
    let now = Instant::now();
    assert_eq!(mc.answer(&asking(REQUEST)), None);
    for _ in 0..20 {
        assert_eq!(mc.answer_within(&mut limit, now, &asking(REQUEST)), None);
    }
    for d in [captured(), asking([0x07, 0x31, 0xd5, 0xbb, 0, 0, 0, 0])] {
        let never = || panic!("read for another request");
        assert_eq!(mc.flow_losses_within(&mut limit, now, &d, never), None);
    }
    let mut reads = 0;
    let mut sequences = Vec::new();
    for _ in 0..13 {
        let reply = mc.flow_losses_within(&mut limit, now, &asking(REQUEST), || {
            reads += 1;
            Some(distinct())
        });
        if let Some(p) = reply {
            let r = walk::reply(&p).expect("walked");
            assert_eq!(r.device_id, identity().device_id);
            sequences.push(walk::get(&r.head, "sequence"));
        }
    }
    assert_eq!(reads, 10, "none read past the bound");
    assert_eq!(sequences, (1..=10).collect::<Vec<u64>>());
    let report = limit.flush(now + limit::REPORT_EVERY).expect("counted");
    assert_eq!(report.to_string(), "0xd5bd losses per flow 3");
}

/// A member's reply passes the manager only whole.
#[test]
fn only_a_whole_reply_is_one() {
    let reply = datagram(&body_of(&distinct()));
    assert!(share::is_flow_losses_reply(&reply) && share::is_direct_reply(&reply));
    assert!(!share::is_loss_reply(&reply));
    for n in [reply.len() - 1, 32, 31, 0] {
        assert!(!share::is_direct_reply(&reply[..n]), "{n}");
    }
    for at in [0, 1, 2, 3, 24, 25, 26, 27, 28, 31, 33, 35] {
        let mut other = reply.clone();
        other[at] ^= 1;
        assert!(!share::is_flow_losses_reply(&other), "byte {at}");
    }
    let mut state = reply;
    state[32 + HEAD_LEN + 1] = 9;
    assert!(!share::is_direct_reply(&state));
}

/// A beat with losses per flow (and nothing else).
struct Losing;

impl Beat for Losing {
    fn records(&self) -> Option<Records> {
        None
    }

    fn flow_losses(&self) -> Option<FlowLosses> {
        Some(distinct())
    }
}

/// The client asks a server on a 8700 of its own address (127.0.39.40):
/// the asker alone gets the reply; another device's id gives a timeout.
#[tokio::test]
async fn the_client_reads_a_device_s_losses_per_flow() {
    let ip = Ipv4Addr::new(127, 0, 39, 40);
    let (_, info_rx, beat_rx, to, _) = loopback(NEVER).await;
    let sock = UdpSocket::bind((ip, REQUEST_PORT)).await.unwrap();
    let task = tokio::spawn(serve_info(
        sock,
        InfoBuilder::new(identity()),
        to,
        Arc::new(Losing),
        Arc::new(Changes::default()),
        Arc::new(Requests::default()),
    ));
    recv(&info_rx).await;
    recv(&info_rx).await;
    recv(&beat_rx).await;
    let id = identity().device_id;
    let (read, other) = tokio::task::spawn_blocking(move || {
        let s = client::unicast_socket(Ipv4Addr::LOCALHOST).unwrap();
        let read = client::flow_losses(&s, ip, Some(id), BOUND);
        let other = client::flow_losses(&s, ip, Some([7; 8]), Duration::from_millis(300));
        (read, other)
    })
    .await
    .unwrap();
    let f = read.expect("the losses");
    assert!(f.sequence >= 1);
    assert_eq!(f.flows, distinct().flows);
    let ask = client::Ask::FlowLosses;
    assert_eq!(other, Err(client::InfoError::Timeout { ask }));
    let mut group = [0u8; 64];
    let to_group =
        tokio::time::timeout(Duration::from_millis(200), info_rx.recv_from(&mut group)).await;
    assert!(to_group.is_err(), "the info group heard nothing");
    task.abort();
}
