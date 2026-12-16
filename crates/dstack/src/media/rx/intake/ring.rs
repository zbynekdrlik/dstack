// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The kernel ring's part of a drain (dstack #464, `super::super::kring`):
//! which flow slots read the ring and how each moves between its socket
//! and the ring ([`Mode`]), every packet published routed by its
//! (destination, port) to its slot, each slot's packets handed to
//! `Intake::receive` as its socket's datagrams would be, and the tail given
//! back. No allocation, no lock, no log.
//!
//! A drain runs in this order ([`super::Intake`]'s `drain`):
//!
//! 1. [`RingSide::prepare`]: the filter's table as the control side set it
//!    (the writer says which it applies, so a narrowing waits for it), and
//!    each slot's [`Mode`].
//! 2. Before the head is read: a slot that reads the ring drops its
//!    socket's copies, and a slot coming to the ring reads its socket (the
//!    packets from before the filter took its pair are only there). The
//!    filter puts a frame into the ring before it hands it up
//!    (`driver/rxring.c`), so every datagram read or dropped here is in the
//!    ring at or below the head read next.
//! 3. [`RingSide::window`]: the head read, the packets routed.
//! 4. Each slot reads its ring packets; a slot leaving the ring (the table
//!    narrowed, its flow evicted, the ring detached: the mapping lives
//!    until the handle closes) reads them once more, then its socket.
//!    After a switch either way the slot drops, at that drain and the
//!    next, what the other source placed already: frames in a run it
//!    recorded while it touched the ring (`Lane::switch`, `Lane::placed`;
//!    a hole given up is in no run, so its filler is placed as before),
//!    until a packet past the furthest end, or the clock on another time
//!    base (`switch_ends`).
//!
//! A slot that reads only its socket keeps the order it has without a
//! ring: its new flow's emptying just before its read, slot by slot.
//! 5. [`RingSide::finish`]: the tail given back, the writer idle.

use std::io::{self, ErrorKind};
use std::net::SocketAddrV4;
use std::sync::atomic::{AtomicU64, Ordering};

use super::super::kring::ioctl::MAX_MATCHES;
use super::super::kring::layout::{Reader, Window};
use super::super::kring::{self, active_pairs};
use super::super::socket::Received;
use super::super::{MAX_FLOWS, RxShared};
use super::PUMP_DRAIN;

/// The read bracket's socket of a ring read (`Lane::read_at`): no real
/// handle is this.
pub(super) const RING_SOCKET: u64 = u64::MAX;
/// A packet of no slot at this drain (unrouted, or a slot that did not
/// parse).
const NO_SLOT: u8 = u8::MAX;
const _: () = assert!(MAX_FLOWS < NO_SLOT as usize);

/// How a flow slot reads at one drain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Mode {
    /// Its socket, as without a ring.
    #[default]
    Socket,
    /// The ring, as at the drain before: its socket's copies dropped
    /// before the head is read.
    Ring,
    /// The ring from now on: its socket read before the head, then the
    /// ring's packets not placed already.
    ToRing,
    /// Its socket from now on: the ring's packets read once more, then the
    /// socket's not placed already.
    FromRing,
}

/// A slot's mode from whether it read the ring at the drain before
/// (`was`) and reads it now (`now`).
pub(super) fn mode_of(was: bool, now: bool) -> Mode {
    match (was, now) {
        (false, false) => Mode::Socket,
        (true, true) => Mode::Ring,
        (false, true) => Mode::ToRing,
        (true, false) => Mode::FromRing,
    }
}

/// One drain's packets: numbers `from..upto`, and the clocks read with the
/// drain's own.
#[derive(Debug, Clone, Copy)]
pub(super) struct Batch {
    pub(super) from: u64,
    pub(super) upto: u64,
    /// The ring's clock with the wall clock, 100 ns.
    now_100ns: u64,
    /// The wall clock, ns since 1970 (`None` before 1970).
    pub(super) wall_ns: Option<u64>,
}

/// The writer's side of the device's ring.
#[derive(Debug)]
pub(super) struct RingSide {
    reader: Reader,
    clock: fn() -> u64,
    /// Each packet's slot at this drain, by its place in the ring.
    routes: Box<[u8]>,
    /// The active set's version read last, and its pairs.
    active_seen: Option<u32>,
    active: [Option<SocketAddrV4>; MAX_MATCHES],
    /// Each flow slot's destination while it reads the ring (now).
    now: [Option<SocketAddrV4>; MAX_FLOWS],
    /// Each flow slot's ring destination at the drain before.
    was: [Option<SocketAddrV4>; MAX_FLOWS],
    /// Each slot's mode at this drain.
    modes: [Mode; MAX_FLOWS],
    /// The filter detached the ring at this drain: read once more.
    detaching: bool,
    /// The ring is read no more.
    detached: bool,
}

