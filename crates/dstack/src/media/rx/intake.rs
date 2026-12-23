// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The RX rings' one writer (dstack #326): the flow sockets read, each
//! packet parsed, judged and written into the rings of the RX channels
//! routed to its slot.
//!
//! Who runs it is chosen once, at the device's start
//! ([`RxShared::pump_intake`]):
//!
//! - the RX thread, inside its pass ([`super::Receiver::pass`]), for the
//!   slots its poll found readable: the low-latency profile, and any
//!   device without an engine pump (a daemon); in the low-latency profile
//!   with a kernel RX ring open, every slot but the ring's, which the pump
//!   drains from the ring (dstack #464, `rx/split.rs`: one writer a slot,
//!   handed over at a switch);
//! - the engine's pump in the normal profile, just before it reads each
//!   block ([`Intake::drain_before_block`], [`crate::stream::Pump::media`];
//!   [`Intake::drain_into_rings`] while the clock is not ready):
//!   a non-blocking read of every slot that has a flow, until its socket
//!   is empty (at most [`PUMP_DRAIN`] datagrams). Packets wait in their sockets' buffers whatever a helper
//!   thread does, and the pump reads by sample position, so its own
//!   lateness loses nothing; a helper thread the scheduler leaves behind
//!   (strih-snv, 15-16.11.2026: up to 17.5 ms against a 13 ms slack) can
//!   no longer write samples behind the reader. The RX thread keeps the
//!   groups' joins, the keepalives and the statistics, and polls no flow
//!   socket then.
//!
//! The ring writes stay single-writer: the choice is made before either
//! thread starts and never changes. A slot's multicast socket is the RX
//! thread's (a join is a system call); the writer reads it by its handle
//! ([`super::handles`]). Each datagram is one `recvmsg` with its kernel
//! receive stamp, up to [`DRAIN`] a slot a pass of the RX thread and
//! [`PUMP_DRAIN`] a block of the pump; a batched `recvmmsg` would save system calls only (about 8 datagrams a
//! flow a block), not time on the audio path.
//!
//! The counters keep their meaning under either writer. The wake delay is
//! the read's time less the kernel's receive time: under the pump it
//! includes the wait for the next block (at most a block, plus the pump's
//! own lateness), and the write delay likewise. `late`, `wire_late`,
//! `late_at_read` and the ring counts are judged as before, at the read;
//! under the pump `late`, `wire_late` and the lost holes against the block
//! it reads next ([`Intake::drain_before_block`], dstack #477), so a late
//! wake counts no packet late that came in time.
//! The reported ages (the heartbeat's lateness, the peak, the judge and
//! the mean) are each packet's age at its ARRIVAL (dstack #350,
//! [`record_arrivals`]): the read's wait is reported apart.
//! Under an app's consumer (dstack #307, [`RxShared::app_intake`]: an
//! output callback that drains, then reads the rings up to its now less
//! P) the waits include the time to its next callback, and a packet is
//! `late` (a hole lost) past P plus the time since its last drain
//! ([`reads_apart`]) instead of P plus the pump's block: the reader has
//! read exactly that far. Two edges are counted loosely (counters only,
//! no audio effect): after the reader's clock stepped back (it waits at a
//! position past now less P) a packet between the two reads as not late,
//! and after a gap the reader skips (it starts again at now) the skipped
//! packets read as not late and their holes are lost at the next drain.
//! A datagram to a slot without a flow is read and counted `stray` by the
//! RX thread in both cases (under the pump up to
//! [`super::UNPLANNED_DRAIN`] at each of its wakes, at least every
//! [`super::WAKE_NS`]), so no backlog waits for the slot's next flow; the
//! pump's first drain of a new flow also drops what still waited
//! (`stray`): up to a block of the new flow's own first datagrams too,
//! where it started before that drain. A publish that lands between the RX
//! thread's plan read and its emptying of the slot may drop the new flow's
//! first datagrams the same way (a window of microseconds). Under the pump a slot reads its group's socket only once the
//! RX thread has joined the plan's group ([`pick`]), never the old one's.
//! The thread's reads go through its mio sockets (Windows re-arms a
//! socket's readiness only on mio's own read); the pump's through the
//! sockets' handles, which no poll registered.
//!
//! With a kernel RX ring of dasio's filter open (dstack #464,
//! [`super::kring`], Windows; opened at the pump's or the app's claim),
//! each drain reads it beside the sockets (`intake/ring.rs`, whose doc has
//! the order): every packet published, routed by its (destination, port)
//! to the slot whose destination the filter's table holds, at most
//! [`PUMP_DRAIN`] a slot (an app's drain [`APP_READS`] times that). Such a slot reads its packets from the ring
//! through the same [`Intake::receive`] as a socket's, with the ring's
//! receive time as each one's arrival, and drops what its socket got too
//! (copy mode, counted `copies`, before the head is read); a slot moving
//! between its socket and the ring reads both once and drops what the
//! other placed already (`Lane::switch`); every other slot reads its
//! socket as before.
//!
//! The per-packet path allocates nothing, takes no lock and logs nothing
//! (`tests/hot_path.rs`).

use std::io::{self, ErrorKind};
use std::net::SocketAddrV4;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::age::arrival_age_ns;
use super::counts::{RxStats, source_word};
use super::lane::{Lane, SWITCH_DRAINS, count_lost};
use super::plan::{RxPlan, RxRoute, new_flow};
use super::socket::{
    Received, handle_of, recv_handle, recv_stamped, wake_delay_ns, wall_now_ns, wire_late,
    wire_lateness,
};
use super::split::{self, Kept, Split, Step, Visits};
use super::{BUFFER, DRAIN, FRAMES_MAX, MAX_FLOWS, RxShared, holes, netlat};
use crate::clock;
use crate::media::packet;
use crate::media::ring::Ring;
use crate::media::tx::{MAX_CHANNELS, ns_of};
use crate::wire::MAX_DATAGRAM;

mod resend;
pub(super) mod ring;
mod shape;
pub use shape::{DrainShape, SLOW_READ_NS};

/// The most datagrams the pump's drain reads from one slot before a block:
/// twice the largest block's frames even at one frame a packet, so a drain
/// always keeps up with its flow (the RX thread's [`DRAIN`] a pass is
/// followed by another pass at once; the pump's is not).
pub const PUMP_DRAIN: usize = 8 * DRAIN;
const _: () = assert!(PUMP_DRAIN as u64 >= 2 * crate::stream::BLOCKS[4]);

/// The most reads of [`PUMP_DRAIN`] datagrams an app's drain makes of one
/// slot (dstack #660): a whole ring ([`crate::media::ring::SLOTS`]) of
/// 4-frame packets. The app reads the rings up to now right after its
/// drain, so a datagram left in the socket is a hole there and late at the
/// next drain; the pump's next block reads on from where it was.
const APP_READS: usize = crate::media::ring::SLOTS / 4 / PUMP_DRAIN;

/// A test's hook run after each slot's reads of a drain, with the slot.
#[cfg(test)]
pub(super) type SlotHook = Box<dyn FnMut(usize)>;

