//! Who changed an RX subscription (#533): the change lines name the
//! request's peer, its opcode and the source before and after.

use super::*;
use crate::arc::who::{KEPT, Record, SubChange, can_change, sub_changes};
use crate::info::sub_changes::{Change, PAGE, Source};
use crate::test_log::Captured;

/// A change from and to the sources named `<tx channel>@<tx device>`, or
/// `-` for none (the log's form, `who::label`).
fn change(channel: usize, from: &str, to: &str) -> SubChange {
    let source = |s: &str| {
        s.split_once('@')
            .map(|(channel, device)| sub(channel, device))
    };
    SubChange {
        channel,
        from: source(from),
        to: source(to),
    }
}

#[test]
fn the_changes_name_each_channel_s_source_before_and_after() {
    let before = vec![Some(sub("T1", "a")), None, Some(sub("T3", "c")), None];
    let after = vec![None, Some(sub("T2", "b")), Some(sub("T9", "c")), None];
    assert_eq!(
        sub_changes(&before, &after, &[0, 1, 2]),
        [
            change(1, "T1@a", "-"),
            change(2, "-", "T2@b"),
            change(3, "T3@c", "T9@c"),
        ]
    );
}

#[test]
fn an_unchanged_repeated_or_missing_channel_gives_no_line() {
    let before = vec![Some(sub("T1", "a")), None];
    let after = vec![Some(sub("T1", "a")), Some(sub("T2", "b"))];
    // Channel 1 the same, channel 2 named twice, channel 9 not there.
    assert_eq!(
        sub_changes(&before, &after, &[0, 1, 1, 8]),
        [change(2, "-", "T2@b")]
    );
    // Shorter state lists read as no subscription.
    assert_eq!(sub_changes(&[], &after, &[1]), [change(2, "-", "T2@b")]);
    assert_eq!(sub_changes(&after, &[], &[0]), [change(1, "T1@a", "-")]);
}

#[test]
fn only_the_subscription_writes_and_the_rename_keep_the_state_before() {
    for op1 in [op::RX_SUBSCRIBE, op::RX_UNSUBSCRIBE, op::DEVICE_RENAME] {
        assert!(can_change(op1), "{op1:#06x}");
    }
    for op1 in [op::COUNTS, op::RX_CHANNELS, op::RX_RENAME, op::TX_RENAME, 0] {
        assert!(!can_change(op1), "{op1:#06x}");
    }
}

/// The served device logs who subscribed and who unsubscribed a channel:
/// the controller's address and port, the opcode, from and to.
#[tokio::test]
async fn the_server_logs_the_peer_opcode_and_sources_of_a_change() {
    let captured = Captured::start(tracing::Level::INFO);
    let s = served().await;
    let controller = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let peer = controller.local_addr().unwrap();
    for (seq, op1, body) in [
        (1, op::RX_SUBSCRIBE, subscribe(2, "TX 2", "peer-device")),
        (2, op::RX_UNSUBSCRIBE, unsubscribe(2)),
        (3, op::COUNTS, Vec::new()),
    ] {
        controller
            .send_to(&request(CONTROLLER, seq, op1, 0, &body), s.addr)
            .await
            .unwrap();
        let reply = recv(&controller).await;
        let (h, _) = Header::parse(&reply).unwrap();
        assert_eq!((h.seq, h.op2), (seq, STATUS_OK), "{op1:#06x}");
    }
    s.task.abort();
    let text = captured.text();
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("RX subscription changed"))
        .collect();
    assert_eq!(lines.len(), 2, "{text}");
    for (line, op, from, to) in [
        (lines[0], "0x3010", "from=-", "to=TX 2@peer-device"),
        (lines[1], "0x3014", "from=TX 2@peer-device", "to=-"),
    ] {
        assert!(line.contains(&format!("peer={peer}")), "{line}");
        assert!(line.contains(&format!("op={op}")), "{line}");
        assert!(line.contains("channel=2"), "{line}");
        assert!(line.contains(from) && line.contains(to), "{line}");
    }
}

fn peer(port: u16) -> std::net::SocketAddr {
    std::net::SocketAddr::from(([10, 0, 0, 7], port))
}

/// Records `n` changes of channel `k` (k from 1), each from the port
/// `1000 + k` at the time `k` ms, from `-` to `T<k>@d<k>`.
fn record_n(r: &Record, n: u16) {
    for k in 1..=n {
        let to = format!("T{k}@d{k}");
        r.add(
            u64::from(k),
            peer(1000 + k),
            op::RX_SUBSCRIBE,
            &change(usize::from(k), "-", &to),
        );
    }
}

