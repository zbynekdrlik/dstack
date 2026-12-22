// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The low-latency profile's two ring writers while a kernel RX ring is
//! open (dstack #464, `kring.rs`): the engine's pump writes the flow slots
//! the filter's table holds, from the ring, per block and with no system
//! call; the RX thread writes every other slot from its socket, as without
//! a ring, and empties the ring slots' sockets of their copies (copy mode).
//!
//! **One writer per slot at any time.** Each slot has a state ([`Split`]'s
//! word) and its writer's view, the [`Lane`], lives in exactly one of three
//! places: the RX thread's [`super::Intake`], the pump's, or the slot's
//! mail between them. The writer that holds the lane is the only one that
//! places the slot's packets, refreshes its plan, restarts its rings or
//! counts its holes; the other one leaves the slot alone.
//!
//! | state     | lane held by | the pump                        | the RX thread                       |
//! |-----------|--------------|---------------------------------|-------------------------------------|
//! | [`THREAD`]  | RX thread  | its ring packets are copies     | reads its socket, places            |
//! | [`ASK`]     | RX thread  | asked for it (table holds it)   | gives the lane at its next pass (one later with a datagram kept, [`Kept`]) |
//! | [`GIVEN`]   | mail/pump  | takes it: `ToRing` (one socket read) | leaves the socket alone        |
//! | [`RING`]    | pump       | reads it from the ring          | drops the socket's copies ([`Visits`]) |
//! | [`LEAVING`] | pump       | `FromRing`: the ring once more  | leaves the socket alone             |
//!
//! A slot moves to the ring when the pump finds its destination in the
//! filter's table (`ASK`); the RX thread then gives the lane (`GIVEN`)
//! and the pump's next drain reads the socket once before the head and the
//! ring after it, the packets the RX thread placed dropped as copies
//! (v0.6.300's `ToRing`: `Lane::switch`, `Lane::placed`, which the RX
//! thread records while a ring is open), then `RING`. A slot leaves when
//! its pair leaves the table, its flow goes, or the ring detaches: the
//! pump marks it `LEAVING` BEFORE it says which table it applies (so the
//! narrowing's IOCTL waits for it, `kring::Shared::program`) and before
//! it reads the head, reads the ring's packets once more, and gives the
//! lane back with the switch on (`THREAD`) only after a drain that read
//! the whole window; the RX thread then places its socket's datagrams but
//! the copies of what the pump placed (v0.6.300's `FromRing`).
//!
//! **No packet lost at a copy's drop.** The RX thread drops a datagram as a
//! copy only after it read it from the socket, a SeqCst fence, and a read
//! of the state still `RING`, the ring not detached and the slot's
//! pair still in the active set (`kring::Shared::copies`, [`drop_copies`]);
//! the pump stores `LEAVING`, fences, and only then reads the head. Of the
//! two, one sees the other (a store-fence-load pair on each side, as
//! `kring::Shared`'s narrowing): a datagram dropped was in the socket while
//! the state was still `RING`, so its frame (the filter puts a frame into
//! the ring before it hands it up, `driver/rxring.c`) is at or below the
//! head the leaving drain reads, and that drain places it. The pump learns
//! of a detach or a narrowing only at its next drain, while the filter
//! stops copying at once (a narrowing's IOCTL goes out at once while the
//! pump is between drains): the detach word and the active set (written
//! before the IOCTL, then a fence) are read after the same fence, so a
//! datagram that came after either is never dropped: the one the drop has
//! read already goes back in front of the socket ([`Kept`]), the rest stays
//! in it, until the pump's next drain gives the slot back. Only the RX
//! thread reads a `RING` slot's socket and the one kept.
//!
//! **The pump's system calls.** None per block for a ring slot. Only at a
//! switch: the `ToRing` drain's one socket read (what came before the
//! filter took the pair is only there), the lane's mail (an uncontended
//! lock: the states hand the mail to one side at a time) and a wake of
//! the RX thread when a slot goes to the ring or comes back to it, so it
//! acts at once, not after the poll's longest wait. While the ring carries
//! every flow the thread sleeps to its next visit ([`Visits`]) and sees the
//! wake then, at most [`COPIES_NS`] later.
//!
//! **The adapter's rings.** The filter has 4 an adapter, taken in the
//! order the devices start; a device with no RX channel takes none, one
//! with RX channels opens its ring at its start (flows or not yet). Every
//! reason for no ring is an INFO line in the low-latency claim.
//!
//! Without a ring nothing of this exists: the RX thread claims the rings
//! as before (`RxShared::thread_intake`).

