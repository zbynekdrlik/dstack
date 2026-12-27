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

/// A transmitter with one TX flow: a request is refused while it runs,
/// which it does until a stop was worked on for `slow` and answered.
async fn single_flow(slow: Duration) -> (SocketAddrV4, UnboundedReceiver<(u16, bool)>) {
    let sock = Arc::new(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap());
    let addr = v4(sock.local_addr().unwrap());
    let (tx, ops) = mpsc::unbounded_channel();
    let running = Arc::new(AtomicBool::new(false));
    tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        let mut cookie = 0u8;
        while let Ok((n, from)) = sock.recv_from(&mut buf).await {
            let Ok((h, _)) = Header::parse(&buf[..n]) else {
                continue;
            };
            if h.op1 == op::REQUEST {
                let free = !running.swap(true, Ordering::SeqCst);
                cookie += 1;
                let answer = if free {
                    reply(&h, status::OK, &[0, 0, 0, 0, 0, cookie])
                } else {
                    reply(&h, status::TOO_MANY_TX_FLOWS, &[])
                };
                let _ = tx.send((h.op1, free));
                sock.send_to(&answer, from).await.unwrap();
            } else if h.op1 == op::STOP {
                let _ = tx.send((h.op1, true));
                let (sock, running) = (Arc::clone(&sock), Arc::clone(&running));
                let answer = reply(&h, status::OK, &[]);
                // The socket goes on being read meanwhile.
                tokio::spawn(async move {
                    tokio::time::sleep(slow).await;
                    running.store(false, Ordering::SeqCst);
                    sock.send_to(&answer, from).await.unwrap();
                });
            }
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
    // One flow slot: the flow asked for again takes the first one's.
    let cfg = DeviceConfig {
        state_file: dir.path().join("state.toml"),
        flow_slots: 1,
        ..DeviceConfig::from_toml(TEST_DEVICE).unwrap()
    };
    let device = Device::load(cfg).unwrap();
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
        // The RX thread takes the plans over while the request is out.
        receiver.pass(Some(now), media.rx.now_ns());
        while driver.requests.try_join_next().is_some() {}
        if !driver.requests.is_empty() {
            let again = answer_next(&mut driver, &mut answers).await;
            assert!(matches!(again, Answer::Granted(_)), "{again:?}");
            requests += 1;
        }
    }
    assert_eq!(requests, 2, "{}", log.text());
    let order: Vec<(u16, bool)> = std::iter::from_fn(|| ops.try_recv().ok()).collect();
    assert_eq!(
        order,
        [(op::REQUEST, true), (op::STOP, true), (op::REQUEST, true)]
    );
    let slot = flow_slots(&media)[0];
    let asks = lock(&media.manager).loss_asks(slot).expect("one ask");
    assert_eq!(asks.count, 1);
    // dstack #710: the flow asked for again counts from 0, in the same slot (the
    // device has one), whose counts go on.
    use crate::info::Beat;
    let own = media.beat().flow_losses().unwrap().flows[0];
    assert_eq!((own.loss_asks, own.number), (1, 2));
    let lane = media.rx.lane(slot);
    assert!(own.gaps == 0 && lane.gaps > 0, "{own:?} {lane:?}");
    assert!(0 < own.packets && own.packets < lane.packets, "{own:?}");
    let status = crate::ctl::status(&media);
    let (_, after) = status
        .split_once("\"loss_asks\":1,\"last_loss_ask_unix_ms\":")
        .expect(&status);
    let at: u64 = after.split(',').next().unwrap().parse().unwrap();
    let now = crate::stream::wake::unix_ms_now();
    assert!(at.abs_diff(now) < 60_000, "{at} at {now}");
}

/// A driver at the transmitter `to`, the stop of a flow there, and
/// `requests` new requests to it, all of one round.
fn a_round(media: &Arc<Media>, to: SocketAddrV4, requests: u16) -> (Driver, Answers, Vec<Action>) {
    let ids = 1..=requests * 2;
    let records = ids.clone().fold(Records::default(), |r, id| {
        r.with("FOH-Card", &format!("TX {id}"), advert(to, id))
    });
    for id in ids {
        let taken = Some(sub(&format!("TX {id}"), "FOH-Card"));
        lock(&media.manager).set(usize::from(id) - 1, taken);
    }
    let (driver, answers, _changes) = driver_of(media);
    let now = media.rx.now_ns();
    let mut actions = vec![Action::Stop { to, handle: OLD }];
    actions.extend(lock(&media.manager).tick(now, &[0; MAX_FLOWS], &records));
    assert_eq!(actions.len(), 1 + usize::from(requests), "{actions:?}");
    (driver, answers, actions)
}

const OLD: Handle = [0, 0, 0, 3, 0xab, 0xcd];

/// A transmitter that never answers a stop is asked all the same, every
/// request of the round after the same moment.
#[tokio::test(flavor = "current_thread")]
async fn a_stop_without_an_answer_holds_the_requests_only_a_moment() {
    let dir = tempfile::tempdir().unwrap();
    let media = media_on(&device_at(dir.path()), Arc::new(Unready));
    let mut t = stand_in(Ipv4Addr::LOCALHOST, Grant::Handle([0, 0, 0, 4, 1, 1])).await;
    let (mut driver, mut answers, actions) = a_round(&media, t.addr, 2);
    let asked = Instant::now();
    driver.act(actions);
    for _ in 0..2 {
        let answer = answer_next(&mut driver, &mut answers).await;
        assert!(matches!(answer, Answer::Granted(_)), "{answer:?}");
        assert!(asked.elapsed() >= STOP_FIRST, "{:?}", asked.elapsed());
    }
    assert_eq!(t.stops.recv().await, Some(OLD));
    t.task.abort();
}

/// An answered stop lets the request go at once (one of 20 tries: a busy
/// test box may hold any of them).
#[tokio::test(flavor = "current_thread")]
async fn an_answered_stop_lets_the_request_go() {
    let mut took = Vec::new();
    for _ in 0..20 {
        let dir = tempfile::tempdir().unwrap();
        let media = media_on(&device_at(dir.path()), Arc::new(Unready));
        let (to, _ops) = single_flow(Duration::ZERO).await;
        let (mut driver, mut answers, actions) = a_round(&media, to, 1);
        let asked = Instant::now();
        driver.act(actions);
        answer_next(&mut driver, &mut answers).await;
        took.push(asked.elapsed());
        if asked.elapsed() < STOP_FIRST {
            return;
        }
    }
    panic!("{took:?}");
}
