// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! After the filter detached the kernel RX ring (dstack #464): the control
//! side closes its handle once no reader is in the mapping, and opens a
//! ring again at growing waits, in both writers' claims, with no packet
//! lost or placed twice at either.

use std::rc::Rc;

use super::*;
use crate::media::rx::intake::ring::AFTER_HEAD;
use crate::media::rx::kring::Fallback;
use crate::media::rx::kring::fixture::{TestDevice, TestRing, attached, set_clock, tables};
use crate::media::rx::kring::layout::MAX_SLOTS;
use crate::media::rx::split::{ASK, GIVEN, RING, THREAD};

/// Ten years of a grandmaster's uptime, as a position.
const P0: u64 = 10 * 365 * 86_400 * RATE as u64;
/// The ring's clock at the drains, 100 ns.
const NOW_100NS: u64 = 50_000_000;
/// PTP now at every drain and pass.
const NOW: u64 = P0 + 160;
/// A second and a millisecond on the control side's clock, ns.
const SEC: u64 = 1_000_000_000;
const MS: u64 = 1_000_000;

fn sender() -> SocketAddrV4 {
    SocketAddrV4::new(LOOPBACK, 5004)
}

/// Slot 0's own address (its unicast flow comes there).
fn own(s: &RxShared) -> SocketAddrV4 {
    match slot_addr(s, 0) {
        SocketAddr::V4(a) => a,
        SocketAddr::V6(_) => unreachable!(),
    }
}

fn packet(k: u64) -> Vec<u8> {
    packet_at(P0 + 32 * k, 2, 32)
}

/// Whether every holder of `device`'s handle is gone: it is closed.
fn closed(device: &TestDevice) -> bool {
    Arc::strong_count(&device.refuse) == 1
}

/// A device with `ring` attached and one unicast flow in slot 0 (RX 0 and
/// 1), not claimed yet.
fn device_with(ring: &TestRing, device: &TestDevice) -> Arc<RxShared> {
    let s = shared(2);
    // The test's transmitter stands for another PC (`tests/local.rs`).
    s.set_local_addrs(&[]);
    s.attach_kernel_ring(attached(ring, device));
    publish(
        &s,
        &[(0, plan(LOOPBACK, 2, false, 1))],
        &[
            (0, RxRoute { flow: 0, slot: 0 }),
            (1, RxRoute { flow: 0, slot: 1 }),
        ],
    );
    set_clock(NOW_100NS);
    s
}

/// Packet `k` as the filter in copy mode gives it: into the ring, then up
/// to the socket.
fn copied(s: &RxShared, ring: &TestRing, t: &UdpSocket, k: u64) {
    ring.put_datagram(sender(), own(s), NOW_100NS, &packet(k));
    socket_only(s, t, k);
}

fn socket_only(s: &RxShared, t: &UdpSocket, k: u64) {
    t.send_to(&packet(k), slot_addr(s, 0)).unwrap();
}

/// RX 0 holds packets `0..n`, each placed once, none lost.
fn whole(s: &RxShared, n: u64) {
    let c = s.lane(0);
    assert_eq!(
        (c.packets, c.out_of_order, c.gaps, c.stray),
        (n, 0, 0, 0),
        "{c:?}"
    );
    let mut got = vec![0i32; 32 * n as usize];
    assert_eq!(s.rings()[0].read_at(P0, &mut got).holes, 0);
    for (f, v) in got.iter().enumerate() {
        assert_eq!(*v, value(P0 + f as u64, 0), "frame {f}");
    }
}

/// The normal profile: the pump writes every slot.
fn normal(ring: &TestRing, device: &TestDevice) -> (Arc<RxShared>, Intake) {
    let s = device_with(ring, device);
    let mut pump = s.pump_intake().unwrap();
    // The new flow's first drain (it empties its socket).
    drain(&mut pump);
    (s, pump)
}

fn drain(pump: &mut Intake) {
    pump.drain_into_rings(Some(ns_of(NOW, RATE)));
}

/// The low-latency profile: the pump and the RX thread split the slots.
fn low_latency(ring: &TestRing, device: &TestDevice) -> (Arc<RxShared>, Intake, Receiver) {
    let s = device_with(ring, device);
    let mut pump = s.ring_intake().expect("a ring: the pump's claim");
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    to_ring(&s, &mut pump, &mut rx);
    (s, pump, rx)
}

fn pass(s: &RxShared, rx: &mut Receiver) {
    // Twice, as `tests/split.rs` does (mio's Windows re-arm).
    for _ in 0..2 {
        rx.wait(Duration::from_millis(5)).unwrap();
    }
    rx.pass(Some(ns_of(NOW, RATE)), s.now_ns());
}

fn state(s: &RxShared) -> u8 {
    s.split.get().unwrap().state(0)
}

