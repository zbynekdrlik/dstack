// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #686: a read of the PC's network state that hangs in the kernel
//! (strih-snv, 25.12.2026: over three minutes) does not stop the control
//! loop. A lost RX flow is asked for again meanwhile.

use std::sync::mpsc as std_mpsc;

use super::*;
use crate::membership::{Link, Lister};
use crate::test_log::Captured;

/// How long the test's read hangs unless let go: past every bound here.
const HANG: Duration = Duration::from_secs(8);

/// An interface list whose every read hangs until the sender goes (or for
/// [`HANG`]); the receiver hears that a read began.
fn hanging() -> (Lister, std_mpsc::Sender<()>, std_mpsc::Receiver<()>) {
    let (let_go, held) = std_mpsc::channel::<()>();
    let (began, begins) = std_mpsc::channel();
    let lister = Lister {
        read: Box::new(move || {
            let _ = began.send(());
            let _ = held.recv_timeout(HANG);
            Ok(Vec::<Link>::new())
        }),
        every: Duration::from_millis(1),
    };
    (lister, let_go, begins)
}

#[tokio::test(flavor = "current_thread")]
async fn a_flow_is_asked_for_while_the_interface_list_s_read_hangs() {
    let dir = tempfile::tempdir().unwrap();
    let device = device_at(dir.path());
    let media = media_on(&device, Arc::new(Unready));
    let t = stand_in(Ipv4Addr::LOCALHOST, Grant::Handle([0, 0, 0, 3, 0xab, 0xcd])).await;
    let records = Records::default().with("FOH-Card", "TX 2", advert(t.addr, 2));
    let (mut driver, mut answers, _changes) = driver_of(&media);
    driver.set_nic(|_| Some(0));
    let (lister, let_go, begins) = hanging();
    driver.set_lister(lister);
    driver.watch_apart().unwrap();
    let start = Instant::now();
    driver.tick(&records);
    begins.recv_timeout(BOUND).expect("the read began");
    // The read hangs: a subscription made now gets its flow.
    lock(&media.manager).set(4, Some(sub("TX 2", "FOH-Card")));
    driver.tick(&records);
    answer_next(&mut driver, &mut answers).await;
    assert_eq!(flow_slots(&media).len(), 1);
    assert!(
        start.elapsed() < HANG / 2,
        "the ticks waited for the read: {:?}",
        start.elapsed()
    );
    drop(let_go);
    tokio::time::timeout(BOUND, driver.stop())
        .await
        .expect("the stop ends within the bound");
    t.task.abort();
}

/// The words of the warning when the thread is left to end.
const LEFT: &str = "the PC watches' thread did not end within the wait";

/// Whether the watches' thread has ended by `within`: its list, and with it
/// the sender of the reads, is gone.
fn ended(begins: &std_mpsc::Receiver<()>, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        match begins.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(()) => {}
            Err(e) => return e == std_mpsc::RecvTimeoutError::Disconnected,
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_stop_ends_the_watches_thread_but_never_waits_for_a_hanging_read() {
    let dir = tempfile::tempdir().unwrap();
    let device = device_at(dir.path());
    let media = media_on(&device, Arc::new(Unready));
    for hangs in [false, true] {
        let (mut driver, _answers, _changes) = driver_of(&media);
        driver.set_nic(|_| Some(0));
        let (lister, let_go, begins) = hanging();
        let mut let_go = Some(let_go);
        if !hangs {
            let_go = None;
        }
        driver.set_lister(lister);
        driver.watch_apart().unwrap();
        begins.recv_timeout(BOUND).expect("the read began");
        let log = Captured::start(tracing::Level::INFO);
        let start = Instant::now();
        driver.stop().await;
        let took = start.elapsed();
        let text = log.text();
        assert_eq!(text.contains(LEFT), hangs, "{text}");
        assert!(took < HANG / 2, "{took:?}");
        if !hangs {
            assert!(ended(&begins, Duration::ZERO), "the thread ended");
        }
        drop(let_go);
        assert!(ended(&begins, BOUND), "it ends once the read returns");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_dropped_driver_leaves_no_watches_thread() {
    let dir = tempfile::tempdir().unwrap();
    let device = device_at(dir.path());
    let media = media_on(&device, Arc::new(Unready));
    let (mut driver, _answers, _changes) = driver_of(&media);
    driver.set_nic(|_| Some(0));
    let (lister, let_go, begins) = hanging();
    drop(let_go);
    driver.set_lister(lister);
    driver.watch_apart().unwrap();
    begins.recv_timeout(BOUND).expect("the read began");
    drop(driver);
    assert!(ended(&begins, BOUND));
}

#[tokio::test(flavor = "current_thread")]
async fn a_panic_in_a_watch_is_told_once_and_the_control_loop_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let device = device_at(dir.path());
    let media = media_on(&device, Arc::new(Unready));
    let (mut driver, _answers, _changes) = driver_of(&media);
    driver.set_nic(|_| Some(0));
    let (began, begins) = std_mpsc::channel::<()>();
    driver.set_lister(Lister {
        read: Box::new(move || {
            let _held = &began;
            panic!("a test's read")
        }),
        every: Duration::from_millis(1),
    });
    driver.watch_apart().unwrap();
    assert!(ended(&begins, BOUND), "the thread ended");
    let log = Captured::start(tracing::Level::INFO);
    let records = Records::default();
    let told = || log.text().matches("ended (a panic)").count();
    let deadline = Instant::now() + BOUND;
    while told() == 0 && Instant::now() < deadline {
        driver.tick(&records);
        std::thread::sleep(Duration::from_millis(1));
    }
    driver.tick(&records);
    assert_eq!(told(), 1, "{}", log.text());
}