use std::io::{self, ErrorKind};
use std::net::SocketAddrV4;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering, fence};
use std::sync::{Mutex, OnceLock, PoisonError};

use super::MAX_FLOWS;
use super::counts::RxStats;
use super::intake::ring::Mode;
use super::lane::Lane;
use super::socket::Received;

/// The RX thread holds the slot's lane and writes it.
pub(super) const THREAD: u8 = 0;
/// The pump asks for the slot: the filter's table holds its destination.
pub(super) const ASK: u8 = 1;
/// The RX thread gave the lane (in the mail) and leaves the socket alone.
pub(super) const GIVEN: u8 = 2;
/// The pump writes the slot from the ring; the RX thread drops the
/// socket's copies.
pub(super) const RING: u8 = 3;
/// The pump reads the ring once more before it gives the lane back.
pub(super) const LEAVING: u8 = 4;

/// The RX thread's poll token of the pump's wake (no flow slot's).
pub(super) const WAKE_TOKEN: usize = MAX_FLOWS;

/// The split's shared state: each slot's state and mail, the RX thread's
/// wake.
#[derive(Debug)]
pub(super) struct Split {
    states: [AtomicU8; MAX_FLOWS],
    mail: Box<[Mutex<Lane>]>,
    waker: OnceLock<mio::Waker>,
    /// The RX thread took its part (one RX thread a device).
    thread: AtomicBool,
}

impl Split {
    /// Every slot the RX thread's, each mail an empty lane of `channels`
    /// targets (made here, so no hand-over allocates).
    pub(super) fn new(channels: usize) -> Self {
        Split {
            states: std::array::from_fn(|_| AtomicU8::new(THREAD)),
            mail: (0..MAX_FLOWS)
                .map(|_| Mutex::new(Lane::new(channels)))
                .collect(),
            waker: OnceLock::new(),
            thread: AtomicBool::new(false),
        }
    }

    /// The RX thread's claim of its part: `true` once.
    pub(super) fn claim_thread(&self) -> bool {
        !self.thread.swap(true, Ordering::AcqRel)
    }

    /// Slot `slot`'s state.
    pub(super) fn state(&self, slot: usize) -> u8 {
        self.states
            .get(slot)
            .map_or(THREAD, |s| s.load(Ordering::SeqCst))
    }

    /// Sets slot `slot`'s state.
    pub(super) fn set(&self, slot: usize, state: u8) {
        if let Some(s) = self.states.get(slot) {
            s.store(state, Ordering::SeqCst);
        }
    }

    /// The pump asks for slot `slot` while the RX thread still writes it.
    pub(super) fn ask(&self, slot: usize) {
        self.swap_state(slot, THREAD, ASK);
    }

    /// The pump no longer asks for slot `slot` (its pair left the table
    /// before the RX thread gave the lane; a lane given meanwhile is taken
    /// and given back at the next drain).
    pub(super) fn cancel(&self, slot: usize) {
        self.swap_state(slot, ASK, THREAD);
    }

    /// The pump marks slot `slot` leaving the ring, fenced: the RX thread
    /// drops no copy it reads after this ([`drop_copies`]).
    pub(super) fn leave(&self, slot: usize) {
        self.set(slot, LEAVING);
        fence(Ordering::SeqCst);
    }

    fn swap_state(&self, slot: usize, from: u8, to: u8) {
        if let Some(s) = self.states.get(slot) {
            let _ = s.compare_exchange(from, to, Ordering::SeqCst, Ordering::SeqCst);
        }
    }

