// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack's loss-figures read (dstack #673): the body's codec, the
//! request's opcode, the reply's bound and sequence, and the server
//! answering the asker alone (a member's reply through its manager), each
//! reply read back with the independent walker
//! (`tests/it/conformance/loss_figures.rs`), never only with our parser.
//! What the counts are summed from: `media/rx/tests.rs`,
//! `media/tx/tests.rs`.

use super::*;

use crate::info::loss_figures::{
    AppLosses, EngineLosses, FIGURES_LEN, LossFigures, LossFiguresError, REPLY_OPCODE, RxLosses,
    TxLosses, figures_body, parse_figures,
};

#[path = "../../../tests/it/conformance/loss_figures.rs"]
mod walk;

const REQUEST: [u8; 8] = [0x07, 0x31, 0xd5, 0xbb, 0, 0, 0, 0];

/// Eight bytes from `first` up: no two fields' words alike in any byte.
fn word(first: u8) -> u64 {
    u64::from_be_bytes(std::array::from_fn(|i| first + i as u8))
}

/// Figures whose every field differs from every other in every byte, so a
/// field written at another's offset shows.
fn distinct() -> LossFigures {
    LossFigures {
        sequence: 0xc1c2_c3c4,
        run_start_unix_ms: word(1),
        read_unix_ms: word(9),
        rx: RxLosses {
            packets: word(17),
            gaps: word(25),
            lost_frames: word(33),
            last_lost_unix_ms: Some(word(41)),
            unicast_drops: Some(word(49)),
            late_packets: word(57),
        },
        tx: TxLosses {
            packets: word(65),
            restarts: word(73),
            send_errors: word(81),
            silent_samples: word(89),
        },
        engine: Some(EngineLosses {
            missed: word(97),
            restarts: word(105),
        }),
        app: Some(AppLosses {
            missed: word(113),
            late: word(121),
            startup_missed: word(129),
        }),
    }
}

/// `f`'s fields by the walker's keys and in its order.
fn keyed(f: &LossFigures) -> Vec<(&'static str, u64)> {
    let e = f.engine.unwrap_or_default();
    let a = f.app.unwrap_or_default();
    vec![
        ("version", 1),
        ("engine", u64::from(f.engine.is_some())),
        ("app", u64::from(f.app.is_some())),
        ("sequence", u64::from(f.sequence)),
        ("run_start_unix_ms", f.run_start_unix_ms),
        ("read_unix_ms", f.read_unix_ms),
        ("rx_packets", f.rx.packets),
        ("rx_gaps", f.rx.gaps),
        ("rx_lost_frames", f.rx.lost_frames),
        ("rx_last_lost_unix_ms", f.rx.last_lost_unix_ms.unwrap_or(0)),
        ("rx_unicast_drops", f.rx.unicast_drops.unwrap_or(u64::MAX)),
        ("rx_late_packets", f.rx.late_packets),
        ("tx_packets", f.tx.packets),
        ("tx_restarts", f.tx.restarts),
        ("tx_send_errors", f.tx.send_errors),
        ("tx_silent_samples", f.tx.silent_samples),
        ("engine_missed", e.missed),
        ("engine_restarts", e.restarts),
        ("app_missed", a.missed),
        ("app_late", a.late),
        ("app_startup_missed", a.startup_missed),
    ]
}

/// A reply datagram for `body` as a device sends it.
fn datagram(body: &[u8]) -> Vec<u8> {
    let mut d = header(0xffff, 32 + body.len(), 9, REPLY_OPCODE);
    d.extend_from_slice(body);
    d
}

/// Every field at the table's place, read back by our reader; each part
/// absent alone, and a value not known.
#[test]
fn each_field_sits_at_its_key_and_reads_back() {
    let full = distinct();
    let unknown = LossFigures {
        rx: RxLosses {
            last_lost_unix_ms: None,
            unicast_drops: None,
            ..full.rx
        },
        ..full
    };
    let shapes = [
        full,
        unknown,
        LossFigures {
            engine: None,
            ..full
        },
        LossFigures { app: None, ..full },
        LossFigures::default(),
    ];
    for f in shapes {
        let body = figures_body(&f);
        let walked = walk::reply(&datagram(&body)).expect("walked");
        assert_eq!(walked.fields, keyed(&f));
        assert_eq!(parse_figures(&body), Ok(f));
    }
}

#[test]
fn another_version_length_or_flag_is_refused() {
    let body = figures_body(&distinct());
    for n in [0, 1, 2, FIGURES_LEN - 1] {
        assert_eq!(parse_figures(&body[..n]), Err(LossFiguresError::Length(n)));
    }
    let mut longer = body.to_vec();
    longer.push(0);
    assert_eq!(
        parse_figures(&longer),
        Err(LossFiguresError::Length(FIGURES_LEN + 1))
    );
    let mut second = body;
    second[1] = 2;
    assert_eq!(parse_figures(&second), Err(LossFiguresError::Version(2)));
    for at in [2, 3] {
        let mut other = body;
        other[at] = 2;
        assert_eq!(
            parse_figures(&other),
            Err(LossFiguresError::Flag { at, byte: 2 })
        );
    }
}

