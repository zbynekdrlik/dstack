// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::Ordering;

use super::fixture::{TestDevice, TestRing, attached, tables};
use super::ioctl::{
    IOCTL_RX_CLOSE, IOCTL_RX_MATCH, IOCTL_RX_OPEN, IOCTL_RX_STATUS, Step, code, fallback_of,
    match_table, open_input, opened,
};
use super::*;

fn pair(last: u8, port: u16) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::new(239, 69, 0, last), port)
}

fn dest(generation: u64, pairs: &[SocketAddrV4]) -> RxDestinations {
    RxDestinations {
        generation,
        pairs: pairs.to_vec(),
    }
}

fn active_of(s: &Shared) -> Vec<SocketAddrV4> {
    let (_, w) = s.active().read().unwrap();
    active_pairs(&w).into_iter().flatten().collect()
}

#[test]
fn the_ioctl_codes_are_dasio_s() {
    // rxprobe.ps1: (0x17 << 16) | (2 << 14) | (n << 2), status with
    // FILE_ANY_ACCESS.
    assert_eq!(IOCTL_RX_OPEN, 0x0017_805C);
    assert_eq!(IOCTL_RX_MATCH, 0x0017_8060);
    assert_eq!(IOCTL_RX_CLOSE, 0x0017_8064);
    assert_eq!(IOCTL_RX_STATUS, 0x0017_0068);
    assert_eq!(ioctl::DEVICE_PATH, "\\\\.\\dasiopacer");
}

#[test]
fn the_open_asks_for_the_adapter_slots_and_mode_with_no_event() {
    let b = open_input(19, 4096, false);
    assert_eq!(&b[0..4], &19u32.to_le_bytes());
    assert_eq!(&b[4..8], &4096u32.to_le_bytes());
    assert_eq!(&b[8..12], &0u32.to_le_bytes());
    assert_eq!(&b[12..24], &[0u8; 12], "reserved and no event");
    let b = open_input(19, 64, true);
    assert_eq!(&b[8..12], &1u32.to_le_bytes(), "steal");
}

#[test]
fn only_a_whole_opened_reply_gives_the_mapping() {
    let mut out = [0u8; 16];
    out[0..8].copy_from_slice(&0x0000_7ff0_1234_0000u64.to_le_bytes());
    out[8..16].copy_from_slice(&8_392_704u64.to_le_bytes());
    assert_eq!(opened(&out), Some((0x0000_7ff0_1234_0000, 8_392_704)));
    // An older filter answers the code with success and no output.
    assert_eq!(opened(&[]), None);
    assert_eq!(opened(&out[..15]), None);
    assert_eq!(opened(&[0u8; 17]), None);
}

#[test]
fn the_match_table_holds_16_pairs_with_a_port_and_counts_the_rest() {
    let pairs: Vec<_> = (0..20).map(|k| pair(k, 4321)).collect();
    let t = match_table(&[], &pairs);
    assert_eq!(t.pairs(), &pairs[..16]);
    assert_eq!(t.left_out, 4);
    let (input, len) = t.input();
    assert_eq!(len, 8 + 16 * 8);
    assert_eq!(&input[0..8], &[16, 0, 0, 0, 0, 0, 0, 0]);
    // An entry: the address as on the wire, the port a little-endian
    // number, a zero reserved word.
    assert_eq!(&input[8..16], &[239, 69, 0, 0, 0xe1, 0x10, 0, 0]);
    let t = match_table(&[], &[pair(1, 0), pair(2, 5004)]);
    assert_eq!(
        t.pairs(),
        &[pair(2, 5004)],
        "port 0 is refused by the filter"
    );
    assert_eq!(t.left_out, 0);
    let (input, len) = t.input();
    assert_eq!(len, 16, "only the entries named");
    assert_eq!(&input[0..4], &1u32.to_le_bytes());
    let (input, len) = match_table(&[], &[]).input();
    assert_eq!((len, &input[0..8]), (8, &[0u8; 8][..]));
}