/// Slot 0 goes to the ring: asked, given, taken.
fn to_ring(s: &RxShared, pump: &mut Intake, rx: &mut Receiver) {
    drain(pump);
    assert_eq!(state(s), ASK);
    pass(s, rx);
    assert_eq!(state(s), GIVEN);
    drain(pump);
    assert_eq!(state(s), RING);
}

/// Detaches `ring`, lets the drain finish with it and the control side
/// close it at `at`.
fn detach_and_close(
    s: &RxShared,
    pump: &mut Intake,
    ring: &TestRing,
    device: &TestDevice,
    at: u64,
) {
    ring.detach();
    drain(pump);
    s.tend_kernel_ring(at);
    assert!(closed(device), "closed at the first look after the drain");
}

#[test]
fn a_detached_ring_s_handle_closes_once_the_drain_is_done_with_it() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut pump) = normal(&ring, &device);
    s.tend_kernel_ring(SEC);
    assert!(!closed(&device), "a ring in use stays open");
    let t = transmitter(LOOPBACK);
    copied(&s, &ring, &t, 0);
    ring.detach();
    socket_only(&s, &t, 1);
    settle();
    // The ring still holds a packet no drain read.
    s.tend_kernel_ring(2 * SEC);
    assert!(!closed(&device), "the drain has not read it once more");
    drain(&mut pump);
    s.tend_kernel_ring(2 * SEC + 250 * MS);
    assert!(closed(&device));
    // What the ring was stays in the status, with no pair in a table.
    let v = s.kernel_ring().unwrap();
    assert_eq!((v.detached, v.matches, v.info.slots), (true, 0, 64));
    // The flow goes on from its socket.
    socket_only(&s, &t, 2);
    settle();
    drain(&mut pump);
    whole(&s, 3);
}

#[test]
fn a_ring_is_never_closed_under_a_running_drain() {
    let ring = Rc::new(TestRing::new(64));
    let device = TestDevice::default();
    let (s, mut pump) = normal(&ring, &device);
    let (filter, control, handle) = (Rc::clone(&ring), Arc::clone(&s), device.clone());
    AFTER_HEAD.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || {
            // The drain holds the head and has the slots still to read; it
            // is held up there for long after the detach.
            filter.detach();
            for at in [1, 2, 3, 60] {
                control.tend_kernel_ring(at * SEC);
                assert!(
                    Arc::strong_count(&handle.refuse) > 2,
                    "open while the drain runs ({at} s)"
                );
            }
        }));
    });
    let t = transmitter(LOOPBACK);
    copied(&s, &ring, &t, 0);
    settle();
    drain(&mut pump);
    assert_eq!(s.lane(0).packets, 1, "the drain read its packet");
    s.tend_kernel_ring(61 * SEC);
    assert!(closed(&device), "closed once the drain is past it");
    drain(&mut pump);
    whole(&s, 1);
}

#[test]
fn a_detached_ring_no_drain_reads_closes_after_a_second() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut pump) = normal(&ring, &device);
    let t = transmitter(LOOPBACK);
    ring.put_datagram(sender(), own(&s), NOW_100NS, &packet(0));
    drain(&mut pump);
    assert_eq!(s.lane(0).packets, 1);
    // Packet 0's socket copy comes late; then the detach, and the app
    // drains no more for a while.
    socket_only(&s, &t, 0);
    ring.detach();
    socket_only(&s, &t, 1);
    settle();
    s.tend_kernel_ring(10 * SEC);
    s.tend_kernel_ring(11 * SEC - MS);
    assert!(!closed(&device), "a drain may still come");
    s.tend_kernel_ring(11 * SEC);
    assert!(closed(&device));
    // No drain said it left the ring: none is opened again for it.
    let (again, fresh) = (TestRing::new(64), TestDevice::default());
    s.kring.offer(Ok(attached(&again, &fresh)));
    s.tend_kernel_ring(100 * SEC);
    assert!(s.kring.offered(), "nobody would read it");
    // The next drain finds the ring gone: the socket's copy of what the
    // ring gave is dropped, the rest placed.
    drain(&mut pump);
    whole(&s, 2);
    let v = s.kernel_ring().unwrap();
    assert!(v.detached);
    assert_eq!(v.copies, 1);
    s.set_stamps(false);
    assert!(!s.stamped(0), "no ring stamps any more");
    s.tend_kernel_ring(101 * SEC);
    assert!(!s.kring.offered(), "now it is");
}

