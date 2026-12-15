// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #609: the daemon's tick checks the leg's filter on the device's
//! address once a minute, and the status shows the verdict.

use super::*;
use crate::host::leg_filter::Verdict;

/// The address the fake probe was asked for (only this test sets it).
static PROBED: Mutex<Option<Ipv4Addr>> = Mutex::new(None);

fn refused(ip: Ipv4Addr) -> crate::host::leg_filter::Probed {
    *PROBED.lock().unwrap() = Some(ip);
    Ok(Err(std::io::Error::from(
        std::io::ErrorKind::PermissionDenied,
    )))
}

fn went(_ip: Ipv4Addr) -> crate::host::leg_filter::Probed {
    Ok(Ok(0))
}

#[tokio::test(flavor = "current_thread")]
async fn the_tick_probes_the_leg_of_our_address_and_the_status_shows_it() {
    use crate::test_log::{capture_at, undecided};
    undecided();
    let dir = tempfile::tempdir().unwrap();
    let device = device_at(dir.path());
    let media = media_on(&device, Arc::new(Unready));
    let records = Records::default();
    let (mut driver, _answers, _changes) = driver_of(&media);
    driver.set_nic(|_| Some(0));
    // Not a checked device (loopback, a one-leg PC): no probe, no key.
    driver.set_filter_probe(|_| panic!("probed a device that does not check its leg"));
    driver.tick(&records);
    assert!(!crate::ctl::status(&media).contains("leg_filter"));
    // A two-leg PC's device: the first tick probes and the status says so.
    let (mut driver, _answers, _changes) = driver_of(&media);
    driver.set_nic(|_| Some(0));
    media.leg_filter.set_checked(true);
    driver.set_filter_probe(refused);
    let log = capture_at(tracing::Level::INFO, || driver.tick(&records));
    assert_eq!(*PROBED.lock().unwrap(), Some(media.ip));
    assert_eq!(media.leg_filter.last(), Some(Verdict::Filtered));
    assert!(log.contains("refuses non-Dante traffic"), "{log}");
    assert!(
        crate::ctl::status(&media).contains("\"leg_filter\":\"filtered\""),
        "{}",
        crate::ctl::status(&media)
    );
    // A new driver on an open leg: the status turns to open, and warns.
    let (mut driver, _answers, _changes) = driver_of(&media);
    driver.set_nic(|_| Some(0));
    driver.set_filter_probe(went);
    let log = capture_at(tracing::Level::INFO, || driver.tick(&records));
    assert!(log.contains("no working filter"), "{log}");
    assert!(crate::ctl::status(&media).contains("\"leg_filter\":\"open\""));
}
