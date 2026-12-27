// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #707, the driver's side: the losses the watch counts on real
//! packets reach the manager, and the request that takes a losing flow's
//! place leaves after the transmitter ended the flow, so a transmitter
//! with a single TX flow has it free.

use super::*;
use crate::test_log::Captured;

/// Frames a packet, and packets a control second.
const FRAMES: u32 = 32;
const PACKETS: u32 = 40;

/// A transmitter with one TX flow: a request while it runs is refused, a
/// stop ends it. A stop is taken in only after `slow`, and answered.
async fn single_flow(slow: Duration) -> (SocketAddrV4, UnboundedReceiver<u16>) {
    let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = v4(sock.local_addr().unwrap());
    let (tx, ops) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        let (mut running, mut cookie) = (false, 0u8);
        while let Ok((n, from)) = sock.recv_from(&mut buf).await {
            let Ok((h, _)) = Header::parse(&buf[..n]) else {
                continue;
            };
            let answer = match h.op1 {
                op::REQUEST if running => reply(&h, status::TOO_MANY_TX_FLOWS, &[]),
                op::REQUEST => {
                    running = true;
                    cookie += 1;
                    reply(&h, status::OK, &[0, 0, 0, 0, 0, cookie])
                }
                op::STOP => {
                    tokio::time::sleep(slow).await;
                    running = false;
                    reply(&h, status::OK, &[])
                }
                _ => continue,
            };
            let _ = tx.send(h.op1);
            sock.send_to(&answer, from).await.unwrap();
        }
    });
    (addr, ops)
}

/// The transmitter's first flow skips one packet in four, its second none:
/// the driver's own ticks end the first and ask for the second, which runs
/// on, and the status counts it.
#[tokio::test(flavor = "current_thread")]
async fn a_flow_that_skips_packets_is_asked_for_again_once_the_old_one_ended() {
    let dir = tempfile::tempdir().unwrap();
    let device = device_at(dir.path());
    let media = media_on(&device, Arc::new(ManualClock::new(T)));
    let (to, mut ops) = single_flow(Duration::from_millis(5)).await;
    let records = Records::default().with("FOH-Card", "TX 2", advert(to, 2));
    lock(&media.manager).set(4, Some(sub("TX 2", "FOH-Card")));
    let (mut driver, mut answers, _changes) = driver_of(&media);
    let log = Captured::start(tracing::Level::INFO);
    let start = media.rx.now_ns();
    driver.tick_at(start, &records);
    let first = answer_next(&mut driver, &mut answers).await;
    assert!(matches!(first, Answer::Granted(_)));
    let mut receiver = Receiver::new(Arc::clone(&media.rx)).unwrap();
    let audio = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut requests = 1;
    let mut at = 0;
    for second in 1..=20u64 {
        let slot = flow_slots(&media)[0];
        let before = media.rx.lane(slot).packets;
        let mut sent = 0;
        for k in 0..PACKETS {
            if requests > 1 || k % 4 != 1 {
                let mut buf = [0u8; 1472];
                let n = packet::write(&mut buf, 1000, at, 2, 3, FRAMES as usize, |_, _| 0);
                let port = media.rx.ports().unwrap()[slot];
                audio.send_to(&buf[..n], ("127.0.0.1", port)).unwrap();
                sent += 1;
            }
            at += FRAMES;
        }
        let deadline = Instant::now() + BOUND;
        let now = T + (u64::from(at) + 1_000) * 1_000_000_000 / 96_000;
        while media.rx.lane(slot).packets < before + sent {
            assert!(Instant::now() < deadline, "{:?}", media.rx.lane(slot));
            receiver.wait(Duration::from_millis(10)).unwrap();
            receiver.pass(Some(now), media.rx.now_ns());
        }
        receiver.pass(Some(now), media.rx.now_ns());
        driver.tick_at(start + second * 1_000_000_000, &records);
        while driver.requests.try_join_next().is_some() {}
        if !driver.requests.is_empty() {
            let again = answer_next(&mut driver, &mut answers).await;
            assert!(matches!(again, Answer::Granted(_)), "{again:?}");
            requests += 1;
        }
    }
    assert_eq!(requests, 2, "{}", log.text());
    let order: Vec<u16> = std::iter::from_fn(|| ops.try_recv().ok()).collect();
    assert_eq!(order, [op::REQUEST, op::STOP, op::REQUEST]);
    let slot = flow_slots(&media)[0];
    let asks = lock(&media.manager).loss_asks(slot).expect("one ask");
    assert_eq!(asks.count, 1);
    let status = crate::ctl::status(&media);
    let (_, after) = status
        .split_once("\"loss_asks\":1,\"last_loss_ask_unix_ms\":")
        .expect(&status);
    let at: u64 = after.split(',').next().unwrap().parse().unwrap();
    let now = crate::stream::wake::unix_ms_now();
    assert!(at.abs_diff(now) < 60_000, "{at} at {now}");
}

/// A transmitter that never answers a stop is asked all the same.
#[tokio::test(flavor = "current_thread")]
async fn a_stop_without_an_answer_holds_the_request_only_a_moment() {
    let dir = tempfile::tempdir().unwrap();
    let device = device_at(dir.path());
    let media = media_on(&device, Arc::new(Unready));
    let handle: Handle = [0, 0, 0, 3, 0xab, 0xcd];
    let mut t = stand_in(Ipv4Addr::LOCALHOST, Grant::Handle(handle)).await;
    let records = Records::default().with("FOH-Card", "TX 2", advert(t.addr, 2));
    lock(&media.manager).set(4, Some(sub("TX 2", "FOH-Card")));
    let (mut driver, mut answers, _changes) = driver_of(&media);
    driver.tick(&records);
    answer_next(&mut driver, &mut answers).await;
    let request = {
        let mut m = lock(&media.manager);
        let slot = flow_slots_of(&m)[0];
        m.stop_all();
        let again = m.tick(
            media.rx.now_ns() + 20_000_000_000,
            &[0; MAX_FLOWS],
            &records,
        );
        assert_eq!(again.len(), 1, "slot {slot}: {again:?}");
        again.into_iter().next().unwrap()
    };
    let asked = Instant::now();
    driver.act(vec![Action::Stop { to: t.addr, handle }, request]);
    assert!(matches!(
        answer_next(&mut driver, &mut answers).await,
        Answer::Granted(_)
    ));
    assert!(asked.elapsed() >= STOP_FIRST, "{:?}", asked.elapsed());
    assert_eq!(t.stops.recv().await, Some(handle));
    t.task.abort();
}

fn flow_slots_of(m: &Manager) -> Vec<usize> {
    (0..MAX_FLOWS).filter(|&s| m.flow(s).is_some()).collect()
}