/// Which slots read the ring: each slot's destination (`wanted`, `None`
/// for a slot without a flow) when the filter's table holds it (`active`),
/// each destination by its first slot only (a second slot of the same
/// pair reads its socket).
pub(super) fn ring_dests(
    wanted: &[Option<SocketAddrV4>; MAX_FLOWS],
    active: &[Option<SocketAddrV4>; MAX_MATCHES],
) -> [Option<SocketAddrV4>; MAX_FLOWS] {
    let mut out = [None; MAX_FLOWS];
    for slot in 0..MAX_FLOWS {
        out[slot] = wanted[slot]
            .filter(|d| active.contains(&Some(*d)))
            .filter(|d| !out[..slot].contains(&Some(*d)));
    }
    out
}

/// The slot a packet to `dst` belongs to at this drain: the slot reading
/// the ring for it now, else one leaving the ring that read it.
pub(super) fn route(
    now: &[Option<SocketAddrV4>; MAX_FLOWS],
    was: &[Option<SocketAddrV4>; MAX_FLOWS],
    modes: &[Mode; MAX_FLOWS],
    dst: SocketAddrV4,
) -> Option<usize> {
    now.iter()
        .position(|d| *d == Some(dst))
        .or_else(|| (0..MAX_FLOWS).find(|&s| modes[s] == Mode::FromRing && was[s] == Some(dst)))
}

/// A packet's arrival on the wall clock (dstack #464 item 4): the wall
/// clock `wall_ns` read with the ring's clock at `now_100ns`, less the
/// packet's age on the ring's clock (its receive time `time_100ns`; 0 for
/// one stamped after now). Its wake delay is then exactly that age.
pub(super) fn arrival_ns(wall_ns: Option<u64>, now_100ns: u64, time_100ns: u64) -> Option<u64> {
    let age = now_100ns.saturating_sub(time_100ns).saturating_mul(100);
    Some(wall_ns?.saturating_sub(age))
}

