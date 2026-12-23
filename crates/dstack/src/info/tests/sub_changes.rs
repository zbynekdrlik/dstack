// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack's subscription-changes read (dstack #533): the body's codec,
//! the request's opcode, `after` and `tag`, the reply's bound and sequence, the
//! share messages, the server answering the asker alone (a member's reply
//! through its manager), and the client reading page after page. Each
//! reply is read back with the independent walker
//! (`tests/it/conformance/sub_changes.rs`), never only with our parser.

use super::*;

use crate::arc::who::{Record, SubChange};
use crate::device::Subscription;
use crate::info::sub_changes::{
    CHANGE_LEN, Change, HEAD_LEN, MAX_BODY, MAX_NAME, Name, PAGE, Page, REPLY_OPCODE, Source,
    SubChangesError, after_of, is_request, page_body, parse_page, tag_of,
};

#[path = "../../../tests/it/conformance/sub_changes.rs"]
mod walk;

const REQUEST: [u8; 8] = [0x07, 0x31, 0xd5, 0xb5, 0, 0, 0, 0];

/// A request asking after the serial `after`, with no tag.
fn after(after: u32) -> Vec<u8> {
    let mut d = asking(REQUEST);
    d.extend_from_slice(&after.to_be_bytes());
    d
}

/// A request asking after the serial `after`, tagged `tag`.
fn tagged(after_serial: u32, tag: u32) -> Vec<u8> {
    let mut d = after(after_serial);
    d.extend_from_slice(&tag.to_be_bytes());
    d
}

/// The start of the tests' records.
const STARTED: u64 = 0x0123_4567_89ab;

/// A change whose every multi-byte field differs from every other in
/// every byte (odd bytes, no two fields alike), so a field written at
/// another's offset shows.
fn distinct(serial: u32) -> Change {
    Change {
        serial,
        time_unix_ms: 0x1113_1517_191b_1d1f,
        peer: SocketAddrV4::new(Ipv4Addr::new(0x21, 0x23, 0x25, 0x27), 0x292b),
        op: 0x2d2f,
        rx_channel: 0x3133,
        from: Some(Source::new("from-ch", "from-dev")),
        to: Some(Source::new("to-channel", "to-device-x")),
    }
}

fn distinct_page(changes: Vec<Change>) -> Page {
    Page {
        sequence: 0x0305_0709,
        tag: 0x7173_7577,
        after: 0x4143_4547,
        newest: 0x0b0d_0f01,
        oldest: 0x5153_5557,
        started_unix_ms: 0x8183_8587_898b_8d8f,
        changes,
    }
}

/// A packet holding `p`'s body, as the device sends it.
fn packet(p: &Page) -> Vec<u8> {
    let body = page_body(p);
    let mut d = header(START_INFO, 32 + body.len(), 1, REPLY_OPCODE);
    d.extend_from_slice(&body);
    d
}

/// `c` as the walker keys it.
fn keyed(c: &Change) -> walk::Walked {
    let name = |s: Option<Source>, f: fn(&Source) -> &Name| {
        s.as_ref()
            .map_or(String::new(), |s| f(s).as_str().to_string())
    };
    walk::Walked {
        fields: vec![
            ("serial", u64::from(c.serial)),
            ("time_unix_ms", c.time_unix_ms),
            ("peer_ip", u64::from(u32::from(*c.peer.ip()))),
            ("peer_port", u64::from(c.peer.port())),
            ("op", u64::from(c.op)),
            ("rx_channel", u64::from(c.rx_channel)),
            ("from", u64::from(c.from.is_some())),
            ("to", u64::from(c.to.is_some())),
        ],
        names: vec![
            ("from_tx_channel", name(c.from, |s| &s.tx_channel)),
            ("from_tx_device", name(c.from, |s| &s.tx_device)),
            ("to_tx_channel", name(c.to, |s| &s.tx_channel)),
            ("to_tx_device", name(c.to, |s| &s.tx_device)),
        ],
    }
}

fn head_keyed(p: &Page) -> Vec<(&'static str, u64)> {
    vec![
        ("version", 1),
        ("count", p.changes.len() as u64),
        ("sequence", u64::from(p.sequence)),
        ("tag", u64::from(p.tag)),
        ("after", u64::from(p.after)),
        ("newest", u64::from(p.newest)),
        ("oldest", u64::from(p.oldest)),
        ("started_unix_ms", p.started_unix_ms),
    ]
}

