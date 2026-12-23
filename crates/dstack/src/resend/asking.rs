// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a receiver's resend endpoint and its RX rings' writer share (dstack
//! #524, the receiver's half): made only once a link has a target
//! ([`crate::media::rx::RxShared::publish_resend`]), so with every link off
//! the writer reads one empty `OnceLock` a drain and nothing else.
//!
//! - Each RX slot's target (the control side's: the source's address at
//!   its resend port, [`Asking::set_target`]) and its lease's end on the
//!   RX clock ([`crate::media::rx::RxShared::now_ns`]; the endpoint's,
//!   [`Asking::set_lease`]). The writer asks only while both hold.
//! - The endpoint's socket, cloned ([`Asking::set_socket`]): the writer's
//!   NACKs leave from the device's own resend port, where the lease was
//!   taken, with a send that never waits ([`send_now`]).
//! - The resent packets on their way from the endpoint (their one
//!   producer) to the writer (their one consumer): a fixed queue of
//!   [`QUEUE`] packets as atomic words ([`Asking::push`], [`Asking::pop`]);
//!   a full queue drops the packet (counted `dropped`). No lock, no
//!   allocation after it is made.
//! - Each slot's counts ([`AskCounts`]).

use std::io;
use std::net::{SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};

use super::client::State;
use super::history::dest_word;
use super::wire::MAX_RESENT_PACKET;
use super::wire::Status;
use crate::media::rx::MAX_FLOWS;
use crate::winsock::ClonePrivate as _;

/// The resent packets the queue holds at once: about 20 ms of a 96 kHz
/// flow of 32-frame packets; the writer empties it at every drain.
pub const QUEUE: usize = 64;

/// A queued packet's words.
const WORDS: usize = MAX_RESENT_PACKET.div_ceil(8);

/// One queued packet: its slot and length, its source, its bytes.
#[derive(Debug)]
struct Entry {
    /// `(slot << 16) + len`.
    meta: AtomicU64,
    /// [`dest_word`] of the source it came from.
    from: AtomicU64,
    words: [AtomicU64; WORDS],
}

/// One slot's counts, as atomics (module doc).
#[derive(Debug, Default)]
pub struct AskStats {
    pub asked: AtomicU64,
    pub lost: AtomicU64,
    pub recovered: AtomicU64,
    pub duplicated: AtomicU64,
    pub too_late: AtomicU64,
    pub nacks: AtomicU64,
    pub nack_errors: AtomicU64,
    pub dropped: AtomicU64,
    pub hellos: AtomicU64,
    pub granted: AtomicU64,
    pub refused: AtomicU64,
    pub given_up: AtomicU64,
}

/// One slot's counts, read at once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AskCounts {
    /// Packets asked, each ask of each packet.
    pub asked: u64,
    /// Packets still missing at their first ask: the wire's loss, whatever
    /// came back (dstack #408 stays visible).
    pub lost: u64,
    /// Resent packets that filled a hole in time.
    pub recovered: u64,
    /// Resent packets in time that filled nothing (the original came, or
    /// an earlier resend did).
    pub duplicated: u64,
    /// Resent packets that came too late to play: past the playout point
    /// (its hole still open, or asked and given up) or behind the reader's
    /// read of the ring; their hole is a gap. Nothing of them is written,
    /// unless a read on another thread came between the check and the
    /// write (the ring then counts those samples `late`).
    pub too_late: u64,
    /// NACK datagrams sent.
    pub nacks: u64,
    /// NACK and HELLO sends that failed (or would have waited).
    pub nack_errors: u64,
    /// Resent packets not used: the queue to the writer was full, or the
    /// packet did not read as its flow's (another format, another time
    /// base, the slot's flow gone).
    pub dropped: u64,
    /// HELLOs sent.
    pub hellos: u64,
    /// WELCOMEs `Granted` read.
    pub granted: u64,
    /// WELCOMEs that refused read.
    pub refused: u64,
    /// Packets asked and given up: their hole still open when it passed
    /// the playout point, so they were never played (dstack #583,
    /// dcontroller's "still missing"), counted from where the hole's first
    /// ask started, as `lost` is, so never more than `lost`. A hole the
    /// late original filled is not given up: `lost - recovered -
    /// given_up` is what the originals filled (to the packet rounding of
    /// a hole's edges). Not counted: a hole still open when the slot's
    /// lease ends or its link goes off (the asks are cleared; whether it
    /// was then filled is not known), so on such a change `given_up` is a
    /// floor.
    pub given_up: u64,
}