#[test]
fn the_request_is_known_by_its_opcode_whatever_its_second_byte() {
    for second in [0x00, 0x31, 0x2a, 0xff] {
        let mut op = REQUEST;
        op[1] = second;
        assert_eq!(parse_request(&asking(op)).unwrap().kind, Kind::LossFigures);
        assert!(!never_answered(&asking(op)));
    }
    for (at, v) in [
        (0, 0x08),
        (2, 0xd4),
        (2, 0x00),
        (3, 0xba),
        (3, 0xb9),
        (3, 0xb3),
    ] {
        let mut op = REQUEST;
        op[at] = v;
        assert_ne!(
            parse_request(&asking(op)).unwrap().kind,
            Kind::LossFigures,
            "{at} {v:#x}"
        );
    }
    for at in 4..8 {
        let mut op = REQUEST;
        op[at] = 1;
        assert_eq!(
            parse_request(&asking(op)).unwrap().kind,
            Kind::Unknown,
            "{at}"
        );
    }
}

/// Only this request reads the figures and only within its own bound; each
/// reply has the next sequence, which wraps.
#[test]
fn ten_replies_a_second_each_with_the_next_sequence() {
    let mut mc = InfoBuilder::new(identity());
    let mut limit = Limit::default();
    let now = Instant::now();
    assert_eq!(mc.answer(&asking(REQUEST)), None);
    for _ in 0..20 {
        assert_eq!(mc.answer_within(&mut limit, now, &asking(REQUEST)), None);
    }
    for d in [captured(), asking([0x07, 0x31, 0xd5, 0xb3, 0, 0, 0, 0])] {
        let never = || panic!("figures read for another request");
        assert_eq!(mc.loss_within(&mut limit, now, &d, never), None);
    }
    assert_eq!(
        mc.loss_within(&mut Limit::default(), now, &asking(REQUEST), || None),
        None
    );
    mc.loss_replies = u32::MAX - 1;
    let mut reads = 0;
    let mut sequences = Vec::new();
    for _ in 0..13 {
        let reply = mc.loss_within(&mut limit, now, &asking(REQUEST), || {
            reads += 1;
            Some(distinct())
        });
        if let Some(p) = reply {
            let walked = walk::reply(&p).expect("walked");
            assert_eq!(walked.device_id, identity().device_id);
            sequences.push(walked.get("sequence"));
        }
    }
    assert_eq!(reads, 10, "none read past the bound");
    let mut want = vec![u64::from(u32::MAX)];
    want.extend(0..9);
    assert_eq!(sequences, want);
    let boards = (0..10)
        .filter(|_| mc.answer_within(&mut limit, now, &captured()).is_some())
        .count();
    assert_eq!(boards, 10, "the other kinds keep their own bound");
    let report = limit
        .flush(now + limit::REPORT_EVERY)
        .expect("drops counted");
    assert_eq!(report.to_string(), "0xd5bb loss figures 3");
}

/// A member's reply passes the manager only whole.
#[test]
fn only_a_whole_loss_reply_is_one() {
    let reply = datagram(&figures_body(&distinct()));
    assert!(share::is_loss_reply(&reply) && share::is_direct_reply(&reply));
    assert!(!share::is_clock_reply(&reply) && !share::is_bridge_reply(&reply));
    for n in [32 + FIGURES_LEN - 1, 32, 31, 0] {
        assert!(!share::is_direct_reply(&reply[..n]), "{n}");
    }
    // The start code, the length field, the opcode, the version, a flag.
    for at in [0, 1, 2, 3, 24, 25, 26, 27, 28, 29, 30, 31, 33] {
        let mut other = reply.clone();
        other[at] ^= 1;
        assert!(!share::is_loss_reply(&other), "byte {at}");
    }
    let mut flag = reply.clone();
    flag[34] = 2;
    assert!(!share::is_direct_reply(&flag));
}

/// A beat with loss figures (and nothing else).
struct Losing(LossFigures);

impl Beat for Losing {
    fn records(&self) -> Option<Records> {
        None
    }

    fn loss_figures(&self) -> Option<LossFigures> {
        Some(self.0)
    }
}

/// A beat with none.
struct NoLosses;

impl Beat for NoLosses {
    fn records(&self) -> Option<Records> {
        None
    }
}