#[cfg(test)]
thread_local! {
    /// Run once right after the next head read (tests: what the filter
    /// does meanwhile).
    pub(in crate::media::rx) static AFTER_HEAD: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

impl RingSide {
    /// The side of `shared`'s ring, while one is open.
    pub(super) fn new(shared: &RxShared) -> Option<RingSide> {
        let ring = shared.kring.attached()?;
        let reader = Reader::new(ring.mem).ok()?;
        Some(RingSide {
            routes: vec![NO_SLOT; reader.slots() as usize].into_boxed_slice(),
            reader,
            clock: ring.clock,
            active_seen: None,
            active: [None; MAX_MATCHES],
            now: [None; MAX_FLOWS],
            was: [None; MAX_FLOWS],
            modes: [Mode::Socket; MAX_FLOWS],
            detaching: false,
            detached: false,
        })
    }

    /// Flow slot `slot`'s mode at this drain.
    pub(super) fn mode(&self, slot: usize) -> Mode {
        self.modes.get(slot).copied().unwrap_or_default()
    }

    /// The ring's clock now, 100 ns (read with the drain's wall clock).
    pub(super) fn clock_now(&self) -> u64 {
        (self.clock)()
    }

    fn index(&self, n: u64) -> usize {
        (n % self.routes.len() as u64) as usize
    }

    /// At the drain's start, with each slot's destination `wanted` (`None`
    /// without a flow): the active set the writer applies (said to the
    /// control side), whether the filter detached the ring, and each slot's
    /// [`Mode`]. `false` once the ring is read no more (every slot then
    /// reads its socket).
    pub(super) fn prepare(
        &mut self,
        shared: &kring::Shared,
        wanted: &[Option<SocketAddrV4>; MAX_FLOWS],
    ) -> bool {
        if self.detached {
            self.modes = [Mode::Socket; MAX_FLOWS];
            return false;
        }
        if let Some((version, words)) = shared.enter()
            && self.active_seen != Some(version)
        {
            self.active = active_pairs(&words);
            self.active_seen = Some(version);
        }
        shared.applying(self.active_seen);
        self.detaching = self.reader.detached();
        self.now = if self.detaching {
            [None; MAX_FLOWS]
        } else {
            ring_dests(wanted, &self.active)
        };
        let mut mask = 0u32;
        for s in 0..MAX_FLOWS {
            self.modes[s] = mode_of(self.was[s].is_some(), self.now[s].is_some());
            if self.modes[s] != Mode::Socket {
                mask |= 1 << s;
            }
        }
        shared.set_ring_slots(mask);
        true
    }

    /// After the socket reads before the head (step 2): the head read and
    /// the packets published since the last drain routed, up to
    /// [`PUMP_DRAIN`] a slot (the rest wait for the next drain), with the
    /// ring's clock and the wall clock the drain read (`now_100ns`,
    /// `wall_ns`). Counts a lap, a full ring, a head gone back, the slots
    /// that do not parse and the packets of no slot.
    pub(super) fn window(
        &mut self,
        shared: &kring::Shared,
        now_100ns: u64,
        wall_ns: Option<u64>,
    ) -> Batch {
        let w = self.reader.window();
        #[cfg(test)]
        if let Some(f) = AFTER_HEAD.with(|h| h.borrow_mut().take()) {
            f();
        }
        let counts = &shared.counts;
        let add = |a: &AtomicU64, n: u64| {
            a.fetch_add(n, Ordering::Relaxed);
        };
        add(&counts.lost, w.lost);
        add(&counts.full_reads, u64::from(w.full));
        add(&counts.bad_slots, u64::from(w.back));
        let upto = self.route_window(w, shared);
        Batch {
            from: w.from,
            upto,
            now_100ns,
            wall_ns,
        }
    }

    /// Routes packets `w.from..` to their slots until one slot would pass
    /// [`PUMP_DRAIN`]; returns where it stopped.
    fn route_window(&mut self, w: Window, shared: &kring::Shared) -> u64 {
        let counts = &shared.counts;
        let mut per = [0usize; MAX_FLOWS];
        for n in w.from..w.head {
            let i = self.index(n);
            let slot = match self.reader.packet(n) {
                Ok(p) => route(&self.now, &self.was, &self.modes, p.dst),
                Err(_) => {
                    counts.bad_slots.fetch_add(1, Ordering::Relaxed);
                    self.routes[i] = NO_SLOT;
                    continue;
                }
            };
            let Some(s) = slot else {
                counts.unrouted.fetch_add(1, Ordering::Relaxed);
                self.routes[i] = NO_SLOT;
                continue;
            };
            if per[s] == PUMP_DRAIN {
                return n;
            }
            per[s] += 1;
            self.routes[i] = s as u8;
        }
        w.head
    }

    /// The next packet of flow slot `slot` in `b` from `cursor` on, as a
    /// socket's datagram (its payload in `buf`, its sender, its arrival on
    /// the wall clock); `WouldBlock` when the slot has no more.
    pub(super) fn read(
        &self,
        slot: usize,
        cursor: &mut u64,
        b: &Batch,
        buf: &mut [u8],
    ) -> io::Result<Received> {
        for n in *cursor..b.upto {
            *cursor = n + 1;
            if usize::from(self.routes[self.index(n)]) != slot {
                continue;
            }
            let Ok(p) = self.reader.packet(n) else {
                continue;
            };
            return Ok(Received {
                len: self.reader.payload(n, &p, buf),
                from: Some(p.src),
                at_ns: arrival_ns(b.wall_ns, b.now_100ns, p.time_100ns),
            });
        }
        Err(io::Error::from(ErrorKind::WouldBlock))
    }

    /// After the slots' reads: the packets of `b` are read, the tail goes
    /// back to the filter (`b` `None`: no window this drain); the slots'
    /// ring destinations are kept for the next drain's modes; the writer is
    /// idle. A ring the filter detached is read no more.
    pub(super) fn finish(&mut self, shared: &kring::Shared, b: Option<Batch>) {
        if let Some(b) = b {
            self.reader.release(b.upto);
            shared
                .counts
                .packets
                .fetch_add(b.upto.saturating_sub(b.from), Ordering::Relaxed);
        }
        self.was = self.now;
        if self.detaching {
            self.detached = true;
            shared.counts.detached.store(true, Ordering::Relaxed);
            shared.set_ring_slots(0);
        }
        shared.leave();
    }
}

#[cfg(test)]
mod tests;