impl AskStats {
    /// Adds `n` to `c`.
    pub fn add(c: &AtomicU64, n: u64) {
        c.fetch_add(n, Ordering::Relaxed);
    }

    /// The counts now.
    pub fn counts(&self) -> AskCounts {
        let r = |c: &AtomicU64| c.load(Ordering::Relaxed);
        AskCounts {
            asked: r(&self.asked),
            lost: r(&self.lost),
            recovered: r(&self.recovered),
            duplicated: r(&self.duplicated),
            too_late: r(&self.too_late),
            nacks: r(&self.nacks),
            nack_errors: r(&self.nack_errors),
            dropped: r(&self.dropped),
            hellos: r(&self.hellos),
            granted: r(&self.granted),
            refused: r(&self.refused),
            given_up: r(&self.given_up),
        }
    }
}

impl AskCounts {
    /// Each count's rise since `before`.
    pub fn since(&self, before: &AskCounts) -> AskCounts {
        let d = |a: u64, b: u64| a.saturating_sub(b);
        AskCounts {
            asked: d(self.asked, before.asked),
            lost: d(self.lost, before.lost),
            recovered: d(self.recovered, before.recovered),
            duplicated: d(self.duplicated, before.duplicated),
            too_late: d(self.too_late, before.too_late),
            nacks: d(self.nacks, before.nacks),
            nack_errors: d(self.nack_errors, before.nack_errors),
            dropped: d(self.dropped, before.dropped),
            hellos: d(self.hellos, before.hellos),
            granted: d(self.granted, before.granted),
            refused: d(self.refused, before.refused),
            given_up: d(self.given_up, before.given_up),
        }
    }

    /// Whether every count is 0.
    pub fn is_zero(&self) -> bool {
        *self == AskCounts::default()
    }
}

/// The shared state (module doc).
#[derive(Debug)]
pub struct Asking {
    targets: [AtomicU64; MAX_FLOWS],
    /// Each slot's lease: the target it was granted by ([`dest_word`]),
    /// and its end (module doc, [`Asking::leased`]).
    lease_for: [AtomicU64; MAX_FLOWS],
    leases: [AtomicU64; MAX_FLOWS],
    /// Each slot's link as the endpoint's client sees it
    /// ([`state_code`]).
    states: [AtomicU8; MAX_FLOWS],
    socket: OnceLock<UdpSocket>,
    entries: Box<[Entry]>,
    /// Packets popped (the writer's).
    head: AtomicUsize,
    /// Packets pushed (the endpoint's).
    tail: AtomicUsize,
    stats: Box<[AskStats]>,
}

impl Default for Asking {
    fn default() -> Asking {
        Asking::new()
    }
}

/// A target from its word ([`dest_word`]; 0: none).
fn target_of(word: u64) -> Option<SocketAddrV4> {
    (word != 0).then(|| {
        SocketAddrV4::new(
            std::net::Ipv4Addr::from_bits((word >> 16) as u32),
            word as u16,
        )
    })
}

impl Asking {
    /// No target, no lease, no socket, an empty queue.
    pub fn new() -> Asking {
        Asking {
            targets: std::array::from_fn(|_| AtomicU64::new(0)),
            lease_for: std::array::from_fn(|_| AtomicU64::new(0)),
            leases: std::array::from_fn(|_| AtomicU64::new(0)),
            states: std::array::from_fn(|_| AtomicU8::new(0)),
            socket: OnceLock::new(),
            entries: (0..QUEUE)
                .map(|_| Entry {
                    meta: AtomicU64::new(0),
                    from: AtomicU64::new(0),
                    words: std::array::from_fn(|_| AtomicU64::new(0)),
                })
                .collect(),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            stats: (0..MAX_FLOWS).map(|_| AskStats::default()).collect(),
        }
    }

