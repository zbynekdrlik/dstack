// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #703: a bound socket that hears nobody but itself.

use super::*;

const S: u64 = 1_000_000_000;

/// The looks at every 2 s from `from` to `to` (s), nothing else heard since
/// `other`, others answering our own question or not: what was asked, with
/// its second.
fn looks(
    w: &mut Watch,
    (from, to): (u64, u64),
    other: Option<u64>,
    answered: bool,
) -> Vec<(u64, Do)> {
    (from..=to)
        .step_by(2)
        .map(|s| (s, w.look(s * S, other, answered)))
        .filter(|(_, d)| *d != Do::Nothing)
        .collect()
}

/// dsg, 26.12.2026: others heard, then only its own datagrams, while
/// unicast works. Found after a minute and two rounds of asking, the socket
/// opened again, and again at most every 10 min; it ends with the first
/// datagram of another.
#[test]
fn a_socket_that_hears_only_itself_while_others_answer_is_opened_again() {
    let mut w = Watch::new(QUIET);
    let heard = Some(10 * S);
    assert_eq!(looks(&mut w, (0, 8), None, false), []);
    assert_eq!(looks(&mut w, (10, 68), heard, true), []);
    assert_eq!(
        looks(&mut w, (70, 78), heard, true),
        [
            (70, Do::AskGroup),
            (72, Do::AskEach),
            (74, Do::AskGroup),
            (76, Do::AskEach),
            (78, Do::Reopen(10 * S)),
        ]
    );
    // Still deaf: asked and opened again after 60, 120, 240, 480, 600,
    // 600 s (each round of asking takes 8 s more).
    let again: Vec<u64> = looks(&mut w, (80, 2700), heard, true)
        .into_iter()
        .filter(|(_, d)| *d == Do::Reopen(10 * S))
        .map(|(s, _)| s)
        .collect();
    assert_eq!(again, [146, 274, 522, 1010, 1618, 2226]);
    let back = Some(2701 * S);
    assert_eq!(w.look(2702 * S, back, false), Do::Hears(2692 * S));
    assert_eq!(w.look(2704 * S, back, false), Do::Nothing, "said once");
    // The next time starts at a minute again.
    let next = looks(&mut w, (2706, 2770), back, true);
    assert_eq!(next[0], (2762, Do::AskGroup));
    assert_eq!(next[4], (2770, Do::Reopen(2701 * S)));
}

/// A socket deaf from the start (the second card's link up at the boot).
#[test]
fn a_socket_that_never_heard_anybody_is_found_too() {
    let mut w = Watch::new(QUIET);
    let seen = looks(&mut w, (0, 68), None, true);
    assert_eq!(seen.last(), Some(&(68, Do::Reopen(0))));
}

/// A network with nobody else, and one that answers the group's question,
/// are not deafness: never opened again. One answered round alone neither.
#[test]
fn a_quiet_network_is_not_a_deaf_socket() {
    let mut w = Watch::new(QUIET);
    let seen = looks(&mut w, (0, 600), None, false);
    assert!(seen.len() >= 16, "{seen:?}");
    assert!(
        seen.iter()
            .all(|(_, d)| matches!(d, Do::AskGroup | Do::AskEach)),
        "{seen:?}"
    );
    let mut w = Watch::new(QUIET);
    assert_eq!(w.look(60 * S, None, false), Do::AskGroup);
    assert_eq!(w.look(61 * S, Some(61 * S), false), Do::Nothing, "it hears");
    assert_eq!(w.look(120 * S, Some(61 * S), false), Do::Nothing);
    let mut w = Watch::new(QUIET);
    assert_eq!(looks(&mut w, (0, 62), None, true).len(), 2);
    assert_eq!(w.look(64 * S, None, true), Do::AskGroup, "one round");
    assert_eq!(w.look(66 * S, None, true), Do::AskEach);
    assert_eq!(
        w.look(68 * S, None, false),
        Do::Nothing,
        "not twice in a row"
    );
    assert_eq!(looks(&mut w, (70, 126), None, true), []);
}

