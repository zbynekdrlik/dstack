// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #425: the daemon's tick runs the leg-load watch on the device's
//! address, and its first look tells the mapping.

use super::*;
use crate::host::leg_load::{Counters, Mapping, Reading};

/// The address the fake read was asked for (only this test sets it).
static ASKED: Mutex<Option<Ipv4Addr>> = Mutex::new(None);

fn fake_read(ip: Ipv4Addr) -> Option<Reading> {
    *ASKED.lock().unwrap() = Some(ip);
    Some(Reading {
        mapping: Mapping {
            leg: "test0.70".into(),
            nic: Some("test0".into()),
        },
        leg: Counters::default(),
        nic: Some(Counters::default()),
    })
}

#[tokio::test(flavor = "current_thread")]
async fn the_tick_reads_the_leg_of_our_address_and_tells_its_nic() {
    use crate::test_log::{capture_at, undecided};
    undecided();
    let dir = tempfile::tempdir().unwrap();
    let device = device_at(dir.path());
    let media = media_on(&device, Arc::new(Unready));
    let records = Records::default();
    let (mut driver, _answers, _changes) = driver_of(&media);
    driver.set_nic(|_| Some(0));
    driver.set_leg_read(fake_read);
    let log = capture_at(tracing::Level::INFO, || driver.tick(&records));
    assert_eq!(*ASKED.lock().unwrap(), Some(media.ip));
    let told = log
        .lines()
        .filter(|l| l.contains("the Dante leg rides a NIC"))
        .count();
    assert_eq!(told, 1, "{log}");
    assert!(log.contains("nic=\"test0\""), "{log}");
    // A minute has not passed: no window, nothing shown yet.
    assert_eq!(media.leg_load.get(), None);
}