    /// Slot `slot`'s target is `to` now (the control side). A slot past
    /// [`MAX_FLOWS`] is ignored.
    pub fn set_target(&self, slot: usize, to: Option<SocketAddrV4>) {
        if let Some(t) = self.targets.get(slot) {
            t.store(to.map_or(0, dest_word), Ordering::Release);
        }
    }

    /// Slot `slot`'s target.
    pub fn target(&self, slot: usize) -> Option<SocketAddrV4> {
        target_of(self.targets.get(slot)?.load(Ordering::Acquire))
    }

    /// Slot `slot`'s lease, granted by the target `by`, ends at `until`
    /// (the RX clock, ns; 0: none). The end is cleared before the target
    /// is written, so a reader that sees the new target never pairs it
    /// with an older lease's end.
    pub fn set_lease(&self, slot: usize, by: Option<SocketAddrV4>, until: u64) {
        let (Some(f), Some(l)) = (self.lease_for.get(slot), self.leases.get(slot)) else {
            return;
        };
        let word = by.map_or(0, dest_word);
        if f.load(Ordering::Relaxed) != word {
            l.store(0, Ordering::Release);
            f.store(word, Ordering::Release);
        }
        l.store(until, Ordering::Release);
    }

    /// The target whose lease on slot `slot` lives at `now` (the RX clock,
    /// ns): granted by that very target, which is still the slot's (a
    /// lease of the source before never counts for a new one: both checks
    /// again), and not ended. The granting target is read before and after
    /// the end: a lease that moved meanwhile reads as none. A NACK goes to
    /// the address returned, never to one read apart.
    pub fn leased(&self, slot: usize, now: u64) -> Option<SocketAddrV4> {
        let t = self.targets.get(slot)?;
        let f = self.lease_for.get(slot)?;
        let l = self.leases.get(slot)?;
        let by = f.load(Ordering::Acquire);
        let held = by == t.load(Ordering::Acquire)
            && now < l.load(Ordering::Acquire)
            && by == f.load(Ordering::Acquire);
        held.then(|| target_of(by)).flatten()
    }

    /// Slot `slot`'s link as the endpoint's client sees it now (its
    /// [`super::client::Client::state`]; `None`: no target, or not asked
    /// yet), for the info port's state read. A slot past [`MAX_FLOWS`] is
    /// ignored.
    pub fn set_state(&self, slot: usize, state: Option<State>) {
        if let Some(s) = self.states.get(slot) {
            s.store(state_code(state), Ordering::Relaxed);
        }
    }

    /// Slot `slot`'s link as the endpoint last set it.
    pub fn state(&self, slot: usize) -> Option<State> {
        state_of_code(self.states.get(slot)?.load(Ordering::Relaxed))
    }

    /// The end of slot `slot`'s lease as last set (the RX clock, ns; 0:
    /// none), whatever target granted it: read it with [`Asking::leased`].
    pub fn lease_until(&self, slot: usize) -> u64 {
        self.leases
            .get(slot)
            .map_or(0, |l| l.load(Ordering::Acquire))
    }

    /// The endpoint's socket (once): the writer's NACKs leave from it.
    pub fn set_socket(&self, socket: UdpSocket) {
        let _set_once = self.socket.set(socket);
    }

    /// The endpoint's socket, once set.
    pub fn socket(&self) -> Option<&UdpSocket> {
        self.socket.get()
    }

    /// Slot `slot`'s counts, as atomics (a slot past [`MAX_FLOWS`] reads
    /// the last slot's, which no caller asks; never a panic).
    pub fn stats(&self, slot: usize) -> &AskStats {
        &self.stats[slot.min(MAX_FLOWS - 1)]
    }

    /// Slot `slot`'s counts.
    pub fn counts(&self, slot: usize) -> AskCounts {
        self.stats
            .get(slot)
            .map_or(AskCounts::default(), AskStats::counts)
    }