/// Only another address's datagram counts as heard.
#[test]
fn its_own_datagrams_are_not_others() {
    let ip = Ipv4Addr::new(192, 0, 2, 1);
    let h = Hearing::new(ip);
    h.heard(SocketAddr::from((ip, 5353)));
    assert_eq!(h.other.load(Ordering::Relaxed), 0);
    h.heard(SocketAddr::from(([192, 0, 2, 2], 5353)));
    assert!(h.other.load(Ordering::Relaxed) > 0);
    assert_eq!(h.deaf_s(), None);
    assert_eq!(Hearing::deaf_for(ip, 75).deaf_s(), Some(75));
}

/// The runner's own part: a socket not opened again is warned about and
/// shown deaf all the same, the first other datagram ends that with one
/// line, and the question's socket is not kept past its answers.
#[test]
fn a_failed_reopen_is_warned_about_and_the_first_other_datagram_ends_it() {
    let ip = Ipv4Addr::LOCALHOST;
    let other = Ipv4Addr::new(192, 0, 2, 2);
    let h = Hearing::new(ip);
    // Asks after 30 ms, the answers waited for 1 ms.
    let mut r = Runner::new(ip, Duration::from_millis(30));
    let (mut tries, mut opened) = (0, false);
    let deadline = Instant::now() + Duration::from_secs(10);
    let warns = crate::test_log::capture_warnings(|| {
        while tries == 0 {
            assert!(Instant::now() < deadline, "never opened again");
            opened |= r.look(
                &h,
                || Err("queue full".into()),
                || {
                    tries += 1;
                    Err("bind refused".into())
                },
            );
            if let Some(p) = r.probe.as_mut() {
                p.by = Some(other);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    assert!(!opened, "not opened");
    assert!(r.probe.is_none(), "the question's socket is closed");
    assert!(h.deaf_s().is_some());
    assert_eq!(warns.matches("was not opened again").count(), 1, "{warns}");
    assert!(warns.contains("bind refused"), "{warns}");
    assert!(warns.contains("quiet_s=0"), "{warns}");
    assert!(warns.contains("192.0.2.2"), "{warns}");
    h.heard(SocketAddr::from((other, 5353)));
    let lines = crate::test_log::capture_at(tracing::Level::INFO, || {
        assert!(!r.look(&h, || Ok(()), || Err("not asked".into())));
    });
    assert_eq!(lines.matches(HEARS).count(), 1, "{lines}");
    assert_eq!(h.deaf_s(), None);
}

/// Only an answer to the probe's own question from another address counts.
#[test]
fn the_probe_takes_an_answer_to_its_question_from_another_address_only() {
    let ip = Ipv4Addr::LOCALHOST;
    let other = Ipv4Addr::new(127, 0, 0, 2);
    let mut p = Probe {
        sock: UdpSocket::bind((ip, 0)).unwrap(),
        ip,
        by: None,
    };
    let to = p.sock.local_addr().unwrap();
    let [a, b] = ID.to_be_bytes();
    let (own, others) = (
        UdpSocket::bind((ip, 0)).unwrap(),
        UdpSocket::bind((other, 0)).unwrap(),
    );
    own.send_to(&[a, b, 0x84, 0], to).unwrap();
    others.send_to(&[a, b, 0, 0], to).unwrap();
    others.send_to(&[b, a, 0x84, 0], to).unwrap();
    others.send_to(&[a, b], to).unwrap();
    // The last of these is read once nothing is left on the socket.
    for _ in 0..20 {
        p.read();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(p.by, None);
    others.send_to(&[a, b, 0x80, 0], to).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while p.by.is_none() && Instant::now() < deadline {
        p.read();
    }
    assert_eq!(p.by, Some(other));
}
