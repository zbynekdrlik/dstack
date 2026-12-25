// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #686: a read of the PC's network state that hangs in the kernel
//! (strih-snv, 25.12.2026: over three minutes) does not stop the control
//! loop. A lost RX flow is asked for again meanwhile.

use std::sync::mpsc as std_mpsc;

use super::*;
use crate::membership::{Link, Lister};

/// How long the test's read hangs unless let go: past every bound here.
const HANG: Duration = Duration::from_secs(4);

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