#[cfg(test)]
thread_local! {
    /// Run after each slot's reads of a drain (tests: what arrives between
    /// two slots' reads).
    pub(super) static AFTER_SLOT: std::cell::RefCell<Option<SlotHook>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn after_slot(slot: usize) {
    AFTER_SLOT.with(|h| {
        if let Some(f) = h.borrow_mut().as_mut() {
            f(slot);
        }
    });
}

/// The RX rings' writer (see the module): everything it needs, allocated
/// before its first read.
#[derive(Debug)]
pub struct Intake {
    shared: Arc<RxShared>,
    pub(super) lanes: Vec<Lane>,
    /// The routes' version read last.
    routes_seen: Option<u32>,
    /// Each RX channel's route word the last refresh read.
    routes_had: Vec<u64>,
    buf: Box<[u8; BUFFER]>,
    /// One packet's samples, channel slot by channel slot.
    frames: Box<[[i32; FRAMES_MAX]; MAX_CHANNELS]>,
    /// The app's consumer drains (dstack #307, [`RxShared::app_intake`]):
    /// its reads are apart by its own period, not the pump's block.
    app: bool,
    /// Under the app: the last drain's PTP time, samples (`None`: none
    /// yet, or the clock was not ready).
    last_drain: Option<u64>,
    /// The reader's step at this drain, samples ([`reads_apart`]): under
    /// the app the samples since the drain before this one, under the
    /// pump how far past the flows' playout point its next block starts
    /// (dstack #477, [`Intake::drain_before_block`]); `None`: the plan's
    /// block.
    gap: Option<u64>,
    /// The packets one slot's read placed, for their arrival ages once the
    /// read is done ([`record_arrivals`], dstack #350).
    seen: Box<[Seen; PUMP_DRAIN]>,
    /// The datagrams the last drain read, every one (placed or not; dstack
    /// #354, [`Intake::datagrams`]).
    datagrams: usize,
    /// The last pump drain's shape (dstack #526, [`Intake::shape`]).
    shape: DrainShape,
    /// A NACK's datagram (dstack #524, [`Intake::ask`]): made once at
    /// its largest, so a NACK never allocates.
    nack: Vec<u8>,
    /// The device's kernel RX ring, while one is open (dstack #464,
    /// [`super::kring`]): the drain reads it beside the sockets.
    ring: Option<Box<ring::RingSide>>,
    /// Under the low-latency profile's split (dstack #464, `rx/split.rs`):
    /// which writer this is and the slots whose lanes it holds; `None`:
    /// the one writer of every slot.
    split: Option<Side>,
    /// The RX thread's visits to the ring slots' copies (dstack #464).
    visits: Visits,
    /// Per slot the datagram the copies' drop put back (dstack #464).
    kept: [Kept; MAX_FLOWS],
    /// The last pass left copies of a ring slot to the next visit.
    copying: bool,
    /// The last pass read a flow from its socket.
    reading: bool,
}

/// One side of the low-latency split (`rx/split.rs`).
#[derive(Debug, Clone, Copy)]
struct Side {
    /// The engine's pump (from the ring), else the RX thread (sockets).
    pump: bool,
    /// The slots whose lanes this side holds, one bit each.
    held: u32,
}

const _: () = assert!(MAX_FLOWS <= 32, "a slot a bit of a u32");

/// Whether the writer of `split` holds slot `slot`'s lane (always without
/// a split).
fn owns(split: Option<Side>, slot: usize) -> bool {
    split.is_none_or(|s| {
        1u32.checked_shl(slot as u32)
            .is_some_and(|b| s.held & b != 0)
    })
}

/// A packet placed by a read: its first frame and its wake delay (the
/// kernel's receive time to the read; `None` without a stamp).
#[derive(Debug, Clone, Copy, Default)]
struct Seen {
    pos: u64,
    wake: Option<u64>,
}

const _: () = assert!(DRAIN <= PUMP_DRAIN);

impl Intake {
    /// The writer of a drain (the pump's or the app's): the kernel ring's
    /// side too, while one is open.
    pub(super) fn new(shared: Arc<RxShared>) -> Self {
        Intake::build(shared, true)
    }

    /// The RX thread's writer: it reads no kernel ring (dstack #464: only
    /// a drain does), so it holds no reader of one.
    pub(super) fn for_rx_thread(shared: Arc<RxShared>) -> Self {
        Intake::build(shared, false)
    }

    fn build(shared: Arc<RxShared>, reads_ring: bool) -> Self {
        let channels = shared.rings.len();
        let ring = reads_ring
            .then(|| ring::RingSide::new(&shared).map(Box::new))
            .flatten();
        Intake {
            lanes: (0..MAX_FLOWS).map(|_| Lane::new(channels)).collect(),
            routes_seen: None,
            routes_had: vec![0; channels],
            buf: Box::new([0; BUFFER]),
            frames: Box::new([[0; FRAMES_MAX]; MAX_CHANNELS]),
            shared,
            app: false,
            last_drain: None,
            gap: None,
            seen: Box::new([Seen::default(); PUMP_DRAIN]),
            datagrams: 0,
            shape: DrainShape::default(),
            nack: Vec::with_capacity(MAX_DATAGRAM),
            ring,
            split: None,
            visits: Visits::default(),
            kept: std::array::from_fn(|_| Kept::new(BUFFER)),
            copying: false,
            reading: false,
        }
    }

    /// The pump's writer under the low-latency split (dstack #464,
    /// `rx/split.rs`): the ring's slots, none held at first.
    pub(super) fn for_ring(shared: Arc<RxShared>) -> Self {
        Intake {
            split: Some(Side {
                pump: true,
                held: 0,
            }),
            ..Intake::new(shared)
        }
    }

    /// The RX thread's writer under the low-latency split: every slot's
    /// lane held at first, the ring's given to the pump as it asks.
    pub(super) fn for_thread(shared: Arc<RxShared>) -> Self {
        Intake {
            split: Some(Side {
                pump: false,
                held: u32::MAX,
            }),
            ..Intake::for_rx_thread(shared)
        }
    }

    /// Whether this writer holds a reader of the kernel ring.
    #[cfg(test)]
    pub(super) fn reads_ring(&self) -> bool {
        self.ring.is_some()
    }

    /// Whether this is one side of the low-latency split.
    pub(super) fn splits(&self) -> bool {
        self.split.is_some()
    }

    /// When the RX thread's next visit to the ring slots' copies is due (its
    /// clock, ns); `None` while no slot reads the ring.
    pub(super) fn next_visit(&self) -> Option<u64> {
        self.copying.then(|| self.visits.next())
    }

    /// Whether the ring carries every flow: no arrival at a socket matters
    /// before the next visit to the copies.
    pub(super) fn ring_only(&self) -> bool {
        self.copying && !self.reading
    }

    /// Whether this is the pump's side of the low-latency split.
    fn pump_splits(&self) -> bool {
        self.split.is_some_and(|s| s.pump)
    }

    /// Whether this writer holds slot `slot`'s lane (always without a
    /// split).
    #[cfg(test)]
    pub(super) fn holds(&self, slot: usize) -> bool {
        owns(self.split, slot)
    }

    /// The pump under the split: takes the lanes the RX thread gave
    /// ([`split::GIVEN`] and not held); their routes are read again.
    fn take_given(&mut self, sp: &Split) {
        let Some(side) = self.split.as_mut() else {
            return;
        };
        let mut took = false;
        for (slot, lane) in self.lanes.iter_mut().enumerate() {
            let bit = 1u32 << slot;
            if side.held & bit == 0 && sp.state(slot) == split::GIVEN {
                sp.swap(slot, lane);
                side.held |= bit;
                took = true;
            }
        }
        if took {
            self.routes_seen = None;
        }
    }

    /// The pump under the split: gives the lanes of `slots` (one bit each)
    /// back to the RX thread, the lane into the mail before the state, and
    /// wakes it, so their sockets are read at once.
    fn give_back(&mut self, sp: &Split, slots: u32) {
        let Some(side) = self.split.as_mut() else {
            return;
        };
        let mut gave = false;
        for (slot, lane) in self.lanes.iter_mut().enumerate() {
            let bit = 1u32 << slot;
            if slots & side.held & bit != 0 {
                sp.swap(slot, lane);
                side.held &= !bit;
                sp.set(slot, split::THREAD);
                gave = true;
            }
        }
        if gave {
            sp.wake();
        }
    }

    /// The RX thread under the split, at its pass's start: takes the lanes
    /// the pump gave back, gives the ones it asks for, and says what it
    /// does with each slot ([`split::step`]); a held lane records what it
    /// places, for the pump's copies when it takes the slot. Without a
    /// split every slot is written.
    fn follow_split(&mut self) -> [Step; MAX_FLOWS] {
        let write = [Step::Write { take: false }; MAX_FLOWS];
        let Some(side) = self.split.as_mut().filter(|s| !s.pump) else {
            return write;
        };
        let Some(sp) = self.shared.split.get() else {
            return write;
        };
        let mut steps = write;
        let mut took = false;
        for (slot, lane) in self.lanes.iter_mut().enumerate() {
            let bit = 1u32 << slot;
            let step = split::step(
                sp.state(slot),
                side.held & bit != 0,
                self.kept[slot].waits(),
            );
            match step {
                Step::Write { take: true } => {
                    sp.swap(slot, lane);
                    side.held |= bit;
                    took = true;
                }
                Step::Give { held } => {
                    if held {
                        sp.swap(slot, lane);
                        side.held &= !bit;
                    }
                    sp.set(slot, split::GIVEN);
                }
                Step::Write { take: false } | Step::Copies | Step::Wait => {}
            }
            if side.held & bit != 0 {
                lane.tracks = true;
            }
            steps[slot] = step;
        }
        if took {
            self.routes_seen = None;
            self.refresh();
        }
        steps
    }

    /// The writer of an app that drains on its own consumer's thread
    /// (dstack #307): a packet is late, and a hole lost, against the time
    /// since its last drain instead of the pump's block.
    pub(super) fn for_app(shared: Arc<RxShared>) -> Self {
        Intake {
            app: true,
            ..Intake::new(shared)
        }
    }

    /// The drain of the pump (normal profile; before a block it drains with
    /// its step, [`Intake::drain_before_block`]) or of an app, at PTP time
    /// `now_ns` (`None`: the clock is not ready; packets are read and
    /// counted `unplaced`):
    /// the plans and routes that changed, then every slot that has a flow
    /// read until its socket is empty (at most [`PUMP_DRAIN`] datagrams, an
    /// app's at a known time 32 times that), the holes behind the playout given up. A slot whose flow is new is
    /// emptied first: what waited there came before the flow (counted
    /// `stray`). Never blocks. Returns `true` when every socket read was
    /// left empty (`false`: a slot hit its bound and has more; the
    /// pump drains it again at its next block, an idle drain at once).
    pub fn drain_into_rings(&mut self, now_ns: Option<u64>) -> bool {
        let gap = if self.app {
            let now = now_ns.map(|ns| clock::to_samples(ns, self.shared.rate));
            let gap = since(self.last_drain, now);
            self.last_drain = now;
            gap
        } else {
            None
        };
        self.drain(now_ns, gap)
    }

    /// The pump's drain at PTP time `now_ns`, just before it reads the
    /// block that starts `step` samples behind the playout point (now less
    /// the read point less the block's start: P, or P - H with the hand-off
    /// lead, dstack #476; the block when the wake is on time, plus how late
    /// it is): read as [`Intake::drain_into_rings`] reads, a
    /// packet late only when its first frame is behind the block's start
    /// (each flow's at its delay: past the playout point and that step),
    /// a hole lost only wholly behind it. The pump reads by its
    /// schedule, so a late wake reads first the block due that long ago:
    /// what came since the drain before is in time (dstack #477:
    /// presenter-listen's wakes 4-6 ms late at P 5 ms counted packets that
    /// arrived 0.3 ms old as late).
    pub fn drain_before_block(&mut self, now_ns: u64, step: u64) -> bool {
        self.drain(Some(now_ns), Some(step))
    }

    /// The drain of both, the reader's step `gap` ([`reads_apart`]).
    /// The drain of both, the reader's step `gap` ([`reads_apart`]).
    fn drain(&mut self, now_ns: Option<u64>, gap: Option<u64>) -> bool {
        self.datagrams = 0;
        self.gap = gap;
        let moves = self.shared.handles.moves();
        // dstack #464: a ring's receive times need the wall clock, read
        // with the ring's clock.
        let wall = (self.shared.stamps() || self.ring.is_some())
            .then(wall_now_ns)
            .flatten();
        let ring_now = self.ring.as_deref().map(ring::RingSide::clock_now);
        let mono = self.shared.now_ns();
        // dstack #464, the low-latency split: the lanes the RX thread gave.
        let split_shared = self.pump_splits().then(|| Arc::clone(&self.shared));
        let sp = split_shared.as_deref().and_then(|s| s.split.get());
        if let Some(sp) = sp {
            self.take_given(sp);
        }
        // A new flow's slot is emptied at this drain only, from the socket
        // it reads now: a group socket the RX thread joins later is new
        // and holds nothing of an older flow.
        let fresh = self.refresh();
        self.expire(now_ns);
        // dstack #464: each slot's mode at this drain (the ring taken out
        // while the slots read it).
        let mut ring = self.ring.take();
        let held = self.split.map_or(0, |s| s.held);
        let prepared = ring.as_deref_mut().is_some_and(|r| {
            let shared = &*self.shared;
            let split = self.split;
            let wanted: [Option<SocketAddrV4>; MAX_FLOWS] = std::array::from_fn(|s| {
                let port = shared.slot_ports.get(s).copied().unwrap_or(0);
                // Under the split a slot the RX thread holds is wanted by
                // its published plan.
                let plan = if owns(split, s) {
                    self.lanes.get(s).map(|l| l.plan)
                } else {
                    shared
                        .plans
                        .get(s)
                        .and_then(|c| c.read())
                        .map(|(_, w)| RxPlan::from_words(w))
                };
                // dstack #464: never a flow from this PC (local traffic).
                plan.and_then(|p| shared.ring_destination(p, port))
            });
            r.prepare(&shared.kring, &wanted, sp.map(|sp| (sp, held)))
        });
        // dstack #464: a ring closed before a drain read it once more: the
        // sockets of its slots hold copies of what they placed from it.
        let gone = ring
            .as_deref()
            .map_or([false; MAX_FLOWS], ring::RingSide::gone);
        for (lane, gone) in self.lanes.iter_mut().zip(gone) {
            if gone {
                lane.switch = SWITCH_DRAINS;
            }
        }
        if let Some(sp) = sp {
            // A lane taken while its pair left the table goes straight
            // back; once the ring is read no more, every lane does (none
            // was read) and no slot is asked for.
            let back = match ring.as_deref().filter(|_| prepared) {
                Some(r) => r.back(),
                None => {
                    for slot in (0..MAX_FLOWS).filter(|&s| !owns(self.split, s)) {
                        sp.cancel(slot);
                    }
                    held
                }
            };
            self.give_back(sp, back);
        }
        let idle = if sp.is_some() {
            ring::Mode::Away
        } else {
            ring::Mode::Socket
        };
        let modes: [ring::Mode; MAX_FLOWS] = std::array::from_fn(|slot| {
            ring.as_deref()
                .filter(|_| prepared)
                .map_or(idle, |r| r.mode(slot))
        });
        // dstack #464: a slot touching the ring records what it places, and
        // one on its socket beside a ring too: the filter may copy its pair
        // already, and a frame that came after this drain's head waits in
        // the ring for the drain where the slot joins it.
        for (lane, mode) in self.lanes.iter_mut().zip(modes) {
            if mode != ring::Mode::Away {
                lane.tracks = prepared;
            }
        }
        let handles: [Option<u64>; MAX_FLOWS] = std::array::from_fn(|slot| {
            let lane = self.lanes.get(slot).filter(|l| l.plan.src.is_some())?;
            let own = self.shared.sockets.get(slot).map(handle_of);
            let (handle, of) = self.shared.handles.get(slot)?;
            pick(lane.plan.group, handle, of, own)
        });
        // dstack #526: each read timed, each slot's count and cap noted.
        let mut shape = DrainShape::default();
        let mut got = [0usize; MAX_FLOWS];
        let mut capped = [false; MAX_FLOWS];
        let mut left = [false; MAX_FLOWS];
        let reads = if self.app && now_ns.is_some() {
            APP_READS
        } else {
            1
        };
        // Before the ring's head is read (dstack #464), for the slots that
        // touch the ring only: the emptying of a new flow's slot, a ring
        // slot's socket copies dropped, a slot coming to the ring read from
        // its socket. The filter puts a frame into the ring before it hands
        // it up, so each of them is in the ring at or below the head read
        // after. A socket slot keeps the order it has without a ring (its
        // new flow's emptying just before its read, in the loop below).
        for (slot, &fresh) in fresh.iter().enumerate() {
            let start = self.datagrams;
            // The split: the RX thread drops a ring slot's copies and reads
            // a leaving slot's socket; the pump reads a socket only to take
            // a slot to the ring.
            let socket_free = match modes[slot] {
                ring::Mode::Socket | ring::Mode::Away => false,
                ring::Mode::ToRing => true,
                ring::Mode::Ring | ring::Mode::FromRing => sp.is_none(),
            };
            if !socket_free {
                continue;
            }
            let Some(handle) = handles[slot] else {
                continue;
            };
            let Some(stats) = self.shared.lanes.get(slot) else {
                continue;
            };
            if fresh {
                let read = |buf: &mut [u8]| shape.time(|| recv_handle(handle, buf));
                let dropped = discard(stats, &mut self.buf[..], PUMP_DRAIN, read);
                capped[slot] = dropped == PUMP_DRAIN;
                self.datagrams += dropped;
            }
            match modes[slot] {
                ring::Mode::Ring => {
                    // Copy mode: the socket got the same packets; dropped
                    // (counted `copies`), so none is placed twice.
                    let read = |buf: &mut [u8]| shape.time(|| recv_handle(handle, buf));
                    let copies = &self.shared.kring.counts.copies;
                    self.datagrams +=
                        discard_into(stats, copies, &mut self.buf[..], PUMP_DRAIN, read);
                }
                ring::Mode::ToRing => {
                    // The packets from before the filter took the pair are
                    // only here; the ring's copies of them are dropped.
                    let read = |buf: &mut [u8]| shape.time(|| recv_handle(handle, buf));
                    left[slot] |=
                        !self.receive_all(slot, (now_ns, mono, wall), handle, reads, read);
                    self.lanes[slot].switch = SWITCH_DRAINS;
                }
                ring::Mode::Socket | ring::Mode::FromRing | ring::Mode::Away => {}
            }
            got[slot] = self.datagrams - start;
        }
        let batch = ring.as_deref_mut().filter(|_| prepared).map(|r| {
            r.window(
                &self.shared.kring,
                ring_now.unwrap_or(0),
                wall,
                reads * PUMP_DRAIN,
            )
        });
        for slot in 0..MAX_FLOWS {
            if modes[slot] == ring::Mode::Away
                || self.lanes.get(slot).is_none_or(|l| l.plan.src.is_none())
            {
                continue;
            }
            let handle = handles[slot];
            let start = self.datagrams;
            let from_ring = |intake: &mut Intake| {
                let (Some(r), Some(b)) = (ring.as_deref(), batch.as_ref()) else {
                    return false;
                };
                let mut cursor = b.from;
                let read = |buf: &mut [u8]| r.read(slot, &mut cursor, b, buf);
                let at = (now_ns, mono, b.wall_ns);
                !intake.receive_all(slot, at, ring::RING_SOCKET, reads, read)
            };
            match modes[slot] {
                ring::Mode::Ring | ring::Mode::ToRing => left[slot] |= from_ring(self),
                ring::Mode::FromRing => {
                    // Leaving the ring: what it holds read once more, then
                    // the socket's packets not placed already (under the
                    // split the RX thread's, once the lane is back).
                    left[slot] |= from_ring(self);
                    self.lanes[slot].switch = SWITCH_DRAINS;
                    if let Some(handle) = handle.filter(|_| sp.is_none()) {
                        let read = |buf: &mut [u8]| shape.time(|| recv_handle(handle, buf));
                        left[slot] |=
                            !self.receive_all(slot, (now_ns, mono, wall), handle, reads, read);
                    }
                }
                ring::Mode::Away => {}
                ring::Mode::Socket => {
                    let (Some(handle), Some(stats)) = (handle, self.shared.lanes.get(slot)) else {
                        continue;
                    };
                    // A new flow's slot emptied just before its read, slot
                    // by slot, as without a ring.
                    if fresh[slot] {
                        let read = |buf: &mut [u8]| shape.time(|| recv_handle(handle, buf));
                        let dropped = discard(stats, &mut self.buf[..], PUMP_DRAIN, read);
                        capped[slot] = dropped == PUMP_DRAIN;
                        self.datagrams += dropped;
                    }
                    let read = |buf: &mut [u8]| shape.time(|| recv_handle(handle, buf));
                    left[slot] |=
                        !self.receive_all(slot, (now_ns, mono, wall), handle, reads, read);
                }
            }
            got[slot] += self.datagrams - start;
            let read = u64::try_from(got[slot]).unwrap_or(u64::MAX);
            shape.slot(read, capped[slot] || left[slot]);
            #[cfg(test)]
            after_slot(slot);
        }
        // dstack #464: a switch's copies are looked for at this drain and
        // the next only.
        for (slot, lane) in self.lanes.iter_mut().enumerate() {
            if owns(self.split, slot) {
                lane.switch = lane.switch.saturating_sub(1);
            }
        }
        // The split: a leaving slot whose packets this drain did not read
        // whole (a slot stopped at `PUMP_DRAIN`) stays leaving; its lane goes
        // back only after a drain read every packet up to a head it read
        // after the slot left.
        let leaving = (0..MAX_FLOWS)
            .filter(|&s| sp.is_some() && modes[s] == ring::Mode::FromRing)
            .fold(0u32, |m, s| m | 1 << s);
        let keep = if batch.is_some_and(|b| b.whole) {
            0
        } else {
            leaving
        };
        if prepared && let Some(r) = ring.as_deref_mut() {
            r.finish(&self.shared.kring, batch, keep);
        }
        self.ring = ring;
        if let Some(sp) = sp {
            // A slot taken to the ring is the pump's now (the RX thread
            // drops its socket's copies from here on); a slot that left goes
            // back with its switch on, the RX thread dropping what this side
            // placed.
            let mut taken = false;
            for slot in (0..MAX_FLOWS).filter(|&s| modes[s] == ring::Mode::ToRing) {
                sp.set(slot, split::RING);
                taken = true;
            }
            // The RX thread drops the copies from now on: at once, not
            // after its poll's longest wait (the socket's readiness it saw
            // while the slot was given waits for its next pass).
            if taken {
                sp.wake();
            }
            for (slot, lane) in self.lanes.iter_mut().enumerate() {
                if leaving & !keep & (1 << slot) != 0 {
                    lane.switch = SWITCH_DRAINS;
                }
            }
            self.give_back(sp, leaving & !keep);
        }
        if let Some(r) = self.ring.as_deref_mut() {
            r.settle(&self.shared.kring);
        }
        let emptied = !left.iter().any(|&l| l);
        shape.datagrams = u64::try_from(self.datagrams).unwrap_or(u64::MAX);
        self.shape = shape;
        // dstack #524: the queued resends, after the reads (an original
        // that waited in its socket wins and counts reordered), and what
        // is still open is asked once it is judged.
        self.take_resends(now_ns);
        self.expire(now_ns);
        self.ask(now_ns, mono);
        self.shared.handles.ack(moves);
        emptied
    }

    /// The datagrams the last [`Intake::drain_into_rings`] (or the RX
    /// thread's last pass) read from its sockets, every one (placed, stray,
    /// refused, or emptied from a new flow's slot): the drain's work
    /// (dstack #354).
    pub fn datagrams(&self) -> usize {
        self.datagrams
    }

    /// The last pump or app drain's shape ([`DrainShape`], dstack #526):
    /// its datagrams, slots, largest slot and its cap, its reads' longest
    /// time and slow ones. The RX thread's pass leaves it.
    pub fn shape(&self) -> DrainShape {
        self.shape
    }

    /// The RX thread's part of its pass, for the slots in `ready` (one bit
    /// each), each read from its group's socket in `joined` while it has
    /// one, else its own in `sockets` (the ones its poll registered): read
    /// as [`Intake::drain_into_rings`] reads; returns the slots that still
    /// have datagrams, and of them the ones this thread may not read now
    /// (the low-latency split, `rx/split.rs`: a slot handed between the
    /// writers; its datagrams wait for its writer, the thread's wait is not
    /// cut short for them). Under the split a slot the pump reads from the
    /// ring has its socket's copies dropped here.
    pub(super) fn pass(
        &mut self,
        ready: u32,
        at: (Option<u64>, u64, Option<u64>),
        sockets: &[mio::net::UdpSocket],
        joined: &[Option<(SocketAddrV4, mio::net::UdpSocket)>],
    ) -> (u32, u32) {
        let now_ns = at.0;
        self.datagrams = 0;
        let moves = self.shared.handles.moves();
        // Under the split a lane given to the pump goes with its plan read
        // (a new flow's is this thread's to take on, as without a ring).
        self.refresh();
        let steps = self.follow_split();
        self.expire(now_ns);
        let mut left = ready;
        let mut blocked = 0;
        // dstack #464: the ring slots' copies wait for their visit, whatever
        // arrived, and stay marked waiting: their sockets are read past the
        // poll, so once back from the ring a slot is read through it (which
        // arms it again) without an arrival telling.
        let copies: u32 = (0..MAX_FLOWS)
            .filter(|&slot| steps[slot] == Step::Copies)
            .fold(0, |bits, slot| bits | 1 << slot);
        self.copying = copies != 0;
        self.reading = (0..MAX_FLOWS).any(|slot| {
            matches!(steps[slot], Step::Write { .. }) && self.lanes[slot].plan.src.is_some()
        });
        let visit = if self.copying {
            self.visits.due(at.1)
        } else {
            None
        };
        left |= copies;
        blocked |= copies;
        let mut todo = (ready & !copies) | visit.map_or(0, |_| copies);
        while todo != 0 {
            let slot = todo.trailing_zeros() as usize;
            todo &= todo - 1;
            let bit = 1u32 << slot;
            let (socket, group) = match joined.get(slot) {
                Some(Some((group, s))) => (Some(s), Some(*group)),
                _ => (sockets.get(slot), None),
            };
            // dstack #464: one the copies' drop kept from the socket of the
            // slot's former flow is no packet of this one.
            if self.kept[slot].of(group)
                && let Some(stats) = self.shared.lanes.get(slot)
            {
                stats.stray.fetch_add(1, Ordering::Relaxed);
            }
            match steps[slot] {
                Step::Write { .. } => {
                    // dstack #464: what the copies' drop put back comes
                    // first (none without the split).
                    let mut kept = std::mem::take(&mut self.kept[slot]);
                    let emptied = socket.is_none_or(|s| {
                        self.receive(slot, at, handle_of(s), DRAIN, |buf| {
                            kept.read(buf, |buf| recv_stamped(s, buf))
                        })
                    });
                    self.kept[slot] = kept;
                    if emptied {
                        left &= !bit;
                        // dstack #464: a switch from the ring looks for
                        // copies until the socket was emptied twice.
                        if let Some(lane) = self.lanes.get_mut(slot) {
                            lane.switch = lane.switch.saturating_sub(1);
                        }
                    }
                }
                Step::Copies => {
                    let shared = &*self.shared;
                    // The slot's destination by its published plan: a copy
                    // is dropped only while the filter still puts it into
                    // the ring (not detached, the pair in the active set,
                    // `kring::Shared::copies`), so a datagram that came
                    // after a detach or a narrowing's IOCTL waits for the
                    // pump's next drain to give the slot back.
                    let port = shared.slot_ports.get(slot).copied().unwrap_or(0);
                    let pair = shared
                        .plans
                        .get(slot)
                        .and_then(|c| c.read())
                        .and_then(|(_, w)| shared.ring_destination(RxPlan::from_words(w), port));
                    if let (Some(s), Some(sp), Some(stats), Some(pair)) =
                        (socket, shared.split.get(), shared.lanes.get(slot), pair)
                    {
                        let handle = handle_of(s);
                        let (_, n) = split::drop_copies(
                            stats,
                            &self.shared.kring.counts.copies,
                            &mut self.buf[..],
                            visit.unwrap_or(0),
                            &mut self.kept[slot],
                            |buf| recv_handle(handle, buf),
                            || sp.state(slot) == split::RING && shared.kring.copies(pair),
                        );
                        self.datagrams += n;
                    }
                }
                Step::Give { .. } | Step::Wait => blocked |= bit,
            }
        }
        // Holes behind the playout are lost before and after the reads: a
        // packet for a hole the pump already read is late, no reorder.
        // dstack #524: the resends first, the asks after (under the split
        // the pump's: one taker of the resends' queue; a low-latency device
        // never asks).
        if self.splits() {
            self.expire(now_ns);
            return (left, blocked);
        }
        self.take_resends(now_ns);
        self.expire(now_ns);
        self.ask(now_ns, at.1);
        self.shared.handles.ack(moves);
        (left, blocked)
    }

    /// At PTP time `now_ns` (`None`: our clock is not ready, nothing to
    /// do), each flow's holes wholly behind its playout point (its latency
    /// and the reader's step before now, [`reads_apart`]) are lost: the
    /// reader has read past them (dstack #278).
    fn expire(&mut self, now_ns: Option<u64>) {
        let Some(ns) = now_ns else { return };
        let now = clock::to_samples(ns, self.shared.rate);
        let split = self.split;
        for (slot, (lane, stats)) in self
            .lanes
            .iter_mut()
            .zip(self.shared.lanes.iter())
            .enumerate()
        {
            if !owns(split, slot) {
                continue;
            }
            let limit = u64::from(lane.plan.latency) + reads_apart(lane.plan.block, self.gap);
            lane.holes
                .expire(now.saturating_sub(limit), |a, b| count_lost(stats, a, b));
        }
    }

    /// Reads the plans that changed (a new one resets its slot, a new flow
    /// restarts its rings: dstack #234) and the routes
    /// ([`Intake::retarget`]); returns the slots whose flow is new.
    fn refresh(&mut self) -> [bool; MAX_FLOWS] {
        let shared = &*self.shared;
        // dstack #234: the slots whose flow is new; their rings restart.
        let mut fresh = [false; MAX_FLOWS];
        let split = self.split;
        for (slot, (lane, cell)) in self.lanes.iter_mut().zip(&shared.plans).enumerate() {
            // Under the split, the other writer's slots are its to read.
            if !owns(split, slot) {
                continue;
            }
            if lane.seen != Some(cell.version())
                && let Some((version, w)) = cell.read()
            {
                let plan = RxPlan::from_words(w);
                if plan != lane.plan {
                    fresh[slot] = new_flow(lane.plan, plan);
                    lane.plan = plan;
                    lane.source = None;
                    lane.end = None;
                    lane.restart = false;
                    lane.read_at = None;
                    lane.asks.clear();
                    lane.fpp = 0;
                    lane.switch = 0;
                    lane.placed.clear();
                    if let Some(stats) = shared.lanes.get(slot) {
                        stats.source.store(0, Ordering::Relaxed);
                        stats.heard.store(0, Ordering::Release);
                        // The old flow's open holes never fill now.
                        lane.holes.clear(|a, b| count_lost(stats, a, b));
                    }
                }
                lane.seen = Some(version);
            }
        }
        self.retarget();
        // The writer restarts the rings of a new flow itself, before this
        // pass writes: a restart of the publish's alone would be undone by
        // the old flow's packets written meanwhile (dstack #234).
        for (lane, _) in self.lanes.iter().zip(fresh).filter(|(_, f)| *f) {
            for &(_, rx) in &lane.targets {
                self.shared.rings[rx].restart();
            }
        }
        fresh
    }

    /// After the routes changed (their version moves once
    /// [`RxShared::publish`] wrote them all), which RX channels each slot
    /// feeds; a channel routed anew restarts its ring (dstack #234).
    fn retarget(&mut self) {
        let shared = &*self.shared;
        let version = shared.routes_version.load(Ordering::Acquire);
        if self.routes_seen == Some(version) {
            return;
        }
        for lane in &mut self.lanes {
            lane.targets.clear();
        }
        for (rx, (cell, had)) in shared.routes.iter().zip(&mut self.routes_had).enumerate() {
            let word = cell.load(Ordering::Acquire);
            if let Some(r) = RxRoute::from_word(word)
                && r.slot < MAX_CHANNELS
                && let Some(lane) = self.lanes.get_mut(r.flow)
            {
                lane.targets.push((r.slot, rx));
                // Under the split only the slot's writer restarts its rings.
                if *had != word && owns(self.split, r.flow) {
                    shared.rings[rx].restart();
                }
            }
            *had = word;
        }
        self.routes_seen = Some(version);
    }

    /// [`Intake::receive`] of a drain: up to `reads` times [`PUMP_DRAIN`]
    /// datagrams, all judged against the drain's one step.
    fn receive_all(
        &mut self,
        slot: usize,
        at: (Option<u64>, u64, Option<u64>),
        socket: u64,
        reads: usize,
        mut read: impl FnMut(&mut [u8]) -> io::Result<Received>,
    ) -> bool {
        (0..reads).any(|_| self.receive(slot, at, socket, PUMP_DRAIN, &mut read))
    }

    /// Reads up to `cap` datagrams of flow slot `slot` with `read` from the
    /// socket whose [`handle_of`] is `socket`, at `at`: (PTP now, `mono` the
    /// reader's clock ([`RxShared::now_ns`]), `wall` the read's wall clock,
    /// ns since 1970); `true` when it read no more (none left, or a read
    /// error). The hot path: no allocation, no lock, no log.
    fn receive(
        &mut self,
        slot: usize,
        at: (Option<u64>, u64, Option<u64>),
        socket: u64,
        cap: usize,
        mut read: impl FnMut(&mut [u8]) -> io::Result<Received>,
    ) -> bool {
        debug_assert!(cap <= PUMP_DRAIN, "a read's packets fit `seen`");
        let (now_ns, mono, wall) = at;
        let Intake {
            shared,
            lanes,
            buf,
            frames,
            gap,
            seen,
            datagrams,
            ..
        } = self;
        let (Some(lane), Some(stats)) = (lanes.get_mut(slot), shared.lanes.get(slot)) else {
            return true;
        };
        let rate = shared.rate;
        let rings: &[Ring] = &shared.rings;
        let now = now_ns.map(|ns| (ns, clock::to_samples(ns, rate)));
        let count = |a: &AtomicU64| {
            a.fetch_add(1, Ordering::Relaxed);
        };
        // dstack #350: the time since the slot's last read that left this
        // same socket empty brackets the arrival of what this one reads (a
        // socket read first now, a group's, may hold older datagrams).
        let since = now_ns
            .zip(lane.read_at.filter(|&(_, s)| s == socket))
            .map(|(n, (t, _))| n.saturating_sub(t));
        // dstack #524: the test's wire loss, read once a read.
        let drop_every = shared.resend.drop_every.load(Ordering::Relaxed);
        let mut placed = 0;
        let mut done = false;
        let mut emptied = false;
        for _ in 0..cap {
            let received = read(&mut buf[..]);
            if received.is_ok() {
                *datagrams += 1;
            }
            let (n, from, at_ns) = match received {
                Ok(Received {
                    len,
                    from: Some(from),
                    at_ns,
                }) => (len, from, at_ns),
                Ok(_) => {
                    count(&stats.stray);
                    continue;
                }
                Err(e) => {
                    // Would block: none left. Anything else (an unconnected
                    // UDP socket reports none we know of) is counted and
                    // ends this slot's reads for the pass; only an empty
                    // socket brackets the next read's arrivals.
                    done = true;
                    emptied = e.kind() == ErrorKind::WouldBlock;
                    if !emptied {
                        count(&stats.recv_errors);
                    }
                    break;
                }
            };
            if lane.plan.src != Some(*from.ip()) {
                count(&stats.stray);
                continue;
            }
            if shared.test_drops(drop_every) {
                continue;
            }
            let nslots = usize::from(lane.plan.nslots);
            let datagram = &buf[..n];
            let header = packet::read_header(datagram);
            let read = (n <= MAX_DATAGRAM && nslots <= MAX_CHANNELS)
                .then(|| {
                    packet::read_frames(datagram, nslots, usize::from(lane.plan.bps), |f, s, v| {
                        frames[s][f] = v;
                    })
                    .ok()
                })
                .flatten();
            let (Some((secs, sub)), Some(nframes @ 1..)) = (header, read) else {
                count(&stats.refused);
                continue;
            };
            // dstack #464: at a switch between the socket and the kernel
            // ring, what the other source placed already is a copy. The
            // clock on another time base (dstack #379, #489) ends the switch:
            // the old positions mean nothing there, and `place` starts the
            // flow over.
            if lane.switch > 0
                && let Some((_, now)) = now
            {
                let pos = clock::from_stamp(secs, sub, rate, now);
                let end = pos.saturating_add(nframes as u64);
                if switch_ends(lane.end, pos, now) {
                    lane.switch = 0;
                    lane.placed.clear();
                } else if lane.placed.covers(pos, end) {
                    count(&shared.kring.counts.copies);
                    continue;
                } else if lane.end.is_none_or(|e| pos >= e) {
                    lane.switch = 0;
                }
            }
            count(&stats.packets);
            if lane.source != Some(from) {
                stats
                    .source
                    .store(source_word(Some(from)), Ordering::Relaxed);
                lane.source = Some(from);
            }
            stats.heard.store(mono.saturating_add(1), Ordering::Release);
            let wake = wake_delay_ns(wall, at_ns);
            if let Some(w) = wake {
                stats.max_wake_ns.fetch_max(w, Ordering::Relaxed);
                stats.wake_peak_ns.fetch_max(w, Ordering::Relaxed);
            }
            let Some((now_ns, now)) = now else {
                count(&stats.unplaced);
                // dstack #447: it came, unplaced (an idle drain, a clock not
                // ready): the next placed packet starts the sequence again
                // instead of opening a hole across what came (dsg's false
                // gaps; `place`).
                lane.restart = true;
                continue;
            };
            let step = reads_apart(lane.plan.block, *gap);
            let pos = place(PlaceArgs {
                stats,
                lane,
                rings,
                rate,
                frames,
                now_ns,
                now,
                secs,
                sub,
                nframes,
                nslots,
                wake,
                at_ns,
                step,
                mono,
            });
            // dstack #464: what a slot touching the ring placed, for a
            // switch's copies.
            if lane.tracks
                && let Some(pos) = pos
            {
                lane.placed.add(pos, pos.saturating_add(nframes as u64));
            }
            if let Some(pos) = pos
                && let Some(s) = seen.get_mut(placed)
            {
                *s = Seen { pos, wake };
                placed += 1;
            }
        }
        if let Some(ns) = now_ns {
            record_arrivals(stats, rate, ns, since, &seen[..placed]);
        }
        lane.read_at = now_ns.filter(|_| emptied).map(|t| (t, socket));
        done
    }
}

/// The reader's step, samples: how far past a flow's playout point it may
/// have read when the writer places a packet. The RX thread's is the
/// plan's `block`; the pump's is its next block's distance behind the
/// playout point (the block, plus how late its wake is: it reads by its
/// schedule, dstack #477); an app that drains on its own consumer's thread
/// (dstack #307) reads up to its drain's now less P, so its step is the
/// time since its last drain. `gap` is the drain's (`None`: the block).
pub(super) fn reads_apart(block: u16, gap: Option<u64>) -> u64 {
    gap.unwrap_or(u64::from(block))
}

/// Whether a slot's switch between its socket and the kernel RX ring stops
/// looking for copies at a packet at `pos` (dstack #464): the clock at
/// `now` moved to another time base (the flow's furthest `end` a ring or
/// more past it, dstack #379), or the packet is a ring or more from it
/// either way (#489). The old positions mean nothing then.
pub(super) fn switch_ends(end: Option<u64>, pos: u64, now: u64) -> bool {
    end.is_some_and(|e| crate::media::ring::went_back(e, now)) || holes::apart(pos, now)
}

/// Samples from `last` to `now` (`None` when either is unknown or the
/// clock went back).
pub(super) fn since(last: Option<u64>, now: Option<u64>) -> Option<u64> {
    now?.checked_sub(last?)
}

/// Which socket the pump reads for a slot whose plan names `group`: the
/// slot's own (`own`) without a group; with one, the RX thread's group
/// socket `handle` when it is that group's (`of`, the group's
/// [`source_word`]), the own socket while no group socket is open (a join
/// that failed reads as the RX thread does), and none while the RX thread
/// still holds another group's socket (it has not regrouped yet: those
/// datagrams are not this flow's).
pub(super) fn pick(
    group: Option<SocketAddrV4>,
    handle: u64,
    of: u64,
    own: Option<u64>,
) -> Option<u64> {
    match group {
        None => own,
        Some(_) if handle == 0 => own,
        Some(g) if of == source_word(Some(g)) => Some(handle),
        Some(_) => None,
    }
}

/// Reads and drops up to `cap` datagrams with `read` (they came before
/// the slot's flow, or to a slot without one), each counted `stray`; a
/// failure other than an empty socket counts `recv_errors` and ends it.
/// Returns how many it dropped.
pub(super) fn discard(
    stats: &RxStats,
    buf: &mut [u8],
    cap: usize,
    read: impl FnMut(&mut [u8]) -> io::Result<Received>,
) -> usize {
    discard_into(stats, &stats.stray, buf, cap, read)
}

/// [`discard`], each datagram counted in `dropped` (`stray`, or a
/// ring-read slot's socket copies, dstack #464); a failure still counts the
/// slot's `recv_errors`.
pub(super) fn discard_into(
    stats: &RxStats,
    dropped: &AtomicU64,
    buf: &mut [u8],
    cap: usize,
    mut read: impl FnMut(&mut [u8]) -> io::Result<Received>,
) -> usize {
    for n in 0..cap {
        match read(buf) {
            Ok(_) => {
                dropped.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) => {
                if e.kind() != ErrorKind::WouldBlock {
                    stats.recv_errors.fetch_add(1, Ordering::Relaxed);
                }
                return n;
            }
        }
    }
    cap
}

/// One well-formed packet of a flow, read at PTP time `now_ns` (`now` in
/// samples), to place.
struct PlaceArgs<'a> {
    stats: &'a RxStats,
    lane: &'a mut Lane,
    rings: &'a [Ring],
    rate: u32,
    frames: &'a [[i32; FRAMES_MAX]; MAX_CHANNELS],
    now_ns: u64,
    now: u64,
    secs: u32,
    sub: u32,
    nframes: usize,
    nslots: usize,
    wake: Option<u64>,
    at_ns: Option<u64>,
    /// The reader's step, samples ([`reads_apart`]).
    step: u64,
    /// The reader's clock at the read, ns ([`RxShared::now_ns`]).
    mono: u64,
}