#[tokio::test]
async fn the_server_answers_loss_figures_to_the_asker_alone() {
    let (at, info_rx, beat_rx, to, sock) = loopback(NEVER).await;
    let task = tokio::spawn(serve_info(
        sock,
        InfoBuilder::new(identity()),
        to,
        Arc::new(Losing(distinct())),
        Arc::new(Changes::default()),
        Arc::new(Requests::default()),
    ));
    recv(&info_rx).await;
    recv(&info_rx).await;
    recv(&beat_rx).await;
    let asker = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    asker.send_to(&asking(REQUEST), at).await.unwrap();
    let mut buf = [0u8; 2048];
    let (n, from) = tokio::time::timeout(BOUND, asker.recv_from(&mut buf))
        .await
        .expect("the reply to the asker")
        .unwrap();
    assert_eq!(from, at, "from the info port");
    let walked = walk::reply(&buf[..n]).expect("walked");
    let want = LossFigures {
        sequence: 1,
        ..distinct()
    };
    assert_eq!(walked.fields, keyed(&want));
    let mut group = [0u8; 64];
    let to_group =
        tokio::time::timeout(Duration::from_millis(200), info_rx.recv_from(&mut group)).await;
    assert!(to_group.is_err(), "the info group heard nothing");
    task.abort();
}

/// Several devices on one PC: the request reaches a member with its
/// sender, and the member's reply goes back to that sender through the
/// manager (which counts none here), with the member's id.
#[tokio::test]
async fn a_member_s_loss_figures_go_to_the_asker_through_the_manager() {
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
        Arc::new(NoLosses),
        Arc::new(Changes::default()),
        Arc::new(Requests::default()),
    ));
    recv(&info_rx).await;
    recv(&info_rx).await;
    recv(&beat_rx).await;
    let member_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let member_at = member_sock.local_addr().unwrap();
    let member = tokio::spawn(serve_member(
        member_sock,
        manager_at,
        v4(at),
        InfoBuilder::new(b.clone()),
        to,
        Arc::new(Losing(distinct())),
        Arc::new(Changes::default()),
        Arc::new(Requests::default()),
    ));
    recv(&info_rx).await;
    recv(&info_rx).await;
    recv(&beat_rx).await;
    let asker = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    asker.send_to(&asking(REQUEST), at).await.unwrap();
    let mut buf = [0u8; 2048];
    let (n, from) = tokio::time::timeout(BOUND, asker.recv_from(&mut buf))
        .await
        .expect("the member's reply")
        .unwrap();
    assert_eq!(from, at, "sent from the address's info port");
    let walked = walk::reply(&buf[..n]).expect("walked");
    assert_eq!(walked.device_id, b.device_id);
    assert_eq!(
        walked.fields,
        keyed(&LossFigures {
            sequence: 1,
            ..distinct()
        })
    );
    let again = tokio::time::timeout(Duration::from_millis(200), asker.recv_from(&mut buf)).await;
    assert!(again.is_err(), "one reply");
    // A forged request to the member from a stranger is never answered.
    let stranger = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let ask = share::Msg::Ask(v4(asker.local_addr().unwrap()), asking(REQUEST)).encode();
    stranger.send_to(&ask, member_at).await.unwrap();
    let got = tokio::time::timeout(Duration::from_millis(200), asker.recv_from(&mut buf)).await;
    assert!(got.is_err(), "a member answers its manager's relays only");
    member.abort();
    manager.abort();
}

#[test]
fn the_manager_relays_a_loss_request_with_its_sender() {
    let asker: SocketAddr = "127.0.0.9:4321".parse().unwrap();
    assert_eq!(
        server::relay_of(&asking(REQUEST), asker),
        share::Msg::Ask(v4(asker), asking(REQUEST))
    );
}

/// The client asks a server on a 8700 of its own address (127.0.39.3) and
/// reads the figures; another device's id gives a timeout.
#[tokio::test]
async fn the_client_reads_a_device_s_loss_figures() {
    let ip = Ipv4Addr::new(127, 0, 39, 3);
    let (_, info_rx, beat_rx, to, _) = loopback(NEVER).await;
    let sock = UdpSocket::bind((ip, REQUEST_PORT)).await.unwrap();
    let task = tokio::spawn(serve_info(
        sock,
        InfoBuilder::new(identity()),
        to,
        Arc::new(Losing(distinct())),
        Arc::new(Changes::default()),
        Arc::new(Requests::default()),
    ));
    recv(&info_rx).await;
    recv(&info_rx).await;
    recv(&beat_rx).await;
    let id = identity().device_id;
    let got = tokio::task::spawn_blocking(move || {
        let s = client::unicast_socket(Ipv4Addr::LOCALHOST).unwrap();
        let read = client::loss_figures(&s, ip, Some(id), BOUND);
        let other = client::loss_figures(&s, ip, Some([7; 8]), Duration::from_millis(300));
        (read, other)
    })
    .await
    .unwrap();
    let f = got.0.expect("the figures");
    assert_eq!(
        f,
        LossFigures {
            sequence: f.sequence,
            ..distinct()
        }
    );
    assert!(f.sequence >= 1);
    assert_eq!(
        got.1,
        Err(client::InfoError::Timeout {
            ask: client::Ask::LossFigures
        }),
        "another device's id"
    );
    task.abort();
}
