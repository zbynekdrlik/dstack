// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #609: the daemon's tick checks the leg's filter on the device's
//! address once a minute, and the status shows the verdict.

use super::*;
use crate::host::leg_filter::group::{self, tests as samples};
use crate::host::leg_filter::{Look, Verdict};

/// The address the fake probe was asked for (only this test sets it).
static PROBED: Mutex<Option<Ipv4Addr>> = Mutex::new(None);

fn refused(ip: Ipv4Addr) -> Look {
    *PROBED.lock().unwrap() = Some(ip);
    Look::of_probe(&Ok(Err(std::io::Error::from(
        std::io::ErrorKind::PermissionDenied,
    ))))
}

fn went(_ip: Ipv4Addr) -> Look {
    Look::of_probe(&Ok(Ok(0)))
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
    driver.set_filter_check(|_| panic!("probed a device that does not check its leg"));
    driver.tick(&records);
    assert!(!crate::ctl::status(&media).contains("leg_filter"));
    // A two-leg PC's device: the first tick probes and the status says so.
    let (mut driver, _answers, _changes) = driver_of(&media);
    driver.set_nic(|_| Some(0));
    media.leg_filter.set_checked(true);
    driver.set_filter_check(refused);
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
    driver.set_filter_check(went);
    let log = capture_at(tracing::Level::INFO, || driver.tick(&records));
    assert!(log.contains("no working filter"), "{log}");
    assert!(log.contains("left the leg"), "{log}");
    assert!(crate::ctl::status(&media).contains("\"leg_filter\":\"open\""));
}

/// A Windows device's check: the store as read on a PC with the group.
fn windows_filtered(_ip: Ipv4Addr) -> Look {
    group::look(&samples::healthy(), samples::ADAPTER)
}

/// The same store with the group's `UDP out` rule disabled by hand.
fn windows_rule_off(_ip: Ipv4Addr) -> Look {
    let rules = samples::STORE
        .iter()
        .map(|s| {
            if s.contains("Name=dstack Dante leg: UDP out|") {
                s.replace("Active=TRUE", "Active=FALSE")
            } else {
                s.to_string()
            }
        })
        .collect();
    group::look(
        &Ok(group::Read {
            rules,
            profiles: samples::profiles_on(),
        }),
        samples::ADAPTER,
    )
}

/// The store unreadable (access refused).
fn windows_unreadable(_ip: Ipv4Addr) -> Look {
    group::look(
        &Err("FirewallRules cannot be opened (5)".to_string()),
        samples::ADAPTER,
    )
}

/// The Windows check rides the same tick, status key and ARC TXT key as
/// Linux's probe: `filtered` shows in the status and adds no TXT key; a
/// disabled rule is `open` in both, with the rule named in the warning,
/// once a second read agrees; an unreadable store is `unknown`.
#[tokio::test(flavor = "current_thread")]
async fn a_windows_store_s_verdict_reaches_the_status_and_the_arc_record() {
    use crate::test_log::{capture_at, undecided};
    undecided();
    let dir = tempfile::tempdir().unwrap();
    let device = device_at(dir.path());
    let media = media_on(&device, Arc::new(Unready));
    let records = Records::default();
    media.leg_filter.set_checked(true);
    let txt = |media: &Media| crate::daemon::states_of(media).txt();

    let (mut driver, _answers, _changes) = driver_of(&media);
    driver.set_nic(|_| Some(0));
    driver.set_filter_check(windows_filtered);
    let log = capture_at(tracing::Level::INFO, || driver.tick(&records));
    assert!(log.contains("12 rules"), "{log}");
    assert!(crate::ctl::status(&media).contains("\"leg_filter\":\"filtered\""));
    assert!(
        !txt(&media)
            .iter()
            .any(|t| t.starts_with("dstack_leg_filter")),
        "{:?}",
        txt(&media)
    );

    // A disabled rule: the first read is held (INFO, the status and the
    // record unchanged), the second agreeing read reports it.
    let (mut driver, _answers, _changes) = driver_of(&media);
    driver.set_nic(|_| Some(0));
    driver.set_filter_check(windows_rule_off);
    let log = capture_at(tracing::Level::INFO, || driver.tick(&records));
    assert!(
        log.contains("reads open once") && !log.contains("WARN"),
        "{log}"
    );
    assert!(crate::ctl::status(&media).contains("\"leg_filter\":\"filtered\""));
    assert!(
        !txt(&media)
            .iter()
            .any(|t| t.starts_with("dstack_leg_filter"))
    );
    driver.rearm_filter();
    let log = capture_at(tracing::Level::INFO, || driver.tick(&records));
    assert!(
        log.contains("WARN") && log.contains("no working filter"),
        "{log}"
    );
    assert!(
        log.contains("'dstack Dante leg: UDP out' is disabled"),
        "{log}"
    );
    assert!(crate::ctl::status(&media).contains("\"leg_filter\":\"open\""));
    assert!(txt(&media).contains(&"dstack_leg_filter=open".to_string()));

    // An unreadable store, twice: unknown.
    driver.set_filter_check(windows_unreadable);
    driver.rearm_filter();
    driver.tick(&records);
    assert!(crate::ctl::status(&media).contains("\"leg_filter\":\"open\""));
    driver.rearm_filter();
    let log = capture_at(tracing::Level::INFO, || driver.tick(&records));
    assert!(log.contains("could not be checked"), "{log}");
    assert!(crate::ctl::status(&media).contains("\"leg_filter\":\"unknown\""));
    assert!(txt(&media).contains(&"dstack_leg_filter=unknown".to_string()));
}