#[test]
fn each_windows_error_of_the_open_names_its_reason() {
    let at = |step, c| fallback_of(step, Some(c));
    assert_eq!(at(Step::Device, code::FILE_NOT_FOUND), Fallback::NoDevice);
    assert_eq!(at(Step::Device, code::PATH_NOT_FOUND), Fallback::NoDevice);
    assert_eq!(at(Step::Device, code::ACCESS_DENIED), Fallback::NoAccess);
    assert_eq!(at(Step::Open, code::ACCESS_DENIED), Fallback::NoAccess);
    assert_eq!(at(Step::Open, code::NOT_SUPPORTED), Fallback::SwitchOff);
    assert_eq!(at(Step::Open, code::NOT_FOUND), Fallback::NoAdapter);
    assert_eq!(at(Step::Open, code::NOT_READY), Fallback::NotReady);
    assert_eq!(
        at(Step::Open, code::NO_SYSTEM_RESOURCES),
        Fallback::NoRingFree
    );
    assert_eq!(
        at(Step::Open, code::INVALID_FUNCTION),
        Fallback::OlderFilter
    );
    // The open's codes mean nothing for the device's open, and the
    // other way round.
    assert_eq!(
        at(Step::Device, code::NOT_SUPPORTED),
        Fallback::Failed {
            step: Step::Device,
            code: 50
        }
    );
    assert_eq!(
        at(Step::Open, code::FILE_NOT_FOUND),
        Fallback::Failed {
            step: Step::Open,
            code: 2
        }
    );
    assert_eq!(
        fallback_of(Step::Open, None),
        Fallback::Failed {
            step: Step::Open,
            code: 0
        }
    );
}

#[test]
fn each_fallback_says_why_in_its_line() {
    let text = |f: Fallback| f.to_string();
    assert_eq!(
        text(Fallback::SwitchOff),
        "the filter's kernel RX is off (Parameters\\RxRingEnable missing or 0)"
    );
    assert_eq!(
        text(Fallback::NoDevice),
        "no dasiopacer filter on this PC (no \\\\.\\dasiopacer)"
    );
    assert_eq!(
        text(Fallback::OlderFilter),
        "an older dasiopacer filter: no kernel RX (RX_OPEN answered nothing)"
    );
    assert_eq!(
        text(Fallback::WrongLayout(LayoutError::Version(2))),
        "the filter's ring is not layout version 1: layout version 2, this reader reads 1"
    );
    assert_eq!(
        text(Fallback::NoAdapter),
        "no adapter with the device's address under the filter (no such IfIndex)"
    );
    assert_eq!(
        text(Fallback::Failed {
            step: Step::Open,
            code: 87
        }),
        "RX_OPEN failed with Windows error 87"
    );
    assert_eq!(
        text(Fallback::Failed {
            step: Step::Device,
            code: 31
        }),
        "opening \\\\.\\dasiopacer failed with Windows error 31"
    );
    for f in [
        Fallback::NotWindows,
        Fallback::RxThreadWrites,
        Fallback::NoAccess,
        Fallback::NotReady,
        Fallback::NoRingFree,
    ] {
        assert!(!text(f).is_empty());
    }
    // Every PC today: no filter or the switch off, an INFO line, and an app
    // without elevation on a PC with the filter; anything else a WARN.
    for f in [
        Fallback::NotWindows,
        Fallback::RxThreadWrites,
        Fallback::NoDevice,
        Fallback::NoAccess,
        Fallback::SwitchOff,
    ] {
        assert!(f.expected(), "{f}");
    }
    for f in [
        Fallback::OlderFilter,
        Fallback::WrongLayout(LayoutError::Magic(0)),
        Fallback::NoAdapter,
        Fallback::NotReady,
        Fallback::NoRingFree,
        Fallback::Failed {
            step: Step::Open,
            code: 1,
        },
    ] {
        assert!(!f.expected(), "{f}");
    }
}

#[test]
fn the_reason_is_logged_once_at_its_level_and_never_off_windows() {
    crate::test_log::undecided();
    let s = Shared::default();
    let log = crate::test_log::capture_at(tracing::Level::INFO, || {
        s.not_used(Fallback::SwitchOff);
        s.not_used(Fallback::SwitchOff);
        s.not_used(Fallback::NoAccess);
    });
    assert_eq!(log.matches("RX kernel ring not used").count(), 1, "{log}");
    assert!(log.contains("RxRingEnable missing or 0"), "{log}");
    assert!(log.contains("INFO"), "{log}");
    assert_eq!(s.fallback(), Some(Fallback::SwitchOff), "the first holds");
    let s = Shared::default();
    let log = crate::test_log::capture_warnings(|| s.not_used(Fallback::NoAdapter));
    assert_eq!(log.matches("RX kernel ring not used").count(), 1, "{log}");
    assert!(log.contains("no such IfIndex"), "{log}");
    let s = Shared::default();
    let log =
        crate::test_log::capture_at(tracing::Level::DEBUG, || s.not_used(Fallback::NotWindows));
    assert!(!log.contains("RX kernel ring"), "{log}");
    assert_eq!(s.fallback(), Some(Fallback::NotWindows));
    assert!(s.view().is_none());
    assert!(!s.ring_slot(0));
}

