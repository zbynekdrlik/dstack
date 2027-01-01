// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #744 (songs-snv, 1.1.2027 16:39 CET): a Yamaha card named port
//! 14593 for our flow, our own leg filter dropped everything sent there,
//! and the card asked again every 5.5 s for a quarter of an hour while its
//! subscription read connected. The running server says so, by its log and
//! by what the ARC record carries.

use super::*;

/// The receiver asks, hears nothing, sends nothing, asks again: shown after
/// the second give-up, not after the first. In real time (about 9 s: two
/// keepalive timeouts), as the server runs it.
#[tokio::test]
async fn a_receiver_that_asks_again_and_sends_nothing_is_shown() {
    // A flow asked for again while it lives keeps its time, one asked for
    // after it was given up takes a new one.
    let mut dev = Dev::new();
    let asked = |dev: &Dev| dev.table.flows().next().unwrap().1.asked_ns;
    dev.send(&build_request(1, &req()), 7);
    dev.send(&build_request(2, &req()), 9);
    assert_eq!(asked(&dev), 7);
    dev.table.expire(9 + KEEPALIVE_TIMEOUT_NS);
    dev.send(&build_request(3, &req()), 10 + KEEPALIVE_TIMEOUT_NS);
    assert_eq!(asked(&dev), 10 + KEEPALIVE_TIMEOUT_NS);

    let log = crate::test_log::Captured::start(tracing::Level::WARN);
    let rings: Arc<[Ring]> = Arc::from(Vec::new());
    let shared = Arc::new(TxShared::new(cfg(), Ipv4Addr::LOCALHOST, rings, 7, &[]).unwrap());
    shared.set_clock_ready(true);
    let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server = sock.local_addr().unwrap();
    let task = tokio::spawn(serve(
        sock,
        Arc::clone(&shared),
        Arc::new(Requests::default()),
    ));
    let client = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let SocketAddr::V4(at) = client.local_addr().unwrap() else {
        panic!("an IPv4 socket");
    };
    for (seq, port, want) in [(1, 14593, None), (2, 14595, Some(14595))] {
        let rx = SocketAddrV4::new(*at.ip(), port);
        client
            .send_to(&build_request(seq, &FlowRequest { rx, ..req() }), server)
            .await
            .unwrap();
        let live = || !shared.receiver_flows().is_empty();
        let end = Instant::now() + Duration::from_secs(20);
        while !live() {
            assert!(Instant::now() < end, "request {seq} not granted");
            tokio::time::sleep(EXPIRE_CHECK / 4).await;
        }
        while live() {
            assert!(Instant::now() < end, "flow {seq} not given up");
            tokio::time::sleep(EXPIRE_CHECK / 4).await;
        }
        // The same tick sets it, right after the flow went.
        tokio::time::sleep(EXPIRE_CHECK).await;
        assert_eq!(
            shared.unheard.now(),
            want.map(|p| SocketAddrV4::new(*at.ip(), p)),
            "after give-up {seq}"
        );
    }
    task.abort();
    let said = log.text();
    assert_eq!(
        said.matches("keeps asking for our flow").count(),
        1,
        "{said}"
    );
}

/// The tick's decision on a clock of the test's: shown from the second
/// give-up, kept while the receiver only asks (a flow asked for again and
/// again is not heard by that, a multicast flow or one given up is no live
/// one), gone once something has come from it for 30 s.
#[test]
fn a_receiver_heard_for_half_a_minute_is_shown_no_more() {
    let rings: Arc<[Ring]> = Arc::from(Vec::new());
    let shared = TxShared::new(cfg(), Ipv4Addr::LOCALHOST, rings, 7, &[]).unwrap();
    let mut unheard = Unheard::default();
    const S: u64 = 1_000_000_000;
    let ask = |now: u64| {
        shared.lock().table.add(&req(), now).unwrap();
    };
    let tick = |unheard: &mut Unheard, now: u64| {
        let expired = shared.sync(now);
        watch(unheard, &shared, expired, now);
        shared.unheard.now()
    };
    ask(0);
    assert_eq!(tick(&mut unheard, 4 * S), None);
    assert!(shared.live_flows().is_empty(), "given up");
    ask(5 * S);
    assert_eq!(shared.live_flows().len(), 1);
    assert_eq!(tick(&mut unheard, 9 * S), Some(RX));
    // It asks every 3 s for 40 s, and nothing comes from it.
    for now in (10..50).step_by(3) {
        ask(now * S);
        assert_eq!(tick(&mut unheard, now * S), Some(RX), "at {now} s");
    }
    // Now it is heard: 30 s after it asked last for a flow given up.
    let (slot, asked) = {
        let c = shared.lock();
        let (slot, f) = c.table.flows().next().unwrap();
        (slot, f.asked_ns)
    };
    assert_eq!(asked, 10 * S);
    let heard = |now: u64| shared.lock().table.keepalive(slot, now);
    heard(40 * S - 1);
    ask(49 * S);
    assert_eq!(tick(&mut unheard, 50 * S), Some(RX));
    heard(51 * S);
    assert_eq!(tick(&mut unheard, 51 * S), None);
}