/// The record keeps the last [`KEPT`] changes in order, each with its
/// serial, time, peer, opcode, channel and sources, and pages them
/// oldest first at most [`PAGE`] at a time.
#[test]
fn the_record_keeps_the_last_changes_in_order_and_pages_them() {
    let t0 = crate::stream::wake::unix_ms_now();
    let r = Record::new();
    let t1 = crate::stream::wake::unix_ms_now();
    let empty = r.page(0);
    assert_eq!((empty.newest, empty.oldest, empty.changes.len()), (0, 0, 0));
    assert!((t0..=t1).contains(&empty.started_unix_ms), "{empty:?}");
    assert_eq!(Record::started_at(77).page(5).started_unix_ms, 77);
    r.add(
        1_765_000_000_123,
        peer(4321),
        op::RX_UNSUBSCRIBE,
        &change(3, "TX 2@peer-device", "-"),
    );
    let one = r.page(0);
    assert_eq!((one.after, one.newest, one.oldest), (0, 1, 1));
    assert_eq!(
        one.changes,
        [Change {
            serial: 1,
            time_unix_ms: 1_765_000_000_123,
            peer: std::net::SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 7), 4321),
            op: op::RX_UNSUBSCRIBE,
            rx_channel: 3,
            from: Some(Source::new("TX 2", "peer-device")),
            to: None,
        }]
    );
    assert!(r.page(1).changes.is_empty(), "nothing after the newest");
    // 40 more: the first 9 dropped, 41 the newest.
    let r = Record::new();
    let room = r.capacity();
    assert!(room >= KEPT, "{room}");
    record_n(&r, 41);
    assert_eq!(r.capacity(), room, "the record never grew");
    let first = r.page(0);
    assert_eq!((first.newest, first.oldest), (41, 10));
    let serials = |p: &crate::info::sub_changes::Page| -> Vec<u32> {
        p.changes.iter().map(|c| c.serial).collect()
    };
    assert_eq!(serials(&first), (10..10 + PAGE as u32).collect::<Vec<_>>());
    let c = first.changes[0];
    assert_eq!(
        (c.time_unix_ms, c.peer.port(), c.rx_channel, c.from, c.to),
        (10, 1010, 10, None, Some(Source::new("T10", "d10")))
    );
    // After a serial, the page starts past it; near the end it is short.
    assert_eq!(serials(&r.page(20)), (21..29).collect::<Vec<_>>());
    assert_eq!(serials(&r.page(38)), [39, 40, 41]);
    assert_eq!(r.page(38).after, 38);
}

/// A name past Dante's 31 bytes is cut at a char boundary; a channel past
/// u16 and a peer that is no IPv4 address are kept as their bounds.
#[test]
fn the_record_cuts_long_names_and_odd_peers() {
    let r = Record::new();
    let long = format!("{}é", "a".repeat(30));
    r.add(
        5,
        std::net::SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 9)),
        op::DEVICE_RENAME,
        &SubChange {
            channel: 70_000,
            from: Some(sub(&long, "dev")),
            to: Some(sub("x", &"b".repeat(40))),
        },
    );
    let c = r.page(0).changes[0];
    assert_eq!(c.from.unwrap().tx_channel.as_str(), "a".repeat(30));
    assert_eq!(c.from.unwrap().tx_device.as_str(), "dev");
    assert_eq!(c.to.unwrap().tx_device.as_str(), "b".repeat(31));
    assert_eq!(c.rx_channel, u16::MAX);
    assert_eq!(
        c.peer,
        std::net::SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 9)
    );
    assert_eq!(c.op, op::DEVICE_RENAME);
}

/// The served device keeps who subscribed and who unsubscribed a channel,
/// and nothing for a request that changed nothing.
#[tokio::test]
async fn the_server_records_the_peer_opcode_and_sources_of_a_change() {
    let s = served().await;
    let controller = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let std::net::SocketAddr::V4(me) = controller.local_addr().unwrap() else {
        panic!("an IPv4 socket");
    };
    let before = crate::stream::wake::unix_ms_now();
    for (seq, op1, body) in [
        (1, op::COUNTS, Vec::new()),
        (2, op::RX_SUBSCRIBE, subscribe(2, "TX 2", "peer-device")),
        (3, op::RX_SUBSCRIBE, subscribe(2, "TX 2", "peer-device")),
        (4, op::RX_UNSUBSCRIBE, unsubscribe(2)),
    ] {
        controller
            .send_to(&request(CONTROLLER, seq, op1, 0, &body), s.addr)
            .await
            .unwrap();
        recv(&controller).await;
    }
    let after = crate::stream::wake::unix_ms_now();
    s.task.abort();
    let page = s.who.page(0);
    assert_eq!((page.newest, page.oldest), (2, 1), "{page:?}");
    let source = Some(Source::new("TX 2", "peer-device"));
    for (c, serial, op1, from, to) in [
        (&page.changes[0], 1, op::RX_SUBSCRIBE, None, source),
        (&page.changes[1], 2, op::RX_UNSUBSCRIBE, source, None),
    ] {
        assert_eq!(
            (c.serial, c.peer, c.op, c.rx_channel, c.from, c.to),
            (serial, me, op1, 2, from, to)
        );
        assert!((before..=after).contains(&c.time_unix_ms), "{c:?}");
    }
}