#[test]
fn a_ring_opened_again_is_programmed_and_read_with_nothing_lost_or_doubled() {
    crate::test_log::undecided();
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut pump) = normal(&ring, &device);
    let t = transmitter(LOOPBACK);
    copied(&s, &ring, &t, 0);
    settle();
    drain(&mut pump);
    detach_and_close(&s, &mut pump, &ring, &device, 10 * SEC);
    socket_only(&s, &t, 1);
    settle();
    drain(&mut pump);
    let (again, fresh) = (TestRing::new(MAX_SLOTS), TestDevice::default());
    s.kring.offer(Ok(attached(&again, &fresh)));
    s.tend_kernel_ring(15 * SEC - 1);
    assert!(s.kring.offered(), "not before the wait");
    let log = crate::test_log::capture_at(tracing::Level::INFO, || {
        s.tend_kernel_ring(15 * SEC);
    });
    assert!(!s.kring.offered());
    assert!(log.contains("RX kernel ring in use"), "{log}");
    assert_eq!(tables(&fresh), vec![vec![own(&s)]], "its own table");
    let v = s.kernel_ring().unwrap();
    assert_eq!((v.detached, v.matches), (false, 1));
    assert_eq!(v.info.slots, MAX_SLOTS);
    // Packet 2 was in the socket before the table, packet 3 in both.
    socket_only(&s, &t, 2);
    copied(&s, &again, &t, 3);
    settle();
    drain(&mut pump);
    // Then from the ring, its socket copies dropped.
    copied(&s, &again, &t, 4);
    settle();
    drain(&mut pump);
    whole(&s, 5);
    let v = s.kernel_ring().unwrap();
    assert_eq!((v.packets, v.copies, v.unrouted), (3, 3, 0));
    assert_eq!(again.tail(), 2);
    assert_eq!(ring.tail(), 1, "the closed ring is left alone");
    s.set_stamps(false);
    assert!(s.stamped(0), "the ring's receive times again");
    // The next detach closes this one too.
    detach_and_close(&s, &mut pump, &again, &fresh, 80 * SEC);
}

#[test]
fn a_frame_read_from_the_socket_after_the_head_is_not_placed_again_from_the_ring() {
    // The filter copies the pair before its slot reads the ring; a frame it
    // copies right after a drain read the head is read from the socket by
    // that drain, and waits in the ring for the next one, where the slot
    // joins.
    let ring = Rc::new(TestRing::new(64));
    let device = TestDevice::default();
    device.refuse.store(true, Ordering::Relaxed);
    let (s, mut pump) = normal(&ring, &device);
    let (filter, other) = (Rc::clone(&ring), Arc::clone(&s));
    AFTER_HEAD.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || {
            copied(&other, &filter, &transmitter(LOOPBACK), 0);
            settle();
        }));
    });
    drain(&mut pump);
    assert_eq!(s.lane(0).packets, 1, "from its socket");
    device.refuse.store(false, Ordering::Relaxed);
    s.kring.program(&s.ring_destinations());
    assert_eq!(s.kernel_ring().unwrap().matches, 1);
    drain(&mut pump);
    whole(&s, 1);
    assert_eq!(s.kernel_ring().unwrap().copies, 1);
}

/// The tries at each time of `at`: `true` where an open was tried (each
/// refused with `why`).
fn tries(s: &RxShared, why: Fallback, at: &[u64]) -> Vec<bool> {
    at.iter()
        .map(|&at| {
            s.kring.offer(Err(why));
            s.tend_kernel_ring(at);
            !s.kring.offered()
        })
        .collect()
}

#[test]
fn a_refused_open_is_tried_again_at_growing_waits_and_told_once_a_reason() {
    crate::test_log::undecided();
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut pump) = normal(&ring, &device);
    ring.detach();
    drain(&mut pump);
    let log = crate::test_log::capture_at(tracing::Level::INFO, || s.tend_kernel_ring(0));
    assert!(closed(&device));
    assert_eq!(log.matches("RX kernel ring closed").count(), 1, "{log}");
    let log = crate::test_log::capture_at(tracing::Level::INFO, || {
        // 5 s, then 10, 20, 40, 60 and 60 s after the try before.
        let mut at = 0;
        for wait in [5, 10, 20, 40, 60, 60] {
            at += wait * SEC;
            let got = tries(&s, Fallback::NotReady, &[at - 1, at]);
            assert_eq!(got, [false, true], "at {} s", at / SEC);
        }
        let at = at + 60 * SEC;
        assert_eq!(tries(&s, Fallback::NoDevice, &[at]), [true]);
    });
    let lines = log.matches("RX kernel ring not open again").count();
    assert_eq!(lines, 2, "one a reason: {log}");
    assert!(log.contains("the filter is not running"), "{log}");
    assert!(log.contains("no dasiopacer filter"), "{log}");
    assert!(!log.contains("WARN"), "{log}");
    assert_eq!(s.kernel_ring_fallback(), None, "the claim had a ring");
}