#[test]
fn the_ring_in_use_is_logged_with_its_adapter_slots_and_mode() {
    crate::test_log::undecided();
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let s = Shared::default();
    let log = crate::test_log::capture_at(tracing::Level::INFO, || {
        assert!(s.attach(attached(&ring, &device)));
    });
    assert!(log.contains("RX kernel ring in use"), "{log}");
    assert!(log.contains("if_index=7 slots=64 mode=\"copy\""), "{log}");
    assert!(!s.attach(attached(&ring, &device)), "one ring");
    let v = s.view().unwrap();
    assert_eq!(v.info.slots, 64);
    assert_eq!((v.matches, v.packets, v.detached), (0, 0, false));
    s.counts.detached.store(true, Ordering::Relaxed);
    assert!(s.view().unwrap().detached);
}

#[test]
fn the_match_table_follows_newer_destinations_only() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let s = Shared::default();
    // No ring: nothing to program.
    s.program(&dest(1, &[pair(1, 4321)]));
    assert!(tables(&device).is_empty());
    assert!(s.attach(attached(&ring, &device)));
    s.program(&dest(1, &[pair(1, 4321), pair(2, 4321)]));
    assert_eq!(tables(&device), vec![vec![pair(1, 4321), pair(2, 4321)]]);
    assert_eq!(active_of(&s), vec![pair(1, 4321), pair(2, 4321)]);
    assert_eq!(s.view().unwrap().matches, 2);
    // The same generation again, or an older one: nothing sent.
    s.program(&dest(1, &[pair(3, 4321)]));
    s.program(&dest(0, &[]));
    assert_eq!(tables(&device).len(), 1);
    s.program(&dest(2, &[pair(2, 4321), pair(3, 4321)]));
    assert_eq!(tables(&device)[1], vec![pair(2, 4321), pair(3, 4321)]);
    assert_eq!(active_of(&s), vec![pair(2, 4321), pair(3, 4321)]);
}

#[test]
fn a_refused_table_leaves_only_the_pairs_both_tables_hold() {
    crate::test_log::undecided();
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let s = Shared::default();
    assert!(s.attach(attached(&ring, &device)));
    s.program(&dest(1, &[pair(1, 4321), pair(2, 4321)]));
    device
        .refuse
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let log =
        crate::test_log::capture_warnings(|| s.program(&dest(2, &[pair(2, 4321), pair(3, 4321)])));
    assert!(log.contains("the filter refused the match table"), "{log}");
    // The filter kept its old table (1, 2): of the new set only 2 is
    // copied, so only 2 reads the ring.
    assert_eq!(active_of(&s), vec![pair(2, 4321)]);
    // The refused generation is tried again.
    device
        .refuse
        .store(false, std::sync::atomic::Ordering::Relaxed);
    s.program(&dest(2, &[pair(2, 4321), pair(3, 4321)]));
    assert_eq!(active_of(&s), vec![pair(2, 4321), pair(3, 4321)]);
    assert_eq!(tables(&device).len(), 2);
}

#[test]
fn a_new_flow_never_evicts_a_running_one_from_the_table() {
    let running: Vec<_> = (1..=16).map(|k| pair(k, 4321)).collect();
    // A new pair that sorts before every running one.
    let mut wanted = vec![pair(0, 4321)];
    wanted.extend(&running);
    let t = match_table(&running, &wanted);
    assert_eq!(t.pairs(), &running[..]);
    assert_eq!(t.left_out, 1);
    // A pair gone frees its place for the new one, after the kept ones.
    let mut wanted: Vec<_> = running[1..].to_vec();
    wanted.insert(0, pair(0, 4321));
    let t = match_table(&running, &wanted);
    assert_eq!(&t.pairs()[..15], &running[1..]);
    assert_eq!(t.pairs()[15], pair(0, 4321));
    assert_eq!(t.left_out, 0);
    // Through the program: the filter keeps its 16.
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let s = Shared::default();
    assert!(s.attach(attached(&ring, &device)));
    s.program(&dest(1, &running));
    let mut all = vec![pair(0, 4321)];
    all.extend(&running);
    s.program(&dest(2, &all));
    assert_eq!(tables(&device)[1], running);
    assert_eq!(active_of(&s), running);
}