/// Every count from 0 to a full page, odd ones too, walks as written and
/// reads back the same.
#[test]
fn a_page_of_every_count_walks_and_reads_back() {
    for n in 0..=PAGE {
        let mut changes: Vec<Change> = (0..n as u32).map(|k| distinct(0x6163_6567 + k)).collect();
        if n > 1 {
            changes[1].from = None;
            changes[n - 1].to = None;
        }
        let p = distinct_page(changes);
        let w = walk::reply(&packet(&p)).unwrap_or_else(|e| panic!("{n}: {e}"));
        assert_eq!(w.head, head_keyed(&p), "{n}");
        let want: Vec<walk::Walked> = p.changes.iter().map(keyed).collect();
        assert_eq!(w.changes, want, "{n}");
        assert_eq!(page_body(&p).len(), HEAD_LEN + n * CHANGE_LEN);
        assert_eq!(parse_page(&page_body(&p)), Ok(p), "{n}");
    }
}

/// Past a page, the writer writes the first [`PAGE`] changes only.
#[test]
fn the_writer_writes_one_page_at_most() {
    let p = distinct_page((0..PAGE as u32 + 3).map(distinct).collect());
    let body = page_body(&p);
    assert_eq!(body.len(), MAX_BODY);
    let read = parse_page(&body).unwrap();
    assert_eq!(read.changes, p.changes[..PAGE]);
}

/// A name of 31 bytes fills its room; a longer one is cut at a char
/// boundary.
#[test]
fn a_name_holds_dante_s_31_bytes() {
    let full = "n".repeat(MAX_NAME);
    assert_eq!(Name::new(&full).as_str(), full);
    assert_eq!(Name::new(&format!("{full}x")).as_str(), full);
    let wide = format!("{}ž", "a".repeat(MAX_NAME - 1));
    assert_eq!(Name::new(&wide).as_str(), "a".repeat(MAX_NAME - 1));
    assert_eq!(Name::new("").as_str(), "");
    assert_eq!(
        format!("{} {:?}", Name::new("ab"), Name::new("ab")),
        "ab \"ab\""
    );
    let mut c = distinct(1);
    c.to = Some(Source::new(&full, "ž"));
    let p = distinct_page(vec![c]);
    let w = walk::reply(&packet(&p)).unwrap();
    assert_eq!(w.changes[0].name("to_tx_channel"), full);
    assert_eq!(w.changes[0].name("to_tx_device"), "ž");
    assert_eq!(parse_page(&page_body(&p)).unwrap().changes[0], c);
}

/// The reader refuses every body that is no version 1 page, and names
/// the byte.
#[test]
fn the_reader_refuses_what_no_version_writes() {
    let p = distinct_page(vec![distinct(1), distinct(2)]);
    let good = page_body(&p);
    let e1 = HEAD_LEN;
    let e2 = HEAD_LEN + CHANGE_LEN;
    let with = |at: usize, b: u8| {
        let mut d = good.clone();
        d[at] = b;
        d
    };
    assert_eq!(
        parse_page(&good[..HEAD_LEN - 1]),
        Err(SubChangesError::Length(HEAD_LEN - 1))
    );
    assert_eq!(parse_page(&with(1, 2)), Err(SubChangesError::Version(2)));
    assert_eq!(
        parse_page(&with(0, 1)),
        Err(SubChangesError::Version(0x0101))
    );
    // A count of 9 is no page whatever the length.
    let mut nine = good.clone();
    nine[3] = 9;
    nine.resize(HEAD_LEN + 9 * CHANGE_LEN, 0);
    assert_eq!(parse_page(&nine), Err(SubChangesError::Count(9)));
    assert_eq!(
        parse_page(&with(3, 1)),
        Err(SubChangesError::Length(good.len()))
    );
    let mut longer = good.clone();
    longer.push(0);
    assert_eq!(
        parse_page(&longer),
        Err(SubChangesError::Length(good.len() + 1))
    );
    assert_eq!(
        parse_page(&good[..good.len() - 1]),
        Err(SubChangesError::Length(good.len() - 1))
    );
    for (at, b, what) in [
        (e1 + 0x16, 2, "flag"),
        (e2 + 0x17, 2, "flag"),
        (e1 + 0x18, MAX_NAME as u8 + 1, "name length"),
        (e2 + 0x78, 0xff, "name length"),
    ] {
        assert_eq!(
            parse_page(&with(at, b)),
            Err(SubChangesError::Byte { at, byte: b, what }),
            "{at:#x}"
        );
    }
    // "from-dev" with its third byte no UTF-8.
    assert_eq!(
        parse_page(&with(e2 + 0x38 + 1 + 2, 0xff)),
        Err(SubChangesError::Byte {
            at: e2 + 0x38 + 3,
            byte: 0xff,
            what: "UTF-8 name"
        })
    );
    // An absent source's bytes are not read.
    let mut absent = good.clone();
    absent[e1 + 0x16] = 0;
    absent[e1 + 0x18] = 0xff;
    assert_eq!(parse_page(&absent).unwrap().changes[0].from, None);
    // A name of exactly its room reads.
    let mut full = distinct(3);
    full.from = Some(Source::new(&"f".repeat(MAX_NAME), "d"));
    assert!(parse_page(&page_body(&distinct_page(vec![full]))).is_ok());
}