    /// Swaps `lane` with slot `slot`'s mail: the lane goes in, the mail's
    /// comes out. Pointers only, no allocation; the states give the mail
    /// to one side at a time, so the lock is never contended.
    pub(super) fn swap(&self, slot: usize, lane: &mut Lane) {
        if let Some(mail) = self.mail.get(slot) {
            let mut m = mail.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::swap(&mut *m, lane);
        }
    }

    /// The RX thread's wake, registered with its poll.
    pub(super) fn set_waker(&self, waker: mio::Waker) {
        let _ = self.waker.set(waker);
    }

    /// Wakes the RX thread (a slot came back to it).
    pub(super) fn wake(&self) {
        if let Some(w) = self.waker.get() {
            let _ = w.wake();
        }
    }
}

/// What the pump does about a slot at a drain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Act {
    None,
    /// Ask the RX thread for it ([`Split::ask`]).
    Ask,
    /// Stop asking ([`Split::cancel`]).
    Cancel,
    /// Mark it leaving ([`Split::leave`]).
    Leave,
    /// Give the lane it just took straight back (the pair left the table
    /// meanwhile; nothing was read).
    Back,
}

/// The pump's mode and act for a slot in `state` whose lane it holds
/// (`held`) or not, the filter's table holding its destination
/// (`wanted`, never while the ring detaches).
pub(super) fn decide(state: u8, held: bool, wanted: bool) -> (Mode, Act) {
    match (held, state, wanted) {
        (false, THREAD, true) => (Mode::Away, Act::Ask),
        (false, ASK, false) => (Mode::Away, Act::Cancel),
        (true, GIVEN, true) => (Mode::ToRing, Act::None),
        (true, GIVEN, false) => (Mode::Away, Act::Back),
        (true, RING, true) => (Mode::Ring, Act::None),
        (true, RING, false) => (Mode::FromRing, Act::Leave),
        (true, LEAVING, _) => (Mode::FromRing, Act::None),
        _ => (Mode::Away, Act::None),
    }
}

/// What the RX thread does with a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// Read and place its datagrams (taking the lane first when it is in
    /// the mail).
    Write { take: bool },
    /// Give the lane to the pump (when held) and mark it given.
    Give { held: bool },
    /// Drop its socket's copies.
    Copies,
    /// Leave its socket alone.
    Wait,
}

/// The RX thread's step for a slot in `state` whose lane it holds (`held`)
/// or not, a datagram of it put back or not (`kept`, [`Kept`]). A slot
/// asked for with one kept is written once more before it is given: the
/// pump's read of the socket would never see that one.
pub(super) fn step(state: u8, held: bool, kept: bool) -> Step {
    match state {
        THREAD => Step::Write { take: !held },
        ASK if kept => Step::Write { take: !held },
        ASK => Step::Give { held },
        RING => Step::Copies,
        _ => Step::Wait,
    }
}

/// The shortest time between two visits to the ring slots' copies, ns.
pub(super) const COPIES_NS: u64 = 1_000_000;
/// The most [`COPIES_NS`] a late visit makes up for.
const COPIES_LATE: u64 = 16;

/// When the RX thread empties the ring slots' sockets of their copies: once
/// a [`COPIES_NS`], never at an arrival. Emptying them at every arrival
/// kept those sockets busy against the thread that fills them: on mbc
/// (22.12.2026, a USB card whose driver receives in one system thread) both
/// ran for 3 to 11 ms at a time, the card got no buffer back and lost the
/// audio of every flow. Nothing waits for a copy, so nothing is late by it.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Visits {
    last: Option<u64>,
}

impl Visits {
    /// The most copies a slot drops now, at the thread's clock `mono`:
    /// `None` before the next visit is due (it is not a visit), else
    /// [`super::DRAIN`] for every [`COPIES_NS`] since the last one (a late
    /// wake finds more).
    pub(super) fn due(&mut self, mono: u64) -> Option<usize> {
        let steps = match self.last {
            Some(last) => mono.saturating_sub(last) / COPIES_NS,
            None => 1,
        };
        if steps == 0 {
            return None;
        }
        self.last = Some(mono);
        Some(super::DRAIN * steps.min(COPIES_LATE) as usize)
    }

