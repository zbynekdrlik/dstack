// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use std::net::UdpSocket;
use std::time::Duration;

use super::*;
use crate::test_log::{capture_at, undecided};

fn refused_send() -> Probed {
    Ok(Err(io::Error::from(io::ErrorKind::PermissionDenied)))
}

fn went_out() -> Probed {
    Ok(Ok(0))
}

fn unroutable() -> Probed {
    Ok(Err(io::Error::from(io::ErrorKind::NetworkUnreachable)))
}

/// A setup refused (a sandboxed process may not open the socket).
fn sandboxed_setup() -> Probed {
    Err(io::Error::from(io::ErrorKind::PermissionDenied))
}

/// The watch's checks: the looks of those probes.
fn refused() -> Look {
    Look::of_probe(&refused_send())
}

fn went() -> Look {
    Look::of_probe(&went_out())
}

fn sandboxed() -> Look {
    Look::of_probe(&sandboxed_setup())
}

#[test]
fn only_a_refused_send_is_a_working_filter() {
    assert_eq!(verdict(&refused_send()), Verdict::Filtered);
    // Linux's EPERM reads as PermissionDenied.
    #[cfg(unix)]
    assert_eq!(
        verdict(&Ok(Err(io::Error::from_raw_os_error(1)))),
        Verdict::Filtered
    );
    assert_eq!(verdict(&went_out()), Verdict::Open);
    assert_eq!(verdict(&Ok(Ok(1))), Verdict::Open);
    assert_eq!(verdict(&unroutable()), Verdict::Unknown);
    // A setup refusal is no filter's work: not known (the review of #611).
    assert_eq!(verdict(&sandboxed_setup()), Verdict::Unknown);
    assert_eq!(
        [Verdict::Filtered, Verdict::Open, Verdict::Unknown].map(Verdict::word),
        ["filtered", "open", "unknown"]
    );
}

#[test]
fn a_probe_s_look_names_its_outcome() {
    assert_eq!(refused().verdict, Verdict::Filtered);
    assert!(refused().why.contains("was refused"), "{}", refused().why);
    assert_eq!(went().verdict, Verdict::Open);
    assert_eq!(
        went().why,
        "a datagram to 224.0.0.250:9 (no Dante port) left the leg"
    );
    let unroutable = Look::of_probe(&unroutable());
    assert_eq!(unroutable.verdict, Verdict::Unknown);
    assert!(unroutable.why.starts_with("the probe's send failed: "));
    assert_eq!(sandboxed().verdict, Verdict::Unknown);
    assert!(
        sandboxed()
            .why
            .starts_with("the probe's socket could not be set up: ")
    );
}

#[test]
fn linux_and_windows_check_their_legs() {
    #[cfg(any(target_os = "linux", windows))]
    const _: () = assert!(OS_CHECKS);
    // A two-leg PC's device here checks, on Windows too since v0.6.305.
    let lan = Ipv4Addr::new(192, 0, 2, 7);
    assert_eq!(
        checks_leg(Ipv4Addr::UNSPECIFIED, lan, OS_CHECKS),
        cfg!(any(target_os = "linux", windows))
    );
}

