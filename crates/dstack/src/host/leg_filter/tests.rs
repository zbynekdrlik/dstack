// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use std::net::UdpSocket;
use std::time::Duration;

use super::*;
use crate::test_log::{capture_at, undecided};

fn refused() -> Probed {
    Ok(Err(io::Error::from(io::ErrorKind::PermissionDenied)))
}

fn went() -> Probed {
    Ok(Ok(0))
}

fn unroutable() -> Probed {
    Ok(Err(io::Error::from(io::ErrorKind::NetworkUnreachable)))
}

/// A setup refused (a sandboxed process may not open the socket).
fn sandboxed() -> Probed {
    Err(io::Error::from(io::ErrorKind::PermissionDenied))
}

#[test]
fn only_a_refused_send_is_a_working_filter() {
    assert_eq!(verdict(&refused()), Verdict::Filtered);
    // Linux's EPERM reads as PermissionDenied.
    #[cfg(unix)]
    assert_eq!(
        verdict(&Ok(Err(io::Error::from_raw_os_error(1)))),
        Verdict::Filtered
    );
    assert_eq!(verdict(&went()), Verdict::Open);
    assert_eq!(verdict(&Ok(Ok(1))), Verdict::Open);
    assert_eq!(verdict(&unroutable()), Verdict::Unknown);
    // A setup refusal is no filter's work: not known (the review of #611).
    assert_eq!(verdict(&sandboxed()), Verdict::Unknown);
    assert_eq!(
        [Verdict::Filtered, Verdict::Open, Verdict::Unknown].map(Verdict::word),
        ["filtered", "open", "unknown"]
    );
}

#[test]
fn only_a_two_leg_linux_device_off_loopback_checks() {
    let lan = Ipv4Addr::new(192, 0, 2, 7);
    let gw = Ipv4Addr::new(192, 0, 2, 1);
    assert!(checks_leg(Ipv4Addr::UNSPECIFIED, lan, true));
    // A one-leg PC (its Dante interface holds the default route).
    assert!(!checks_leg(gw, lan, true));
    // A test run on loopback.
    assert!(!checks_leg(
        Ipv4Addr::UNSPECIFIED,
        Ipv4Addr::LOCALHOST,
        true
    ));
    // Windows drops a blocked datagram silently: no probe there.
    assert!(!checks_leg(Ipv4Addr::UNSPECIFIED, lan, false));
}

#[test]
fn the_probe_goes_to_a_group_on_no_dante_port() {
    assert!(PROBE_TO.ip().is_multicast());
    assert_eq!(PROBE_TO.ip().octets()[..3], [224, 0, 0]);
    assert_eq!(PROBE_TO.port(), 9);
}

#[test]
fn a_device_that_does_not_check_never_probes_and_shows_nothing() {
    let shown = Shown::default();
    let mut w = FilterWatch::new();
    assert!(!shown.checked());
    let none = |_| panic!("probed without a leg to check");
    assert_eq!(w.watch(0, || none(()), &shown), None);
    assert_eq!(w.watch(EVERY_NS, || none(()), &shown), None);
    assert_eq!(shown.last(), None);
    // Checked, then no longer (a checked state is never kept stale).
    shown.set_checked(true);
    assert_eq!(w.watch(2 * EVERY_NS, refused, &shown), None, "armed");
    assert_eq!(
        w.watch(3 * EVERY_NS, refused, &shown),
        Some(Verdict::Filtered)
    );
    shown.set_checked(false);
    assert_eq!(w.watch(4 * EVERY_NS, || none(()), &shown), None);
    assert_eq!(shown.last(), None);
    // Checked again: armed anew, the first probe a minute later.
    shown.set_checked(true);
    assert_eq!(w.watch(5 * EVERY_NS, || none(()), &shown), None);
    assert_eq!(w.watch(6 * EVERY_NS, went, &shown), Some(Verdict::Open));
}

#[test]
fn the_first_check_comes_a_minute_after_the_start_then_once_a_minute() {
    let shown = Shown::default();
    shown.set_checked(true);
    let mut w = FilterWatch::new();
    // A filter loaded just after the device (at boot) is never reported open.
    assert_eq!(w.watch(5, || panic!("probed at the start"), &shown), None);
    assert_eq!(shown.last(), None);
    assert_eq!(
        w.watch(5 + EVERY_NS - 1, || panic!("probed early"), &shown),
        None
    );
    assert_eq!(
        w.watch(5 + EVERY_NS, refused, &shown),
        Some(Verdict::Filtered)
    );
    assert_eq!(
        w.watch(5 + 2 * EVERY_NS - 1, || panic!("probed early"), &shown),
        None
    );
    assert_eq!(w.watch(5 + 2 * EVERY_NS, went, &shown), Some(Verdict::Open));
    assert_eq!(shown.last(), Some(Verdict::Open));
}

#[test]
fn each_change_is_logged_once_the_open_leg_a_warn() {
    undecided();
    let shown = Shown::default();
    shown.set_checked(true);
    let mut w = FilterWatch::new();
    assert_eq!(w.watch(0, refused, &shown), None, "armed");
    let mut t = EVERY_NS;
    let mut step = |probe: fn() -> Probed| {
        let at = t;
        t += EVERY_NS;
        capture_at(tracing::Level::INFO, || {
            w.watch(at, probe, &shown);
        })
    };
    let first = step(refused);
    assert!(first.contains("refuses non-Dante traffic"), "{first}");
    assert!(step(refused).is_empty(), "no line while nothing changes");
    let open = step(went);
    assert!(open.contains("WARN") && open.contains(OPEN), "{open}");
    assert!(step(went).is_empty(), "the open leg warned once");
    let back = step(refused);
    assert!(
        back.contains("works again") && !back.contains("WARN"),
        "{back}"
    );
    let unknown = step(sandboxed);
    assert!(
        unknown.contains("WARN") && unknown.contains("could not be checked"),
        "{unknown}"
    );
    assert_eq!(shown.last(), Some(Verdict::Unknown));
}

/// The probe's datagram is empty and leaves from the device's address
/// (a receiver of the test's own on loopback stands in for the group).
#[test]
fn the_probe_sends_an_empty_datagram_from_the_device_s_address() {
    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    rx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let std::net::SocketAddr::V4(to) = rx.local_addr().unwrap() else {
        unreachable!()
    };
    let probed = probe_to(Ipv4Addr::LOCALHOST, to);
    assert!(matches!(probed, Ok(Ok(0))), "{probed:?}");
    let mut buf = [0u8; 16];
    let (n, from) = rx.recv_from(&mut buf).unwrap();
    assert_eq!(n, 0);
    assert_eq!(from.ip(), std::net::IpAddr::V4(Ipv4Addr::LOCALHOST));
    // An address this host does not hold: the setup fails, not known.
    let away = probe_to(Ipv4Addr::new(192, 0, 2, 250), to);
    assert!(away.is_err(), "{away:?}");
    assert_eq!(verdict(&away), Verdict::Unknown);
}