    /// Queues the resent packet `packet` of slot `slot`, from the source
    /// `from`, for the writer (the endpoint only): `false`, and nothing
    /// queued, when the queue is full, the packet is longer than
    /// [`MAX_RESENT_PACKET`] or the slot past [`MAX_FLOWS`].
    pub fn push(&self, slot: usize, from: SocketAddrV4, packet: &[u8]) -> bool {
        if slot >= MAX_FLOWS || packet.len() > MAX_RESENT_PACKET {
            return false;
        }
        let tail = self.tail.load(Ordering::Relaxed);
        if tail.wrapping_sub(self.head.load(Ordering::Acquire)) >= QUEUE {
            return false;
        }
        let e = &self.entries[tail % QUEUE];
        for (word, chunk) in e.words.iter().zip(packet.chunks(8)) {
            let mut w = [0u8; 8];
            w[..chunk.len()].copy_from_slice(chunk);
            word.store(u64::from_le_bytes(w), Ordering::Relaxed);
        }
        e.meta.store(
            ((slot as u64) << 16) + packet.len() as u64,
            Ordering::Relaxed,
        );
        e.from.store(dest_word(from), Ordering::Relaxed);
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        true
    }

    /// The next queued packet (the writer only), copied into `out` (at
    /// least [`MAX_RESENT_PACKET`] bytes): its slot, its source and its
    /// length; `None` when the queue is empty.
    pub fn pop(&self, out: &mut [u8]) -> Option<(usize, Option<SocketAddrV4>, usize)> {
        let head = self.head.load(Ordering::Relaxed);
        if head == self.tail.load(Ordering::Acquire) {
            return None;
        }
        let e = &self.entries[head % QUEUE];
        let meta = e.meta.load(Ordering::Relaxed);
        let from = target_of(e.from.load(Ordering::Relaxed));
        let len = ((meta & 0xffff) as usize)
            .min(MAX_RESENT_PACKET)
            .min(out.len());
        for (chunk, word) in out[..len].chunks_mut(8).zip(&e.words) {
            let w = word.load(Ordering::Relaxed).to_le_bytes();
            chunk.copy_from_slice(&w[..chunk.len()]);
        }
        self.head.store(head.wrapping_add(1), Ordering::Release);
        Some(((meta >> 16) as usize, from, len))
    }
}

/// A client state as a byte ([`Asking::set_state`]): 0 none, 1 asking, 2
/// granted, 3 and 4 refused no flow and too wide, 5 silent.
pub fn state_code(state: Option<State>) -> u8 {
    match state {
        None | Some(State::Refused(Status::Granted)) => 0,
        Some(State::Asking) => 1,
        Some(State::Granted) => 2,
        Some(State::Refused(Status::NoFlow)) => 3,
        Some(State::Refused(Status::TooWide)) => 4,
        Some(State::Silent) => 5,
    }
}

/// The client state of byte `b` ([`state_code`]); `None` for 0 and past
/// the table.
pub fn state_of_code(b: u8) -> Option<State> {
    match b {
        1 => Some(State::Asking),
        2 => Some(State::Granted),
        3 => Some(State::Refused(Status::NoFlow)),
        4 => Some(State::Refused(Status::TooWide)),
        5 => Some(State::Silent),
        _ => None,
    }
}

/// A clone of the endpoint's `socket` for the writer's NACKs, whose sends
/// never wait ([`send_now`]): on Windows the clone is made non-blocking
/// itself (a duplicated socket's mode is not taken as given); on Linux the
/// clone shares the original's file status, which stays blocking for the
/// endpoint's timed read, and [`send_now`] asks `MSG_DONTWAIT` per send.
pub fn lend(socket: &UdpSocket) -> io::Result<UdpSocket> {
    let lent = socket.clone_private()?;
    #[cfg(windows)]
    lent.set_nonblocking(true)?;
    Ok(lent)
}

/// Sends `bytes` to `to` on `socket` without ever waiting: a send that
/// would block fails (Linux `MSG_DONTWAIT`; on Windows the endpoint's
/// socket is non-blocking). Glue over the OS call.
pub fn send_now(socket: &UdpSocket, bytes: &[u8], to: SocketAddrV4) -> io::Result<usize> {
    #[cfg(target_os = "linux")]
    {
        socket2::SockRef::from(socket).send_to_with_flags(
            bytes,
            &SocketAddr::V4(to).into(),
            libc::MSG_DONTWAIT,
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        socket.send_to(bytes, SocketAddr::V4(to))
    }
}

#[cfg(test)]
mod tests;