/// A packet judged and placed at the read: `late` and `wire_late`, the
/// network latency and the minute's windows, its holes, its samples
/// written into the rings routed to its slots, and its write delay;
/// returns its first frame's position, `None` for a packet a ring or more
/// from now (another time base's, dstack #489: no measure of its flow's
/// holes, ages or network latency; still `late` when behind). Its ages
/// are recorded once the slot's read is done ([`record_arrivals`], dstack
/// #350). No allocation, no lock, no log.
#[cfg_attr(iem_rtsan, sanitize(realtime = "nonblocking"))]
fn place(p: PlaceArgs<'_>) -> Option<u64> {
    let PlaceArgs {
        stats,
        lane,
        rings,
        rate,
        frames,
        now_ns,
        now,
        secs,
        sub,
        nframes,
        nslots,
        wake,
        at_ns,
        step,
        mono,
    } = p;
    let count = |a: &AtomicU64| {
        a.fetch_add(1, Ordering::Relaxed);
    };
    let pos = clock::from_stamp(secs, sub, rate, now);
    // dstack #379, #489: a packet a ring or more past or behind now is
    // another time base's.
    let other = holes::apart(pos, now);
    // `late` is the reader's verdict, judged at the read.
    let lateness = now.saturating_sub(pos);
    let limit = u64::from(lane.plan.latency) + step;
    let late = lateness > limit;
    if late {
        count(&stats.late);
    }
    if let Some(w) = wake.filter(|_| !other) {
        if wire_late(now_ns, w, pos, rate, limit) {
            count(&stats.wire_late);
        }
        let network = netlat::network_latency_ns(now_ns, w, ns_of(pos, rate));
        stats.network.record(network);
        stats.network_minute.record(network);
        // The minute's two windows hold the same packets.
        stats.wake_minute.record(w);
    }
    let end = pos.saturating_add(nframes as u64);
    // dstack #379, #489: the clock moved to another base under the flow
    // (back a ring or more, or past its end a ring more than the reader's
    // clock moved since that end); start it over.
    let since = clock::to_samples(mono.saturating_sub(lane.end_mono), rate);
    let lost = |a, b| count_lost(stats, a, b);
    holes::follow_clock(&mut lane.end, &mut lane.holes, now, since, lost);
    // dstack #447: packets came unplaced since the furthest end; it no
    // longer marks where this one follows (after the clock's check above,
    // so a time base gone back meanwhile still loses the old holes).
    if lane.restart {
        lane.restart = false;
        lane.end = None;
    }
    // dstack #278: holes, reorders and gaps; another base's packet is no
    // measure of them.
    let placed = if other {
        holes::Placed::default()
    } else {
        let was = lane.end;
        let placed = holes::place(&mut lane.end, &mut lane.holes, pos, end, !late, lost);
        if lane.end != was {
            lane.end_mono = mono;
        }
        // dstack #524: a NACK counts its holes' packets by this.
        lane.fpp = u16::try_from(nframes).unwrap_or(u16::MAX);
        placed
    };
    if placed.out_of_order {
        count(&stats.out_of_order);
    }
    if placed.reordered {
        count(&stats.reordered);
    }
    let mut read_before = false;
    let mut wrote = false;
    for &(s, rx) in &lane.targets {
        if s < nslots
            && let Some(ring) = rings.get(rx)
        {
            read_before |= ring.write_at(pos, &frames[s][..nframes]).late > 0;
            wrote = true;
        }
    }
    if read_before {
        count(&stats.late_at_read);
    }
    // dstack #234: the kernel's receive time to the writes' end (one more
    // wall-clock read, only for a stamped packet that reached a ring).
    if wrote
        && wake.is_some()
        && let Some(delay) = wake_delay_ns(wall_now_ns(), at_ns)
    {
        stats.write_minute.record(delay);
    }
    (!other).then_some(pos)
}