/// The request's opcode (byte 1 anything), its `after` (0 when short), a
/// page body's lengths and the share guard's reply.
#[test]
fn the_request_and_the_reply_are_known_by_their_bytes() {
    for b1 in [0x00, 0x31, 0xff] {
        assert!(is_request(&[0x07, b1, 0xd5, 0xb5, 0, 0, 0, 0]));
    }
    for at in [0usize, 2, 3, 4, 7] {
        let mut o = REQUEST;
        o[at] ^= 1;
        assert!(!is_request(&o), "{at}");
    }
    assert_eq!(
        parse_request(&asking(REQUEST)).unwrap().kind,
        Kind::SubChanges
    );
    assert_eq!(after_of(&after(0x0102_0304)), 0x0102_0304);
    assert_eq!(after_of(&asking(REQUEST)), 0);
    assert_eq!(after_of(&after(7)[..35]), 0);
    let mut longer = after(9);
    longer.push(1);
    assert_eq!(after_of(&longer), 9);
    assert_eq!(tag_of(&tagged(1, 0x0506_0708)), 0x0506_0708);
    assert_eq!((tag_of(&after(1)), tag_of(&tagged(1, 9)[..39])), (0, 0));
    assert_eq!(after_of(&tagged(3, 9)), 3);
    let reply = packet(&distinct_page(vec![distinct(1)]));
    // Each check alone: the start code, the length field, a body that is
    // no page.
    for (at, b) in [(0, 0xfe), (3, 0), (32 + HEAD_LEN + 0x16, 2), (32 + 3, 2)] {
        let mut other = reply.clone();
        other[at] = b;
        assert!(!share::is_sub_changes_reply(&other), "byte {at}");
    }
    for n in 0..=PAGE as u32 {
        let full = packet(&distinct_page((0..n).map(distinct).collect()));
        assert!(share::is_sub_changes_reply(&full), "{n}");
    }
    // The relay's kind and address, which the page's size assert counts.
    let to = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 9);
    assert_eq!(
        share::Msg::SendTo(to, vec![1, 2]).encode().len(),
        share::ADDRESSED_LEN + 2
    );
    assert!(share::is_sub_changes_reply(&reply));
    assert!(share::is_direct_reply(&reply));
    assert!(!share::is_clock_reply(&reply) && !share::is_bridge_reply(&reply));
    assert!(share::is_sub_changes_reply(&packet(&Page::default())));
    for n in [reply.len() - 1, 32 + HEAD_LEN - 1, 31, 0] {
        assert!(!share::is_sub_changes_reply(&reply[..n]), "{n}");
    }
    for at in 24..32 {
        let mut other = reply.clone();
        other[at] ^= 1;
        assert!(!share::is_sub_changes_reply(&other), "opcode byte {at}");
    }
    assert!(!share::is_direct_reply(
        &InfoBuilder::new(identity()).board_info()
    ));
}

