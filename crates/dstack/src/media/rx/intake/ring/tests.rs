// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use std::net::{Ipv4Addr, SocketAddrV4};

use super::*;

fn group(last: u8) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::new(239, 69, 0, last), 4321)
}

#[test]
fn a_slot_reads_the_ring_only_for_a_destination_the_filter_holds_once() {
    let mut wanted = [None; MAX_FLOWS];
    wanted[0] = Some(group(1));
    wanted[3] = Some(group(2));
    wanted[5] = Some(group(1));
    wanted[7] = Some(group(9));
    let mut active = [None; MAX_MATCHES];
    active[0] = Some(group(2));
    active[4] = Some(group(1));
    let d = ring_dests(&wanted, &active);
    assert_eq!(d[0], Some(group(1)));
    assert_eq!(d[3], Some(group(2)));
    assert_eq!(d[5], None, "a second slot of one pair reads its socket");
    assert_eq!(d[7], None, "not in the filter's table");
    assert_eq!(d.iter().flatten().count(), 2);
    assert_eq!(ring_dests(&wanted, &[None; MAX_MATCHES]), [None; MAX_FLOWS]);
}

#[test]
fn a_slot_s_mode_follows_its_source_before_and_now() {
    assert_eq!(mode_of(false, false), Mode::Socket);
    assert_eq!(mode_of(true, true), Mode::Ring);
    assert_eq!(mode_of(false, true), Mode::ToRing);
    assert_eq!(mode_of(true, false), Mode::FromRing);
}

#[test]
fn a_packet_goes_to_the_slot_reading_its_destination_or_one_leaving_it() {
    let mut now = [None; MAX_FLOWS];
    now[2] = Some(group(1));
    now[31] = Some(group(2));
    let mut was = [None; MAX_FLOWS];
    was[2] = Some(group(1));
    was[4] = Some(group(3));
    was[6] = Some(group(5));
    let mut modes = [Mode::Socket; MAX_FLOWS];
    modes[2] = Mode::Ring;
    modes[31] = Mode::ToRing;
    modes[4] = Mode::FromRing;
    assert_eq!(route(&now, &was, &modes, group(1)), Some(2));
    assert_eq!(route(&now, &was, &modes, group(2)), Some(31));
    // Slot 4 leaves the ring this drain: its packets are read once more.
    assert_eq!(route(&now, &was, &modes, group(3)), Some(4));
    // Slot 6 read it before but is no longer leaving (a socket slot).
    assert_eq!(route(&now, &was, &modes, group(5)), None);
    assert_eq!(route(&now, &was, &modes, group(9)), None);
    // Same group, another port: another destination.
    let other = SocketAddrV4::new(*group(1).ip(), 4322);
    assert_eq!(route(&now, &was, &modes, other), None);
}

#[test]
fn the_arrival_is_the_wall_clock_less_the_age_on_the_ring_s_clock() {
    // 2.5 ms old on the interrupt clock.
    assert_eq!(
        arrival_ns(Some(1_000_000_000_000), 50_000, 25_000),
        Some(1_000_000_000_000 - 2_500_000)
    );
    // A stamp after now is no age.
    assert_eq!(arrival_ns(Some(7_000), 10, 20), Some(7_000));
    // Never before 1970.
    assert_eq!(arrival_ns(Some(5), 1_000, 0), Some(0));
    assert_eq!(arrival_ns(None, 1_000, 0), None);
}
