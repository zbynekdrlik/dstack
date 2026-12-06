//! Who changed an RX subscription (#533): the change lines name the
//! request's peer, its opcode and the source before and after.

use super::*;
use crate::arc::who::{SubChange, can_change, sub_changes};
use crate::test_log::Captured;

fn change(channel: usize, from: &str, to: &str) -> SubChange {
    SubChange {
        channel,
        from: from.to_string(),
        to: to.to_string(),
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
