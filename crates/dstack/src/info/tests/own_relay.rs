// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The share relay of a dstack-own request the manager does not know
//! (dstack #587): a newer member's request and reply pass an older manager.
//! On companion-snv a 0.6.215 manager relayed the resend state read without
//! its asker and dropped the reply, so no member answered it. From 0.6.280
//! the manager relays every dstack-own request (`07 xx d5 b1..bf`, an odd
//! code) with its asker and hands over any framed dstack-own reply
//! (`07 2a d5 b0..be`, an even code) to an asker it relayed lately.

use super::*;

/// A dstack-own request code no release answers yet.
const UNKNOWN_REQUEST: [u8; 8] = [0x07, 0x31, 0xd5, 0xbb, 0, 0, 0, 0];
/// Its reply's opcode (the request's code minus 1).
const UNKNOWN_REPLY: [u8; 8] = [0x07, 0x2a, 0xd5, 0xba, 0, 0, 0, 0];

fn packet(opcode: [u8; 8], body: &[u8]) -> Vec<u8> {
    let mut mc = InfoBuilder::new(identity());
    mc.packet(START_INFO, opcode, body)
}

fn with_code(opcode: [u8; 8], code: u8) -> [u8; 8] {
    let mut o = opcode;
    o[3] = code;
    o
}

#[test]
fn every_dstack_own_request_code_is_relayed_with_its_asker() {
    let peer: SocketAddr = "127.0.0.9:4000".parse().unwrap();
    for code in [0xb1, 0xb3, 0xb5, 0xb7, 0xb9, 0xbb, 0xbd, 0xbf] {
        let d = packet(with_code(UNKNOWN_REQUEST, code), &[0; 8]);
        assert_eq!(
            server::relay_of(&d, peer),
            share::Msg::Ask(v4(peer), d.clone()),
            "d5 {code:02x}"
        );
    }
    // A reply's code, a code past the range, a code before it, a tail
    // byte set, another group than d5: relayed as they came.
    let mut tail = UNKNOWN_REQUEST;
    tail[7] = 1;
    let mut group = UNKNOWN_REQUEST;
    group[2] = 0xd4;
    for o in [
        with_code(UNKNOWN_REQUEST, 0xba),
        with_code(UNKNOWN_REQUEST, 0xc1),
        with_code(UNKNOWN_REQUEST, 0xaf),
        tail,
        group,
    ] {
        let d = packet(o, &[0; 8]);
        assert_eq!(
            server::relay_of(&d, peer),
            share::Msg::Request(d.clone()),
            "{o:02x?}"
        );
    }
}

#[test]
fn a_framed_reply_of_an_unknown_dstack_own_code_is_handed_over() {
    for code in [0xba, 0xbc, 0xbe] {
        let p = packet(with_code(UNKNOWN_REPLY, code), &[1, 2, 3, 4]);
        assert!(share::is_direct_reply(&p), "d5 {code:02x}");
    }
    let good = packet(UNKNOWN_REPLY, &[1, 2, 3, 4]);
    let mut lies = good.clone();
    lies[3] ^= 1;
    let mut start = good.clone();
    start[1] = 0xfe;
    let mut tail = good.clone();
    tail[31] = 1;
    let mut asked = good.clone();
    asked[25] = 0x31;
    let odd = packet(with_code(UNKNOWN_REPLY, 0xbb), &[1, 2, 3, 4]);
    let past = packet(with_code(UNKNOWN_REPLY, 0xc0), &[1, 2, 3, 4]);
    let before = packet(with_code(UNKNOWN_REPLY, 0xae), &[1, 2, 3, 4]);
    // A known kind's opcode still needs a body its own reader reads.
    let state = packet(crate::info::resend_links::STATE_REPLY_OPCODE, &[1, 2, 3, 4]);
    for p in [
        &good[..good.len() - 1],
        &lies[..],
        &start[..],
        &tail[..],
        &asked[..],
        &odd[..],
        &past[..],
        &before[..],
        &state[..],
        &good[..20],
    ] {
        assert!(!share::is_direct_reply(p), "{p:02x?}");
    }
}

/// A member newer than its manager answers a dstack-own request the
/// manager does not know: the manager relays it with its asker and sends
/// the member's reply to that asker from the info port.
#[tokio::test]
async fn a_newer_member_s_reply_passes_the_manager() {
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
    let member = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    member
        .send_to(&share::Msg::Register([9; 8]).encode(), manager_at)
        .await
        .unwrap();
    let asker = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let request = packet(UNKNOWN_REQUEST, &[0; 8]);
    let reply = packet(UNKNOWN_REPLY, &[5, 6, 7, 8]);
    let mut buf = [0u8; 2048];
    // The registration and the request reach the manager on two sockets:
    // ask again until the member gets the request with its asker.
    let got = tokio::time::timeout(BOUND, async {
        loop {
            asker.send_to(&request, at).await.unwrap();
            if let Ok(Ok((n, _))) =
                tokio::time::timeout(Duration::from_millis(50), member.recv_from(&mut buf)).await
            {
                return share::Msg::decode(&buf[..n]);
            }
        }
    })
    .await
    .expect("the relayed request");
    let asker_at = v4(asker.local_addr().unwrap());
    assert_eq!(got, Some(share::Msg::Ask(asker_at, request.clone())));
    member
        .send_to(
            &share::Msg::SendTo(asker_at, reply.clone()).encode(),
            manager_at,
        )
        .await
        .unwrap();
    let (n, from) = tokio::time::timeout(BOUND, asker.recv_from(&mut buf))
        .await
        .expect("the member's reply")
        .unwrap();
    assert_eq!((&buf[..n], from), (&reply[..], at));
    manager.abort();
}
