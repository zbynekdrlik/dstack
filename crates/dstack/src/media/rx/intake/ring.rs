// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The kernel ring's part of a drain (dstack #464, `super::super::kring`):
//! which flow slots read the ring, every packet published routed by its
//! (destination, port) to its slot, each slot's packets handed to
//! `Intake::receive` as its socket's datagrams would be, and the tail given
//! back. No allocation, no lock, no log.

use std::io::{self, ErrorKind};
use std::net::SocketAddrV4;
use std::sync::atomic::Ordering;

use super::super::kring::ioctl::MAX_MATCHES;
use super::super::kring::layout::{Reader, Window};
use super::super::kring::{self, active_pairs};
use super::super::socket::{Received, wall_now_ns};
use super::super::{MAX_FLOWS, RxShared};
use super::PUMP_DRAIN;

/// The read bracket's socket of a ring read (`Lane::read_at`): no real
/// handle is this.
pub(super) const RING_SOCKET: u64 = u64::MAX;
/// A packet of no slot at this drain (unrouted, or a slot that did not
/// parse).
const NO_SLOT: u8 = u8::MAX;
const _: () = assert!(MAX_FLOWS < NO_SLOT as usize);

/// One drain's packets: numbers `from..upto`, and the clocks read right
/// after the head.
#[derive(Debug, Clone, Copy)]
pub(super) struct Batch {
    pub(super) from: u64,
    pub(super) upto: u64,
    /// The ring's clock then, 100 ns.
    now_100ns: u64,
    /// The wall clock then, ns since 1970 (`None` before 1970).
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
    /// Each flow slot's destination while it reads the ring.
    dest: [Option<SocketAddrV4>; MAX_FLOWS],
    /// The filter detached the ring: never read again.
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

/// The slot whose ring destination is `dst`.
pub(super) fn route(dest: &[Option<SocketAddrV4>; MAX_FLOWS], dst: SocketAddrV4) -> Option<usize> {
    dest.iter().position(|d| *d == Some(dst))
}

/// A packet's arrival on the wall clock (dstack #464 item 4): the wall
/// clock `wall_ns` read with the ring's clock at `now_100ns`, less the
/// packet's age on the ring's clock (its receive time `time_100ns`; 0 for
/// one stamped after now). Its wake delay is then exactly that age.
pub(super) fn arrival_ns(wall_ns: Option<u64>, now_100ns: u64, time_100ns: u64) -> Option<u64> {
    let age = now_100ns.saturating_sub(time_100ns).saturating_mul(100);
    Some(wall_ns?.saturating_sub(age))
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
            dest: [None; MAX_FLOWS],
            detached: false,
        })
    }

    /// Whether flow slot `slot` reads the ring at this drain.
    pub(super) fn reads(&self, slot: usize) -> bool {
        self.dest.get(slot).is_some_and(Option::is_some)
    }

    fn index(&self, n: u64) -> usize {
        (n % self.routes.len() as u64) as usize
    }

    /// Before the slots' reads, with each slot's destination `wanted`
    /// (`None` without a flow): which slots read the ring, and its packets
    /// published since the last drain routed, up to [`PUMP_DRAIN`] a slot
    /// (the rest wait for the next drain). Counts a lap, a full ring, a
    /// head gone back, the slots that do not parse and the packets of no
    /// slot. `None` once the filter detached the ring (every slot then
    /// reads its socket).
    pub(super) fn begin(
        &mut self,
        shared: &kring::Shared,
        wanted: &[Option<SocketAddrV4>; MAX_FLOWS],
    ) -> Option<Batch> {
        let counts = &shared.counts;
        if self.detached || self.reader.detached() {
            self.detached = true;
            self.dest = [None; MAX_FLOWS];
            counts.detached.store(true, Ordering::Relaxed);
            return None;
        }
        let cell = shared.active();
        if self.active_seen != Some(cell.version())
            && let Some((version, words)) = cell.read()
        {
            self.active = active_pairs(&words);
            self.active_seen = Some(version);
        }
        self.dest = ring_dests(wanted, &self.active);
        let w = self.reader.window();
        let now_100ns = (self.clock)();
        let wall_ns = wall_now_ns();
        let add = |a: &std::sync::atomic::AtomicU64, n: u64| {
            a.fetch_add(n, Ordering::Relaxed);
        };
        add(&counts.lost, w.lost);
        add(&counts.full_reads, u64::from(w.full));
        add(&counts.bad_slots, u64::from(w.back));
        let upto = self.route_window(w, shared);
        Some(Batch {
            from: w.from,
            upto,
            now_100ns,
            wall_ns,
        })
    }

    /// Routes packets `w.from..` to their slots until one slot would pass
    /// [`PUMP_DRAIN`]; returns where it stopped.
    fn route_window(&mut self, w: Window, shared: &kring::Shared) -> u64 {
        let counts = &shared.counts;
        let mut per = [0usize; MAX_FLOWS];
        for n in w.from..w.head {
            let i = self.index(n);
            let slot = match self.reader.packet(n) {
                Ok(p) => route(&self.dest, p.dst),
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

    /// After the slots' reads: the packets of `b` are read; the tail goes
    /// back to the filter.
    pub(super) fn finish(&mut self, shared: &kring::Shared, b: Batch) {
        self.reader.release(b.upto);
        shared
            .counts
            .packets
            .fetch_add(b.upto.saturating_sub(b.from), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests;
