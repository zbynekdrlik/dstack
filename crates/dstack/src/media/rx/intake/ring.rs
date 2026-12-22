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
//!
//! The mapping is touched only between 1 and 5 (`kring::Shared::enter_ring`
//! to `leave_ring`): the control side closes a detached ring between two
//! drains (`kring/keep.rs`). A ring it closed before a drain read it once
//! more is found gone at 1 ([`RingSide::gone`]); one it opened again is
//! followed there.

use std::io::{self, ErrorKind};
use std::net::SocketAddrV4;
use std::sync::atomic::{AtomicU64, Ordering};

use super::super::kring::ioctl::MAX_MATCHES;
use super::super::kring::layout::{MAX_SLOTS, Reader, Window};
use super::super::kring::{self, Live, active_pairs};
use super::super::socket::Received;
use super::super::split::{self, Act, Split};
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
pub(in crate::media::rx) enum Mode {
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
    /// Not this drain's (the low-latency split, `rx/split.rs`): the RX
    /// thread writes it from its socket; the ring's packets of its
    /// destination are copies of what its socket gets.
    Away,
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
    /// Every packet up to the head was routed (no slot stopped at
    /// [`PUMP_DRAIN`]).
    pub(super) whole: bool,
}

/// The writer's side of the device's ring.
#[derive(Debug)]
pub(super) struct RingSide {
    /// The ring's number ([`Live::number`]) and its reader, used only
    /// between `prepare` and `finish`.
    number: u64,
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
    /// The destinations the filter's table holds of slots the RX thread
    /// writes at this drain (the low-latency split, [`Mode::Away`]): their
    /// ring packets are copies of what the sockets get.
    skip: [Option<SocketAddrV4>; MAX_FLOWS],
    /// The slots the pump took and gives straight back at this drain (the
    /// split's [`Act::Back`]), one bit each.
    back: u32,
    /// The filter detached the ring at this drain: read once more.
    detaching: bool,
    /// The ring is read no more.
    detached: bool,
    /// The slots that read the ring when this drain found it closed, one
    /// bit each: their sockets hold copies of what they placed from it.
    gone: u32,
    /// The control side was told that the ring is read no more
    /// ([`RingSide::settle`]).
    told: bool,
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
            // The most a ring holds: one opened again may be larger.
            routes: vec![NO_SLOT; MAX_SLOTS as usize].into_boxed_slice(),
            number: ring.number,
            reader,
            clock: ring.clock,
            active_seen: None,
            active: [None; MAX_MATCHES],
            now: [None; MAX_FLOWS],
            was: [None; MAX_FLOWS],
            modes: [Mode::Socket; MAX_FLOWS],
            skip: [None; MAX_FLOWS],
            back: 0,
            detaching: false,
            detached: false,
            gone: 0,
            told: false,
        })
    }

    /// Follows the ring the control side has open now (`live`, `kring/keep.rs`):
    /// the one read so far, none (its slots are [`RingSide::gone`] when it
    /// was not read once more before it closed), or a new one, once this
    /// side said it is done with the one before. No allocation.
    fn follow(&mut self, shared: &kring::Shared, live: Option<Live>) {
        if live.is_some_and(|l| l.number == self.number) {
            return;
        }
        if !self.detached {
            self.gone = (0..MAX_FLOWS)
                .filter(|&s| self.was[s].is_some())
                .fold(0, |m, s| m | 1 << s);
            self.was = [None; MAX_FLOWS];
            self.detached = true;
            shared.set_ring_slots(0);
            return;
        }
        if let Some(l) = live
            && let Ok(reader) = Reader::new(l.mem)
        {
            self.number = l.number;
            self.reader = reader;
            self.clock = l.clock;
            // The closed ring's table means nothing in this one.
            self.active_seen = None;
            self.active = [None; MAX_MATCHES];
            self.detaching = false;
            self.detached = false;
            self.told = false;
        }
    }

    /// The slots that read the ring when this drain found it closed, one
    /// bit each.
    pub(super) fn gone(&self) -> u32 {
        self.gone
    }

    /// At the drain's end, every slot of a ring read no more back on its
    /// socket (under the split its lane given back): says so once to the
    /// control side, which may then close the ring and open the next.
    pub(super) fn settle(&mut self, shared: &kring::Shared) {
        if self.detached && !self.told {
            self.told = true;
            shared.done_with(self.number);
        }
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
    ///
    /// Under the low-latency split (`split`: its state and the slots whose
    /// lanes the pump holds, one bit each) the modes are
    /// [`split::decide`]'s: a slot the RX thread writes is [`Mode::Away`],
    /// and the asks and leaves are stored here, the leaves BEFORE the
    /// active set's version is said, so a narrowing's IOCTL waits for them
    /// (`rx/split.rs`).
    pub(super) fn prepare(
        &mut self,
        shared: &kring::Shared,
        wanted: &[Option<SocketAddrV4>; MAX_FLOWS],
        split: Option<(&Split, u32)>,
    ) -> bool {
        self.skip = [None; MAX_FLOWS];
        self.back = 0;
        self.gone = 0;
        let live = shared.enter_ring();
        self.follow(shared, live);
        if self.detached {
            let idle = if split.is_some() {
                Mode::Away
            } else {
                Mode::Socket
            };
            self.modes = [idle; MAX_FLOWS];
            shared.leave_ring();
            return false;
        }
        let entered = shared.enter();
        if let Some((version, words)) = entered
            && self.active_seen != Some(version)
        {
            self.active = active_pairs(&words);
            self.active_seen = Some(version);
        }
        self.detaching = self.reader.detached();
        self.now = if self.detaching {
            [None; MAX_FLOWS]
        } else {
            ring_dests(wanted, &self.active)
        };
        let mut mask = 0u32;
        for s in 0..MAX_FLOWS {
            self.modes[s] = match split {
                None => mode_of(self.was[s].is_some(), self.now[s].is_some()),
                Some((sp, held)) => self.split_mode(sp, held, s),
            };
            if !matches!(self.modes[s], Mode::Socket | Mode::Away) {
                mask |= 1 << s;
            }
        }
        shared.applying(self.active_seen);
        shared.set_ring_slots(mask);
        true
    }

    /// Slot `s`'s mode under the split ([`split::decide`]), its act done
    /// (an ask, a cancel or a leave stored; a give-back noted for the
    /// intake, which holds the lane), and its routes set: a slot the RX
    /// thread writes routes nothing (its destination's packets are
    /// copies), one leaving routes by its destination at the drain before.
    fn split_mode(&mut self, sp: &Split, held: u32, s: usize) -> Mode {
        let (mode, act) = split::decide(sp.state(s), held & (1 << s) != 0, self.now[s].is_some());
        match act {
            Act::Ask => sp.ask(s),
            Act::Cancel => sp.cancel(s),
            Act::Leave => sp.leave(s),
            Act::Back => self.back |= 1 << s,
            Act::None => {}
        }
        match mode {
            Mode::Away => {
                self.skip[s] = self.now[s].take();
                self.was[s] = None;
            }
            Mode::FromRing => self.now[s] = None,
            Mode::Socket | Mode::Ring | Mode::ToRing => {}
        }
        mode
    }

    /// The slots the pump gives straight back at this drain (the split's
    /// [`Act::Back`]), one bit each.
    pub(super) fn back(&self) -> u32 {
        self.back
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
            whole: upto == w.head,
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
                // The split: a destination the RX thread writes from its
                // socket; else no slot's.
                let p = self.reader.packet(n).ok();
                let copy = p.is_some_and(|p| self.skip.contains(&Some(p.dst)));
                let count = if copy {
                    &counts.copies
                } else {
                    &counts.unrouted
                };
                count.fetch_add(1, Ordering::Relaxed);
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
    /// ring destinations are kept for the next drain's modes, a slot in
    /// `keep` (one bit each: the split's leaving slots whose packets this
    /// drain did not read whole) keeps the one it had, and the ring stays
    /// read while one does; the writer is idle and out of the mapping. A
    /// ring the filter detached is read no more.
    pub(super) fn finish(&mut self, shared: &kring::Shared, b: Option<Batch>, keep: u32) {
        if let Some(b) = b {
            self.reader.release(b.upto);
            shared
                .counts
                .packets
                .fetch_add(b.upto.saturating_sub(b.from), Ordering::Relaxed);
        }
        for s in 0..MAX_FLOWS {
            if keep & (1 << s) == 0 {
                self.was[s] = self.now[s];
            }
        }
        if self.detaching && keep == 0 {
            self.detached = true;
            shared.counts.detached.store(true, Ordering::Relaxed);
            shared.set_ring_slots(0);
        }
        shared.leave();
        shared.leave_ring();
    }
}

#[cfg(test)]
mod tests;
