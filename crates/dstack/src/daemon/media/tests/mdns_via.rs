// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #612: the status says where the device's mDNS runs, and the
//! daemon's tick warns once on each change off the PC's hub.

use std::sync::atomic::AtomicBool;

use super::*;
use crate::announce::link::{DOWN, PROCESS};

#[tokio::test(flavor = "current_thread")]
async fn the_status_shows_the_mdns_via_and_the_tick_warns_while_not_the_hub() {
    use crate::test_log::{capture_warnings, undecided};
    undecided();
    let dir = tempfile::tempdir().unwrap();
    let device = device_at(dir.path());
    let media = media_on(&device, Arc::new(Unready));
    let records = Records::default();
    // Before the start: no key, no warning even when due.
    let (mut driver, _answers, _changes) = driver_of(&media);
    driver.set_nic(|_| Some(0));
    driver.arm_via();
    let log = capture_warnings(|| driver.tick(&records));
    assert!(!log.contains("mDNS"), "{log}");
    assert!(!crate::ctl::status(&media).contains("mdns_via"));
    // The process's own daemon: the key, and the warning when due.
    media.mdns_via.set_process();
    assert!(
        crate::ctl::status(&media).contains("\"mdns_via\":\"process\""),
        "{}",
        crate::ctl::status(&media)
    );
    driver.arm_via();
    let log = capture_warnings(|| driver.tick(&records));
    assert!(log.contains(PROCESS), "{log}");
    // Never repeated while it stays.
    let log = capture_warnings(|| driver.tick(&records));
    assert!(!log.contains(PROCESS), "{log}");
    // A record announced under another name (dstack #680), while it is.
    let names = Arc::new(crate::announce::names::Names::default());
    media.mdns_via.set_names(Arc::clone(&names));
    assert!(!crate::ctl::status(&media).contains("mdns_renamed"));
    let r = |record: &str| crate::announce::names::Renamed {
        record: record.into(),
        now: "b".into(),
        by: "c".into(),
    };
    names.replace(vec![r("a"), r("d")]);
    let status = crate::ctl::status(&media);
    assert!(
        status.contains(
            "\"mdns_renamed\":[{\"record\":\"a\",\"now\":\"b\",\"by\":\"c\"},\
             {\"record\":\"d\",\"now\":\"b\",\"by\":\"c\"}]"
        ),
        "{status}"
    );
    // The hub, linked: no warning; its link down: the other one.
    let up = Arc::new(AtomicBool::new(true));
    media.mdns_via.set_hub(Arc::clone(&up));
    assert!(crate::ctl::status(&media).contains("\"mdns_via\":\"service\""));
    driver.arm_via();
    let log = capture_warnings(|| driver.tick(&records));
    assert!(!log.contains("mDNS"), "{log}");
    up.store(false, std::sync::atomic::Ordering::Relaxed);
    assert!(crate::ctl::status(&media).contains("\"mdns_via\":\"service_down\""));
    driver.arm_via();
    let log = capture_warnings(|| driver.tick(&records));
    assert!(log.contains(DOWN), "{log}");
}