/// Opens a ring at `at` (its wait is over), and closes it `lived` later;
/// returns when the control side saw the close.
fn live_for(s: &RxShared, pump: &mut Intake, at: u64, lived: u64) -> u64 {
    let (ring, device) = (TestRing::new(64), TestDevice::default());
    s.kring.offer(Ok(attached(&ring, &device)));
    s.tend_kernel_ring(at);
    assert!(!s.kring.offered(), "opened at {} s", at / SEC);
    drain(pump);
    detach_and_close(s, pump, &ring, &device, at + lived);
    at + lived
}

#[test]
fn a_ring_that_does_not_last_keeps_the_wait_growing_and_one_that_does_starts_it_again() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut pump) = normal(&ring, &device);
    detach_and_close(&s, &mut pump, &ring, &device, 0);
    let at = live_for(&s, &mut pump, 5 * SEC, SEC);
    // Its detach came after a second: the next wait is 10 s, not 5.
    let got = tries(
        &s,
        Fallback::NotReady,
        &[at + 5 * SEC, at + 10 * SEC - 1, at + 10 * SEC],
    );
    assert_eq!(got, [false, false, true]);
    // The next try is 20 s later; that ring lives a millisecond short of a
    // minute: 40 s then.
    let at = live_for(&s, &mut pump, at + 30 * SEC, 60 * SEC - MS);
    // One that lives a minute starts the waits again at 5 s.
    let at = live_for(&s, &mut pump, at + 40 * SEC, 60 * SEC);
    let got = tries(&s, Fallback::NotReady, &[at + 5 * SEC - 1, at + 5 * SEC]);
    assert_eq!(got, [false, true]);
}

#[test]
fn in_low_latency_a_detached_ring_closes_and_the_slot_comes_back_to_the_next_one() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut pump, mut rx) = low_latency(&ring, &device);
    let t = transmitter(LOOPBACK);
    copied(&s, &ring, &t, 0);
    settle();
    pass(&s, &mut rx);
    drain(&mut pump);
    // Packet 1 copied, then the detach, packet 2 to the socket only.
    copied(&s, &ring, &t, 1);
    ring.detach();
    socket_only(&s, &t, 2);
    settle();
    s.tend_kernel_ring(9 * SEC);
    assert!(!closed(&device), "the pump has not drained since");
    drain(&mut pump);
    s.tend_kernel_ring(10 * SEC);
    assert!(closed(&device));
    pass(&s, &mut rx);
    drain(&mut pump);
    assert_eq!(state(&s), THREAD);
    whole(&s, 3);
    // The next ring: the RX thread places packet 3 while the pump asks,
    // packet 4 waits in both when the pump takes the slot.
    let (again, fresh) = (TestRing::new(64), TestDevice::default());
    s.kring.offer(Ok(attached(&again, &fresh)));
    s.tend_kernel_ring(15 * SEC);
    assert_eq!(tables(&fresh), vec![vec![own(&s)]]);
    copied(&s, &again, &t, 3);
    settle();
    pass(&s, &mut rx);
    copied(&s, &again, &t, 4);
    settle();
    to_ring(&s, &mut pump, &mut rx);
    copied(&s, &again, &t, 5);
    settle();
    pass(&s, &mut rx);
    drain(&mut pump);
    whole(&s, 6);
    assert_eq!(again.tail(), 3);
}

#[test]
fn in_low_latency_a_ring_gone_without_a_drain_gives_the_slot_back_whole() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut pump, mut rx) = low_latency(&ring, &device);
    let t = transmitter(LOOPBACK);
    ring.put_datagram(sender(), own(&s), NOW_100NS, &packet(0));
    drain(&mut pump);
    assert_eq!(s.lane(0).packets, 1);
    // Its socket copy is not dropped before the detach; the pump stands.
    ring.detach();
    socket_only(&s, &t, 0);
    socket_only(&s, &t, 1);
    settle();
    s.tend_kernel_ring(SEC);
    s.tend_kernel_ring(2 * SEC);
    assert!(closed(&device));
    // The RX thread drops nothing of a ring that is gone.
    pass(&s, &mut rx);
    assert_eq!(s.kernel_ring().unwrap().copies, 0);
    assert_eq!(state(&s), RING);
    // The pump's next drain gives the slot back; the RX thread drops the
    // copy of what the pump placed and places the rest.
    drain(&mut pump);
    assert_eq!(state(&s), THREAD);
    pass(&s, &mut rx);
    whole(&s, 2);
    assert_eq!(s.kernel_ring().unwrap().copies, 1);
}

#[test]
fn without_a_ring_ever_open_none_is_tried() {
    let s = shared(1);
    s.kring.offer(Err(Fallback::NoDevice));
    let _pump = s.pump_intake().unwrap();
    assert!(!s.kring.offered(), "the claim's own open");
    assert_eq!(
        tries(&s, Fallback::NoDevice, &[0, 100 * SEC]),
        [false, false]
    );
}