    /// The time of the next visit.
    pub(super) fn next(&self) -> u64 {
        self.last.map_or(0, |last| last.saturating_add(COPIES_NS))
    }
}

/// How a slot's copies' drop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Dropped {
    /// The socket is empty (or failed: counted).
    Emptied,
    /// The slot left the ring: the datagram read is kept, the rest stays
    /// for the slot's writer.
    Left,
    /// `cap` dropped; more wait.
    More,
}

/// One datagram put back in front of a slot's socket: the drop read it and
/// then saw that the slot no longer reads the ring, so it may be no copy
/// ([`drop_copies`]). The slot's next read by the RX thread, a drop's or a
/// placing one, takes it before the socket.
#[derive(Debug, Default)]
pub(super) struct Kept {
    held: Option<Received>,
    /// The group its socket is joined to, `None` the slot's own.
    group: Option<SocketAddrV4>,
    /// Its bytes, the memory made once ([`Kept::new`]).
    bytes: Vec<u8>,
}

impl Kept {
    /// None kept, with room for a datagram of `room` bytes: a put-back
    /// allocates nothing.
    pub(super) fn new(room: usize) -> Self {
        Kept {
            held: None,
            group: None,
            bytes: Vec::with_capacity(room),
        }
    }

    /// The slot's socket about to be read is joined to `group` (`None`: its
    /// own): a datagram kept from another one goes with that socket, as
    /// what waited in it does. Returns whether one went.
    pub(super) fn of(&mut self, group: Option<SocketAddrV4>) -> bool {
        let moved = std::mem::replace(&mut self.group, group) != group;
        moved && self.held.take().is_some()
    }

    /// Whether a datagram waits here.
    pub(super) fn waits(&self) -> bool {
        self.held.is_some()
    }

    /// The slot's next datagram into `buf`: the one kept, else the socket's
    /// (`next`).
    pub(super) fn read(
        &mut self,
        buf: &mut [u8],
        next: impl FnOnce(&mut [u8]) -> io::Result<Received>,
    ) -> io::Result<Received> {
        match self.held.take() {
            Some(r) => {
                buf[..self.bytes.len()].copy_from_slice(&self.bytes);
                Ok(r)
            }
            None => next(buf),
        }
    }

    /// Puts `r`, just read into `buf`, back in front ([`Kept::read`] gave
    /// it, so none is kept now).
    pub(super) fn put_back(&mut self, r: Received, buf: &[u8]) {
        self.bytes.clear();
        self.bytes.extend_from_slice(&buf[..r.len.min(buf.len())]);
        self.held = Some(r);
    }
}

/// Drops up to `cap` copies read with `recv` (the one in `kept` first)
/// while `on_ring` says the slot still reads the ring: each datagram is
/// read, then the state after a SeqCst fence, then it is counted in
/// `copies`, or put back into `kept` when the slot left the ring (module
/// doc). One call into the system a datagram and one that finds the socket
/// empty, never a peek: on Windows a peek locks and maps the caller's
/// memory, also for an empty socket, where a `recv` does not (dstack #464).
/// A failure other than an empty socket counts the slot's `recv_errors`
/// and ends it. Returns how it ended and how many it dropped.
pub(super) fn drop_copies(
    stats: &RxStats,
    copies: &AtomicU64,
    buf: &mut [u8],
    cap: usize,
    kept: &mut Kept,
    mut recv: impl FnMut(&mut [u8]) -> io::Result<Received>,
    on_ring: impl Fn() -> bool,
) -> (Dropped, usize) {
    for n in 0..cap {
        let r = match kept.read(buf, &mut recv) {
            Ok(r) => r,
            Err(e) => {
                if e.kind() != ErrorKind::WouldBlock {
                    stats.recv_errors.fetch_add(1, Ordering::Relaxed);
                }
                return (Dropped::Emptied, n);
            }
        };
        fence(Ordering::SeqCst);
        if !on_ring() {
            kept.put_back(r, buf);
            return (Dropped::Left, n);
        }
        copies.fetch_add(1, Ordering::Relaxed);
    }
    (Dropped::More, cap)
}

#[cfg(test)]
mod tests;