/// A record holding the changes of channels 1 to `n`, from the peer
/// 10.0.0.7:(1000 + k).
fn record(n: usize) -> Record {
    let r = Record::started_at(STARTED);
    for k in 1..=n {
        r.add(
            k as u64,
            std::net::SocketAddr::from(([10, 0, 0, 7], 1000 + k as u16)),
            0x3010,
            &SubChange {
                channel: k,
                from: None,
                to: Some(Subscription {
                    tx_channel: format!("T{k}"),
                    tx_device: "d".into(),
                }),
            },
        );
    }
    r
}

/// The group's path never answers it, another datagram never takes a
/// sequence, a device with no record answers nothing, and the bound holds
/// it to ten a second.
#[test]
fn only_the_unicast_path_answers_within_its_own_bound() {
    let mut mc = InfoBuilder::new(identity());
    let mut limit = Limit::default();
    let now = Instant::now();
    assert_eq!(mc.answer(&asking(REQUEST)), None);
    for _ in 0..20 {
        assert_eq!(mc.answer_within(&mut limit, now, &asking(REQUEST)), None);
    }
    let r = record(3);
    for d in [
        captured(),
        captured()[..31].to_vec(),
        asking([0x07, 0x31, 0xd5, 0xb3, 0, 0, 0, 0]),
    ] {
        assert_eq!(mc.sub_changes_within(&mut limit, now, &d, Some(&r)), None);
    }
    assert_eq!(
        mc.sub_changes_within(&mut limit, now, &asking(REQUEST), None),
        None
    );
    assert_eq!(mc.board_info()[4..6], [0, 1], "no sequence used");
    let replies: Vec<Vec<u8>> = (0..12)
        .filter_map(|k| mc.sub_changes_within(&mut limit, now, &tagged(1, 40 + k), Some(&r)))
        .collect();
    assert_eq!(replies.len(), 10, "the bound: ten a second");
    let report = limit
        .flush(now + limit::REPORT_EVERY)
        .expect("drops counted");
    assert_eq!(report.to_string(), "0xd5b5 subscription changes 2");
    for (k, p) in replies.iter().enumerate() {
        let w = walk::reply(p).unwrap();
        assert_eq!(w.get("sequence"), k as u64 + 1);
        assert_eq!(
            (
                w.get("tag"),
                w.get("after"),
                w.get("newest"),
                w.get("oldest")
            ),
            (40 + k as u64, 1, 3, 1)
        );
        assert_eq!(w.get("started_unix_ms"), STARTED);
        let serials: Vec<u64> = w.changes.iter().map(|c| c.get("serial")).collect();
        assert_eq!(serials, [2, 3]);
    }
    // A clock-figures request does not count against this bound.
    let mut limit = Limit::default();
    for _ in 0..10 {
        assert!(
            mc.clock_within(
                &mut limit,
                now,
                &asking([0x07, 0x31, 0xd5, 0xb3, 0, 0, 0, 0]),
                || { Some(ClockFigures::default()) }
            )
            .is_some()
        );
    }
    assert!(
        mc.sub_changes_within(&mut limit, now, &after(0), Some(&r))
            .is_some()
    );
}

/// A beat with a record of subscription changes.
struct Recorded(Arc<Record>);

impl Beat for Recorded {
    fn records(&self) -> Option<Records> {
        None
    }

    fn sub_changes(&self) -> Option<&Record> {
        Some(&self.0)
    }
}

#[test]
fn a_beat_keeps_no_record_by_default_and_the_running_device_s_its_own() {
    use crate::daemon::media::tests::{Unready, device_at, media_on};
    assert!(NoClock.sub_changes().is_none());
    let dir = tempfile::tempdir().unwrap();
    let media = media_on(&device_at(dir.path()), Arc::new(Unready));
    let beat = media.beat();
    assert!(std::ptr::eq(
        Beat::sub_changes(&beat).unwrap(),
        Arc::as_ptr(&media.who)
    ));
}