#[test]
fn only_a_two_leg_device_off_loopback_checks() {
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
    // An OS with no check (neither Linux nor Windows).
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
    let mut step = |probe: fn() -> Look| {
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

/// A Windows store look: `v` to be confirmed by the next check.
fn store_look(v: Verdict) -> Look {
    Look::new(v, format!("store reads {}", v.word())).confirmed_by_the_next()
}

#[test]
fn a_verdict_to_confirm_is_shown_only_once_the_next_check_agrees() {
    undecided();
    let shown = Shown::default();
    shown.set_checked(true);
    let mut w = FilterWatch::armed();
    let filtered = || Look::new(Verdict::Filtered, "the group is whole");
    let open = || store_look(Verdict::Open);
    let unknown = || store_look(Verdict::Unknown);
    let mut t = 0;
    let mut step = |check: &dyn Fn() -> Look| {
        let at = t;
        t += EVERY_NS;
        let mut got = None;
        let log = capture_at(tracing::Level::INFO, || {
            got = w.watch(at, check, &shown);
        });
        (got, log)
    };
    assert_eq!(step(&filtered).0, Some(Verdict::Filtered));
    // One open read (a reinstall read half way): held, logged at INFO, the
    // status still filtered.
    let (got, log) = step(&open);
    assert_eq!(got, None);
    assert!(
        log.contains("reads open once") && !log.contains("WARN"),
        "{log}"
    );
    assert_eq!(shown.last(), Some(Verdict::Filtered));
    // The next read is filtered again: never reported, no WARN.
    let (got, log) = step(&filtered);
    assert_eq!(got, Some(Verdict::Filtered));
    assert!(log.is_empty(), "{log}");
    // Open twice in a row: reported (WARN) at the second.
    assert_eq!(step(&open).0, None);
    let (got, log) = step(&open);
    assert_eq!(got, Some(Verdict::Open));
    assert!(log.contains("WARN") && log.contains(OPEN), "{log}");
    assert_eq!(shown.last(), Some(Verdict::Open));
    // Still open: shown at once (it is the verdict told), no new line.
    let (got, log) = step(&open);
    assert_eq!(got, Some(Verdict::Open));
    assert!(log.is_empty(), "{log}");
    // Open, then unknown, then unknown: each new verdict waits for its own
    // second read.
    assert_eq!(step(&unknown).0, None);
    assert_eq!(shown.last(), Some(Verdict::Open));
    assert_eq!(step(&unknown).0, Some(Verdict::Unknown));
    // A held verdict that the next check does not repeat is dropped: open,
    // unknown (shown), open held again.
    assert_eq!(step(&open).0, None);
    assert_eq!(step(&unknown).0, Some(Verdict::Unknown));
    assert_eq!(step(&open).0, None, "held anew, not carried from before");
    // A filtered read (never held) is shown at once.
    assert_eq!(step(&filtered).0, Some(Verdict::Filtered));
    // The first verdict ever, open: held too.
    let fresh = Shown::default();
    fresh.set_checked(true);
    let mut w = FilterWatch::armed();
    assert_eq!(w.watch(0, open, &fresh), None);
    assert_eq!(fresh.last(), None);
    assert_eq!(w.watch(EVERY_NS, open, &fresh), Some(Verdict::Open));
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

/// The leg moved to another address and the approved-programs filter
/// stayed on the old one, with every device still saying `filtered`
/// (resolume-snv, 22.12.2026).
#[test]
fn a_leg_that_is_not_the_one_dleg_installed_for_reads_open() {
    use crate::host::leg_allow::Leg;
    let now = Leg {
        ip: Ipv4Addr::new(192, 0, 2, 9),
        luid: 5,
    };
    let ports = || Look::new(Verdict::Filtered, "the group is on");
    // Not installed, or installed for this leg: the group's look alone.
    assert_eq!(with_allow(ports(), &Ok(None), now), ports());
    assert_eq!(
        with_allow(ports(), &Ok(Some("192.0.2.9 5\r\n".into())), now),
        ports()
    );

    // Another address, another interface.
    for (text, was) in [
        ("192.0.2.7 5", "192.0.2.7 (interface 5)"),
        ("192.0.2.9 6", "192.0.2.9 (interface 6)"),
    ] {
        let look = with_allow(ports(), &Ok(Some(text.into())), now);
        assert_eq!(look.verdict, Verdict::Open);
        assert!(
            look.confirm,
            "read across an install: the next check agrees"
        );
        assert_eq!(
            look.why,
            format!(
                "dleg's approved-programs filter was installed for {was}, the leg is 192.0.2.9 (interface 5): run `dleg install --ip 192.0.2.9` again"
            )
        );
    }

    // Not readable: not known, never `filtered`.
    for (text, why) in [
        (
            Ok(Some("junk".to_string())),
            "the leg dleg installed for could not be read: 'junk'",
        ),
        (
            Err("locked".to_string()),
            "the leg dleg installed for could not be read: locked",
        ),
    ] {
        let look = with_allow(ports(), &text, now);
        assert_eq!((look.verdict, look.why.as_str()), (Verdict::Unknown, why));
        assert!(look.confirm);
    }

    // The worse of the two verdicts, both reasons.
    let group = |v| Look::new(v, "the group").confirmed_by_the_next();
    let moved = Ok(Some("192.0.2.7 5".to_string()));
    let locked = Err("locked".to_string());
    for (v, recorded, want) in [
        (Verdict::Open, &moved, Verdict::Open),
        (Verdict::Open, &locked, Verdict::Open),
        (Verdict::Unknown, &moved, Verdict::Open),
        (Verdict::Unknown, &locked, Verdict::Unknown),
    ] {
        let look = with_allow(group(v), recorded, now);
        assert_eq!(look.verdict, want);
        assert!(look.why.starts_with("the group; "), "{}", look.why);
        assert!(look.confirm);
    }
}