#[test]
fn the_writer_applies_a_set_only_once_it_read_it() {
    assert!(applied(IDLE, 7));
    assert!(!applied(ENTERING, 0));
    assert!(applied(8 + 1, 8));
    assert!(applied(10 + 1, 8));
    assert!(!applied(6 + 1, 8));
    let s = Shared::default();
    s.enter();
    assert!(!applied(s.writer.load(Ordering::SeqCst), 0), "entering");
    s.applying(Some(4));
    assert!(applied(s.writer.load(Ordering::SeqCst), 4));
    assert!(!applied(s.writer.load(Ordering::SeqCst), 6));
    // None read yet: no slot reads the ring, any narrowing is safe.
    s.applying(None);
    assert!(applied(s.writer.load(Ordering::SeqCst), u32::MAX));
    s.leave();
    assert_eq!(s.writer.load(Ordering::SeqCst), IDLE);
}

#[test]
fn a_narrowed_table_waits_for_the_drain_that_read_the_wider_one() {
    // Review of #464: a drain that read the old set drops a leaving
    // slot's socket copies; the filter must still copy that pair until
    // the drain is done.
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let s = Shared::default();
    assert!(s.attach(attached(&ring, &device)));
    s.program(&dest(1, &[pair(1, 4321), pair(2, 4321)]));
    // A drain runs with that set.
    let (version, _) = s.enter().unwrap();
    s.applying(Some(version));
    std::thread::scope(|scope| {
        let narrowing = scope.spawn(|| s.program(&dest(2, &[pair(2, 4321)])));
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert_eq!(tables(&device).len(), 1, "the filter still copies pair 1");
        assert_eq!(active_of(&s), vec![pair(2, 4321)], "narrowed first");
        s.leave();
        narrowing.join().unwrap();
    });
    assert_eq!(tables(&device)[1], vec![pair(2, 4321)]);
    // A widening never waits: the filter copies the new pair before any
    // slot reads it.
    let (version, _) = s.enter().unwrap();
    s.applying(Some(version));
    s.program(&dest(3, &[pair(2, 4321), pair(3, 4321)]));
    assert_eq!(tables(&device).len(), 3);
    s.leave();
}

#[test]
fn a_drain_held_past_the_wait_is_warned_and_the_table_narrows() {
    crate::test_log::undecided();
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let s = Shared::default();
    assert!(s.attach(attached(&ring, &device)));
    s.program(&dest(1, &[pair(1, 4321), pair(2, 4321)]));
    let (version, _) = s.enter().unwrap();
    s.applying(Some(version));
    let start = std::time::Instant::now();
    let log = crate::test_log::capture_warnings(|| s.program(&dest(2, &[pair(2, 4321)])));
    assert!(start.elapsed() >= WRITER_WAIT);
    assert!(log.contains("a drain held the old match table"), "{log}");
    assert_eq!(tables(&device).len(), 2);
}

#[test]
fn more_destinations_than_the_table_holds_are_warned_and_left_to_their_sockets() {
    crate::test_log::undecided();
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let s = Shared::default();
    assert!(s.attach(attached(&ring, &device)));
    let pairs: Vec<_> = (0..18).map(|k| pair(k, 4321)).collect();
    let log = crate::test_log::capture_warnings(|| s.program(&dest(1, &pairs)));
    assert!(
        log.contains("more flow destinations than the filter's table holds"),
        "{log}"
    );
    assert!(log.contains("left_out=2"), "{log}");
    assert_eq!(active_of(&s), pairs[..16].to_vec());
    // 16 or fewer: no warning.
    let log = crate::test_log::capture_warnings(|| s.program(&dest(2, &pairs[..16])));
    assert!(!log.contains("more flow destinations"), "{log}");
}

#[test]
fn an_active_set_word_round_trips_and_zero_is_none() {
    let p = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 7), 29864);
    let w = active_words(&[p, pair(255, 65535)]);
    assert_eq!(
        active_pairs(&w)[..3],
        [Some(p), Some(pair(255, 65535)), None]
    );
    assert_eq!(word_pair(0), None);
    // The address 0.0.0.0 port 0 is a pair, not nothing.
    let zero = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0);
    assert_eq!(word_pair(pair_word(zero)), Some(zero));
    let want = if cfg!(windows) {
        Fallback::RxThreadWrites
    } else {
        Fallback::NotWindows
    };
    assert_eq!(thread_fallback(), want);
}