#[tokio::test]
async fn the_server_answers_the_changes_to_the_asker_alone() {
    let (at, info_rx, beat_rx, to, sock) = loopback(NEVER).await;
    let task = tokio::spawn(serve_info(
        sock,
        InfoBuilder::new(identity()),
        to,
        Arc::new(Recorded(Arc::new(record(10)))),
        Arc::new(Changes::default()),
        Arc::new(Requests::default()),
    ));
    recv(&info_rx).await;
    recv(&info_rx).await;
    recv(&beat_rx).await;
    let asker = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    asker.send_to(&after(1), at).await.unwrap();
    let mut buf = [0u8; 2048];
    let (n, from) = tokio::time::timeout(BOUND, asker.recv_from(&mut buf))
        .await
        .expect("the reply to the asker")
        .unwrap();
    assert_eq!(from, at, "from the info port");
    let w = walk::reply(&buf[..n]).expect("walked");
    assert_eq!(w.device_id, identity().device_id);
    assert_eq!(
        (
            w.get("sequence"),
            w.get("after"),
            w.get("newest"),
            w.get("count")
        ),
        (1, 1, 10, PAGE as u64)
    );
    let c = &w.changes[0];
    assert_eq!(
        (
            c.get("serial"),
            c.get("peer_port"),
            c.get("op"),
            c.get("rx_channel")
        ),
        (2, 1002, 0x3010, 2)
    );
    assert_eq!((c.get("from"), c.name("to_tx_channel")), (0, "T2"));
    let mut group = [0u8; 64];
    let to_group =
        tokio::time::timeout(Duration::from_millis(200), info_rx.recv_from(&mut group)).await;
    assert!(to_group.is_err(), "the info group heard nothing");
    task.abort();
}

/// Several devices on one PC: the request reaches a member with its
/// sender, and the member's page goes back to that sender through the
/// manager (which keeps no record here), with the member's id; a
/// stranger's forged relay to the member is never answered.
#[tokio::test]
async fn a_member_s_changes_go_to_the_asker_through_the_manager() {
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
    let member_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let member_at = member_sock.local_addr().unwrap();
    let member = tokio::spawn(serve_member(
        member_sock,
        manager_at,
        v4(at),
        InfoBuilder::new(b.clone()),
        to,
        Arc::new(Recorded(Arc::new(record(2)))),
        Arc::new(Changes::default()),
        Arc::new(Requests::default()),
    ));
    recv(&info_rx).await;
    recv(&info_rx).await;
    recv(&beat_rx).await;
    let asker = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    asker.send_to(&after(0), at).await.unwrap();
    let mut buf = [0u8; 2048];
    let (n, from) = tokio::time::timeout(BOUND, asker.recv_from(&mut buf))
        .await
        .expect("the member's reply")
        .unwrap();
    assert_eq!(from, at, "sent from the address's info port");
    let w = walk::reply(&buf[..n]).expect("walked");
    assert_eq!(w.device_id, b.device_id);
    assert_eq!((w.get("count"), w.get("newest")), (2, 2));
    let again = tokio::time::timeout(Duration::from_millis(200), asker.recv_from(&mut buf)).await;
    assert!(again.is_err(), "one reply");
    let stranger = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let ask = share::Msg::Ask(v4(asker.local_addr().unwrap()), after(0)).encode();
    stranger.send_to(&ask, member_at).await.unwrap();
    let got = tokio::time::timeout(Duration::from_millis(200), asker.recv_from(&mut buf)).await;
    assert!(got.is_err(), "a member answers its manager's relays only");
    member.abort();
    manager.abort();
}

