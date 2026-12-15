// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use super::*;
use crate::test_log::{capture_at, undecided};

fn refused() -> io::Result<usize> {
    Err(io::Error::from(io::ErrorKind::PermissionDenied))
}

fn went() -> io::Result<usize> {
    Ok(0)
}

fn unroutable() -> io::Result<usize> {
    Err(io::Error::from(io::ErrorKind::NetworkUnreachable))
}

#[test]
fn a_refused_send_is_a_working_filter_a_sent_one_none() {
    assert_eq!(verdict(&refused()), Verdict::Filtered);
    // Linux's EPERM and Windows' WSAEACCES read as PermissionDenied.
    #[cfg(unix)]
    assert_eq!(
        verdict(&Err(io::Error::from_raw_os_error(1))),
        Verdict::Filtered
    );
    #[cfg(windows)]
    assert_eq!(
        verdict(&Err(io::Error::from_raw_os_error(10013))),
        Verdict::Filtered
    );
    assert_eq!(verdict(&went()), Verdict::Open);
    assert_eq!(verdict(&Ok(1)), Verdict::Open);
    assert_eq!(verdict(&unroutable()), Verdict::Unknown);
    assert_eq!(
        [Verdict::Filtered, Verdict::Open, Verdict::Unknown].map(Verdict::word),
        ["filtered", "open", "unknown"]
    );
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
    let got = w.watch(0, || panic!("probed without a leg to check"), &shown);
    assert_eq!(got, None);
    assert_eq!(shown.last(), None);
    // Checked, then no longer (a checked state is never kept stale).
    shown.set_checked(true);
    assert_eq!(w.watch(0, refused, &shown), Some(Verdict::Filtered));
    shown.set_checked(false);
    assert_eq!(w.watch(EVERY_NS, refused, &shown), None);
    assert_eq!(shown.last(), None);
}

#[test]
fn the_check_runs_once_a_minute() {
    let shown = Shown::default();
    shown.set_checked(true);
    let mut w = FilterWatch::new();
    assert_eq!(w.watch(5, refused, &shown), Some(Verdict::Filtered));
    assert_eq!(
        w.watch(5 + EVERY_NS - 1, || panic!("probed early"), &shown),
        None
    );
    assert_eq!(w.watch(5 + EVERY_NS, went, &shown), Some(Verdict::Open));
    assert_eq!(shown.last(), Some(Verdict::Open));
}

#[test]
fn each_change_is_logged_once_the_open_leg_a_warn() {
    undecided();
    let shown = Shown::default();
    shown.set_checked(true);
    let mut w = FilterWatch::new();
    let mut t = 0;
    let mut step = |probe: fn() -> io::Result<usize>| {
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
    let unknown = step(unroutable);
    assert!(
        unknown.contains("WARN") && unknown.contains("could not be checked"),
        "{unknown}"
    );
    assert_eq!(shown.last(), Some(Verdict::Unknown));
}

#[test]
fn the_probe_sends_from_an_address_with_no_filter() {
    // Loopback has no Dante-leg filter: the empty datagram goes out (or the
    // OS gives no multicast route there: not a refusal either way).
    let v = verdict(&probe(Ipv4Addr::LOCALHOST));
    assert_ne!(v, Verdict::Filtered, "{v:?}");
}