/// The packets one slot's read placed at PTP time `now_ns`, `since` the
/// time since its last read that left the socket empty, and each one's
/// age at its arrival ([`arrival_age_ns`], dstack #350): the heartbeat's
/// lateness (0x8003) and peak, samples, the judge (the least, ns) and the
/// mean age; the rest of its age at the read is its read wait (summed,
/// counted and peaked apart). No allocation, no lock, no log.
#[cfg_attr(iem_rtsan, sanitize(realtime = "nonblocking"))]
fn record_arrivals(stats: &RxStats, rate: u32, now_ns: u64, since: Option<u64>, seen: &[Seen]) {
    let at_read = |s: &Seen| now_ns.saturating_sub(ns_of(s.pos, rate));
    let Some(newest) = seen.iter().map(at_read).min() else {
        return;
    };
    for s in seen {
        let read_age = at_read(s);
        let age = arrival_age_ns(read_age, s.wake, since, newest);
        let wait = read_age - age;
        // The arrival on our clock, in samples past the first frame, and
        // the read's: the peak at the read bounds a burst the bracket
        // reads as on time (Windows).
        let lateness = wire_lateness(now_ns, wait, s.pos, rate);
        stats.max_lateness.fetch_max(lateness, Ordering::Relaxed);
        stats.lateness_peak.fetch_max(lateness, Ordering::Relaxed);
        let at_read_samples = wire_lateness(now_ns, 0, s.pos, rate);
        stats
            .lateness_at_read_peak
            .fetch_max(at_read_samples, Ordering::Relaxed);
        // The judge: the packet's own stamp in ns against its arrival on
        // our clock; the same age summed and counted for its mean (#342).
        stats.min_lateness_ns.0.fetch_min(age, Ordering::Relaxed);
        stats.ages.record(age);
        stats.read_waits.record(wait);
        stats.read_wait_peak_ns.fetch_max(wait, Ordering::Relaxed);
    }
}