/// The manager relays the request with its sender, hands a member's page
/// to that recent asker, and drops a cut one.
#[tokio::test]
async fn the_manager_sends_a_member_s_page_only_as_such() {
    let asker: SocketAddr = "127.0.0.9:4321".parse().unwrap();
    assert_eq!(
        server::relay_of(&after(5), asker),
        share::Msg::Ask(v4(asker), after(5))
    );
    let (at, info_rx, beat_rx, to, sock) = loopback(NEVER).await;
    let share = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let manager_at = share.local_addr().unwrap();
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
    let fake = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    fake.send_to(&share::Msg::Register([5; 8]).encode(), manager_at)
        .await
        .unwrap();
    let asker = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut buf = [0u8; 2048];
    loop {
        asker.send_to(&captured(), at).await.unwrap();
        let (n, _) = tokio::time::timeout(BOUND, fake.recv_from(&mut buf))
            .await
            .expect("the relay")
            .unwrap();
        if share::Msg::decode(&buf[..n]) == Some(share::Msg::Request(captured())) {
            break;
        }
    }
    asker.send_to(&after(0), at).await.unwrap();
    let (n, _) = tokio::time::timeout(BOUND, fake.recv_from(&mut buf))
        .await
        .expect("the relay")
        .unwrap();
    let me = v4(asker.local_addr().unwrap());
    assert_eq!(
        share::Msg::decode(&buf[..n]),
        Some(share::Msg::Ask(me, after(0)))
    );
    let reply = InfoBuilder::new(identity())
        .sub_changes_within(
            &mut Limit::default(),
            Instant::now(),
            &after(0),
            Some(&record(3)),
        )
        .unwrap();
    let short = share::Msg::SendTo(me, reply[..reply.len() - 1].to_vec()).encode();
    fake.send_to(&short, manager_at).await.unwrap();
    fake.send_to(&share::Msg::SendTo(me, reply.clone()).encode(), manager_at)
        .await
        .unwrap();
    let (n, from) = tokio::time::timeout(BOUND, asker.recv_from(&mut buf))
        .await
        .expect("the reply")
        .unwrap();
    assert_eq!((from, &buf[..n]), (at, &reply[..]), "only the whole page");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut b = [0u8; 256];
    assert!(asker.try_recv_from(&mut b).is_err(), "nothing else");
    manager.abort();
}

/// The client asks a server on a 8700 of its own address (127.0.39.3)
/// page after page: every change past its cursor, oldest first, whether
/// changes were dropped before it read them, and the whole record of a
/// device that started again; another device's id gives a timeout.
#[tokio::test]
async fn the_client_reads_every_page_of_a_device_s_changes() {
    let ip = Ipv4Addr::new(127, 0, 39, 3);
    let (_, info_rx, beat_rx, to, _) = loopback(NEVER).await;
    let sock = UdpSocket::bind((ip, REQUEST_PORT)).await.unwrap();
    let r = Arc::new(record(40));
    let task = tokio::spawn(serve_info(
        sock,
        InfoBuilder::new(identity()),
        to,
        Arc::new(Recorded(Arc::clone(&r))),
        Arc::new(Changes::default()),
        Arc::new(Requests::default()),
    ));
    recv(&info_rx).await;
    recv(&info_rx).await;
    recv(&beat_rx).await;
    let id = identity().device_id;
    let at = |serial| {
        Some(client::Cursor {
            started_unix_ms: STARTED,
            serial,
        })
    };
    let got = tokio::task::spawn_blocking(move || {
        let s = client::unicast_socket(Ipv4Addr::LOCALHOST).unwrap();
        let read = |from| client::sub_changes(&s, ip, id, from, BOUND).expect("read");
        let reads = [
            read(None),
            read(at(37)),
            read(at(40)),
            read(at(8)),
            read(at(7)),
            read(Some(client::Cursor {
                started_unix_ms: STARTED + 1,
                serial: 37,
            })),
        ];
        let other = client::sub_changes(&s, ip, [7; 8], None, Duration::from_millis(300));
        (reads, other)
    })
    .await
    .unwrap();
    let [all, late, none, from_8, from_7, restarted] = got.0;
    let serials = |c: &client::SubChanges| c.changes.iter().map(|c| c.serial).collect::<Vec<_>>();
    let every: Vec<u32> = (9..=40).collect();
    assert_eq!(
        (all.started_unix_ms, all.newest, all.oldest),
        (STARTED, 40, 9)
    );
    assert_eq!(serials(&all), every);
    let want: Vec<Change> = [8, 16, 24, 32]
        .into_iter()
        .flat_map(|a| r.page(a).changes)
        .collect();
    assert_eq!(all.changes, want);
    assert_eq!(all.next, at(40).unwrap());
    // Read from the start, 1 to 8 were gone already.
    assert_eq!((all.dropped, all.restarted), (true, false));
    assert_eq!((serials(&late), late.dropped), (vec![38, 39, 40], false));
    assert_eq!((none.changes.len(), none.next), (0, at(40).unwrap()));
    assert_eq!((serials(&from_8), from_8.dropped), (every.clone(), false));
    assert_eq!((serials(&from_7), from_7.dropped), (every.clone(), true));
    assert_eq!((serials(&restarted), restarted.restarted), (every, true));
    assert_eq!(restarted.next, at(40).unwrap());
    assert!(!all.restarted && !late.restarted && !none.restarted);
    assert!(matches!(got.1, Err(client::InfoError::Timeout { .. })));
    task.abort();
}

/// Against a stand-in device (127.0.39.4:8700) whose newest always runs
/// ahead, the client stops after its last page; a late reply (another
/// tag) is skipped; a start that changes mid-read reads the new record
/// from its start; a body that is no page is refused.
#[tokio::test]
async fn the_client_stops_at_its_page_bound_and_skips_late_replies() {
    let ip = Ipv4Addr::new(127, 0, 39, 4);
    let id = identity().device_id;
    let device = std::net::UdpSocket::bind((ip, REQUEST_PORT)).unwrap();
    device
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stopped = Arc::clone(&stop);
    let stand_in = std::thread::spawn(move || {
        let mut buf = [0u8; 2048];
        let mut asked = Vec::new();
        let mut started = 111;
        let mut wild = false;
        while !stopped.load(Ordering::Relaxed) {
            let Ok((n, from)) = device.recv_from(&mut buf) else {
                continue;
            };
            let (a, tag) = (after_of(&buf[..n]), tag_of(&buf[..n]));
            // The device starts again once a page after 12 is asked; from an
            // ask after 500 on, its start changes on every reply.
            wild |= a == 500;
            asked.push((a, wild));
            if a == 12 {
                started = 222;
            }
            if wild {
                started += 1;
            }
            let reply = |tag: u32, serial: u32| {
                packet(&Page {
                    sequence: 1,
                    tag,
                    after: a,
                    newest: 1_000,
                    oldest: 1,
                    started_unix_ms: started,
                    changes: vec![distinct(serial)],
                })
            };
            if a == 99 {
                let mut bad = reply(tag, a + 1);
                bad[32 + 1] = 2;
                device.send_to(&bad, from).unwrap();
                continue;
            }
            // A late reply to another ask first, then the right one.
            device
                .send_to(&reply(tag.wrapping_add(1_000), a + 600), from)
                .unwrap();
            device.send_to(&reply(tag, a + 1), from).unwrap();
        }
        asked
    });
    let got = tokio::task::spawn_blocking(move || {
        let s = client::unicast_socket(Ipv4Addr::LOCALHOST).unwrap();
        let cursor = |serial| {
            Some(client::Cursor {
                started_unix_ms: 111,
                serial,
            })
        };
        let read = client::sub_changes(&s, ip, id, cursor(10), BOUND);
        let bad = client::sub_changes(&s, ip, id, cursor(99), BOUND);
        let restless = client::sub_changes(&s, ip, id, cursor(500), BOUND);
        (read, bad, restless)
    })
    .await
    .unwrap();
    stop.store(true, Ordering::Relaxed);
    let asked = stand_in.join().unwrap();
    let read = got.0.expect("its pages");
    // 11 and 12 of the first start, then the new record's pages from 1.
    assert!(read.restarted);
    assert_eq!(
        read.changes.iter().map(|c| c.serial).collect::<Vec<_>>(),
        (1..=client::MAX_SUB_CHANGE_PAGES as u32).collect::<Vec<_>>()
    );
    assert_eq!(client::MAX_SUB_CHANGE_PAGES, 5);
    assert_eq!(
        (read.started_unix_ms, read.newest, read.oldest),
        (222, 1_000, 1)
    );
    assert_eq!(
        read.next,
        client::Cursor {
            started_unix_ms: 222,
            serial: 5
        }
    );
    // Each page asked after the last serial read (a skipped late reply
    // asks the same page again).
    let mut pages: Vec<u32> = asked
        .into_iter()
        .filter(|&(a, wild)| a != 99 && !wild)
        .map(|(a, _)| a)
        .collect();
    pages.dedup();
    assert_eq!(pages, [10, 11, 12, 0, 1, 2, 3, 4]);
    assert!(matches!(
        got.1,
        Err(client::InfoError::Malformed {
            ask: client::Ask::SubChanges { after: 99, .. }
        })
    ));
    // One restart a read: a start that changes again is refused.
    assert!(matches!(
        got.2,
        Err(client::InfoError::Malformed {
            ask: client::Ask::SubChanges { after: 0, .. }
        })
    ));
}
