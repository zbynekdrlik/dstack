// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Our RX flows' packets from dasio's kernel ring (dstack #464, items 1, 3
//! and 4; dasio#27 B23): an RX source next to the flow sockets.
//!
//! dasio's NDIS filter (`dasiopacer`) copies (copy mode) or takes (steal
//! mode) the received frames whose (destination IPv4, UDP port) its ring's
//! match table names into a ring mapped into the opening process, before
//! tcpip. One ring per open handle of `\\.\dasiopacer`, on one adapter.
//!
//! - **Who opens and programs it:** the device itself. The ring and its
//!   match table belong to the HANDLE (`IOCTL_DASIO_RX_MATCH` acts on the
//!   ring of the handle it is sent on, `driver/rxring.c` `rxFindLocked`),
//!   and the mapping is in the opening process, so dstack opens its own
//!   handle and sets the table from its own flow plan, as dasio's reader
//!   script does (`rxprobe.ps1`: RX_OPEN, then RX_MATCH on the same
//!   handle). The table follows [`super::RxDestinations`]: set when the
//!   ring opens and on every publish that moves the destinations'
//!   generation (`Shared::program`), at most 16 pairs (the filter's
//!   table); a flow past them reads its socket.
//! - **Who reads it:** the rings' writer when it drains per block (the
//!   engine's pump, or an app's consumer: [`super::RxShared::pump_intake`],
//!   [`super::RxShared::app_intake`]); it needs no wake. It is opened at
//!   that claim, never for the RX thread (its poll would need the ring's
//!   wake event). Each drain reads every packet published
//!   ([`layout::Reader`]), routes it by its (destination, port) to the flow
//!   slot whose plan receives there, and places it exactly as a socket's
//!   datagram (`intake::receive`); then gives the tail back.
//! - **Which slots:** a slot reads the ring only while its destination is
//!   in the table the filter holds now (the active set, written after the
//!   filter took the table, and narrowed to the pairs of both tables before
//!   a change, so a slot never reads the ring for a pair the filter does
//!   not copy). Every other slot reads its socket as before.
//! - **No packet twice:** in copy mode the flow sockets still receive the
//!   same packets; a slot that reads the ring empties its socket at each
//!   drain and drops what it held (counted [`KernelRing::copies`], never
//!   `stray`). In steal mode the socket simply gets nothing. dstack opens
//!   copy mode (steal mode is dasio's next step on mbc).
//! - **The arrival stamp** (item 4): the ring's receive time is 100 ns
//!   interrupt time; the drain reads the interrupt time and the wall clock
//!   once, right after it reads the head, and each packet's arrival is the
//!   wall clock less its age on the interrupt clock. So its wake delay is
//!   exactly the interrupt clock's difference, and Windows gets the wire
//!   lateness, the wake and write delays and the network latency dstack
//!   #234 has only on Linux ([`super::RxShared::stamps`]).
//! - **Losses never silent:** a lap (the head more than a ring ahead of our
//!   tail), a read that found every slot unread (the filter may have
//!   dropped since: its `Full`), a slot that does not parse, and a packet of
//!   no slot's destination are counted ([`KernelRing`]) and the RX minute
//!   watch warns once a minute when one rose (`late.rs`).
//! - **The socket path stays** whenever there is no ring, with one log line
//!   at the claim saying why ([`Fallback`]): no filter, an older one (no
//!   kernel RX, or another layout), the switch off (`RxRingEnable` 0, every
//!   PC by default), no adapter with the device's address under it, and the
//!   rest. Nothing changes then. A ring the filter detaches (a pause or a
//!   rebind of the adapter) puts every slot back on its socket for the
//!   device's life, with a warning.

use std::fmt;
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use tracing::{info, warn};

use super::RxDestinations;
use crate::media::tx::Cell;

#[cfg(test)]
pub(crate) mod fixture;
pub mod ioctl;
pub mod layout;
#[cfg(windows)]
mod windows;

use ioctl::{MAX_MATCHES, Step, match_table};
use layout::{LayoutError, RingMem};

/// The slots dstack asks for: the most a ring holds (8 MiB of non-paged
/// memory). At 33,000 packets a second (mbc's five flows) that is about
/// 125 ms of packets, against a drain every block.
pub const SLOTS: u32 = layout::MAX_SLOTS;

/// Why our flows read their sockets, not a kernel ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fallback {
    /// Not Windows: no such filter (never logged).
    NotWindows,
    /// The RX thread writes the rings (the low-latency profile, or a device
    /// without a pump): a ring is read only per block, by a drain.
    RxThreadWrites,
    /// No `\\.\dasiopacer`: the filter is not installed.
    NoDevice,
    /// The device refused this process (Administrators and SYSTEM only).
    NoAccess,
    /// A filter without kernel RX (RX_OPEN answered with nothing).
    OlderFilter,
    /// A ring of a layout this reader does not know.
    WrongLayout(LayoutError),
    /// The filter's switch is off (`Parameters\RxRingEnable` missing or 0).
    SwitchOff,
    /// No adapter with the device's address, or the filter is not bound
    /// to it.
    NoAdapter,
    /// The filter is not running on the adapter.
    NotReady,
    /// The adapter has every ring taken (4), or no memory for one.
    NoRingFree,
    /// Another failure, with its Windows error.
    Failed { step: Step, code: i32 },
}

impl Fallback {
    /// Whether it is the usual state of a PC (an INFO line), else a WARN.
    pub fn expected(&self) -> bool {
        matches!(
            self,
            Fallback::NotWindows
                | Fallback::RxThreadWrites
                | Fallback::NoDevice
                | Fallback::SwitchOff
        )
    }
}

impl fmt::Display for Fallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fallback::NotWindows => write!(f, "not Windows: the dasiopacer filter is Windows only"),
            Fallback::RxThreadWrites => write!(
                f,
                "the RX thread writes the rings (low-latency profile or no engine pump): a ring is read only by a drain per block"
            ),
            Fallback::NoDevice => {
                write!(f, "no dasiopacer filter on this PC (no \\\\.\\dasiopacer)")
            }
            Fallback::NoAccess => write!(
                f,
                "the dasiopacer device refused this process (Administrators and SYSTEM only)"
            ),
            Fallback::OlderFilter => write!(
                f,
                "an older dasiopacer filter: no kernel RX (RX_OPEN answered nothing)"
            ),
            Fallback::WrongLayout(e) => write!(f, "the filter's ring is not layout version 1: {e}"),
            Fallback::SwitchOff => write!(
                f,
                "the filter's kernel RX is off (Parameters\\RxRingEnable missing or 0)"
            ),
            Fallback::NoAdapter => write!(
                f,
                "no adapter with the device's address under the filter (no such IfIndex)"
            ),
            Fallback::NotReady => write!(f, "the filter is not running on the adapter"),
            Fallback::NoRingFree => write!(
                f,
                "the filter has no ring free on the adapter (4 open) or no memory for one"
            ),
            Fallback::Failed { step, code } => {
                let what = match step {
                    Step::Device => "opening \\\\.\\dasiopacer",
                    Step::Open => "RX_OPEN",
                };
                write!(f, "{what} failed with Windows error {code}")
            }
        }
    }
}

/// The filter's control handle as the publish needs it: the match table's
/// IOCTL. Closing it (its drop) closes the ring and its mapping.
pub(crate) trait Device: Send + Sync + fmt::Debug {
    /// `IOCTL_DASIO_RX_MATCH` with `input` ([`ioctl::MatchTable::input`]).
    fn set_match(&self, input: &[u8]) -> io::Result<()>;
}

/// An open ring: its handle, its memory, what it is.
#[derive(Debug)]
pub(crate) struct Attached {
    device: Box<dyn Device>,
    pub(super) mem: RingMem,
    pub(super) info: RingInfo,
    /// The ring's clock now, 100 ns (Windows: `QueryInterruptTimePrecise`).
    pub(super) clock: fn() -> u64,
}

impl Attached {
    #[cfg(any(windows, test))]
    pub(crate) fn new(
        device: Box<dyn Device>,
        mem: RingMem,
        info: RingInfo,
        clock: fn() -> u64,
    ) -> Attached {
        Attached {
            device,
            mem,
            info,
            clock,
        }
    }
}

/// What a ring is: on which adapter, how many slots, which mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingInfo {
    pub if_index: u32,
    pub slots: u32,
    pub steal: bool,
}

/// The ring source's counts, the writer's (atomics, no lock).
#[derive(Debug, Default)]
pub(super) struct Counts {
    pub(super) packets: AtomicU64,
    pub(super) unrouted: AtomicU64,
    pub(super) bad_slots: AtomicU64,
    pub(super) lost: AtomicU64,
    pub(super) full_reads: AtomicU64,
    pub(super) copies: AtomicU64,
    pub(super) detached: AtomicBool,
}

/// The kernel ring source's state as the device reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KernelRing {
    pub info: RingInfo,
    /// The filter detached it: every flow reads its socket again.
    pub detached: bool,
    /// Pairs in the filter's match table now.
    pub matches: u32,
    /// Packets read from the ring (every one: placed, unrouted, bad).
    pub packets: u64,
    /// Packets of no flow slot's destination, dropped.
    pub unrouted: u64,
    /// Slots that did not parse (wrong number, lengths past the frame), and
    /// heads seen behind the tail; dropped.
    pub bad_slots: u64,
    /// Packets the filter's head passed over before we read them (a lap).
    pub lost: u64,
    /// Drains that found every slot unread: the filter may have dropped
    /// packets since (its own `Full`), which the flows count as holes.
    pub full_reads: u64,
    /// Datagrams a ring-read slot's socket got too (copy mode), dropped.
    pub copies: u64,
}

/// A match table pair as one word of the active set (0: none).
fn pair_word(p: SocketAddrV4) -> u64 {
    (1 << 63) + (u64::from(p.ip().to_bits()) << 16) + u64::from(p.port())
}

fn word_pair(w: u64) -> Option<SocketAddrV4> {
    (w >> 63 == 1)
        .then(|| SocketAddrV4::new(Ipv4Addr::from_bits((w >> 16) as u32), (w & 0xffff) as u16))
}

/// The active set's words: each pair, then zeros.
pub(super) fn active_words<'a>(
    pairs: impl IntoIterator<Item = &'a SocketAddrV4>,
) -> [u64; MAX_MATCHES] {
    let mut w = [0u64; MAX_MATCHES];
    for (cell, &p) in w.iter_mut().zip(pairs) {
        *cell = pair_word(p);
    }
    w
}

/// The active set's pairs from its words.
pub(super) fn active_pairs(words: &[u64; MAX_MATCHES]) -> [Option<SocketAddrV4>; MAX_MATCHES] {
    std::array::from_fn(|i| word_pair(words[i]))
}

/// The pairs of `old` that `new` keeps: the filter copies them before,
/// during and after the table's change.
fn kept<'a>(
    old: &'a [Option<SocketAddrV4>; MAX_MATCHES],
    new: &'a [SocketAddrV4],
) -> impl Iterator<Item = &'a SocketAddrV4> {
    old.iter().flatten().filter(|p| new.contains(p))
}

/// The device's ring source: the open ring, why none, the table the filter
/// holds, the counts.
#[derive(Debug)]
pub(super) struct Shared {
    attached: OnceLock<Attached>,
    fallback: OnceLock<Fallback>,
    /// The pairs the filter's table holds now, for the writer (seqlocked).
    active: Cell<MAX_MATCHES>,
    /// The destinations' generation the filter's table was set from.
    programmed: Mutex<Option<u64>>,
    pub(super) counts: Counts,
}

impl Default for Shared {
    fn default() -> Self {
        Shared {
            attached: OnceLock::new(),
            fallback: OnceLock::new(),
            active: Cell::new(),
            programmed: Mutex::new(None),
            counts: Counts::default(),
        }
    }
}

impl Shared {
    pub(super) fn attached(&self) -> Option<&Attached> {
        self.attached.get()
    }

    /// Takes `ring` as the device's ring (`false`: one is open already, and
    /// `ring` is dropped, which closes it).
    pub(super) fn attach(&self, ring: Attached) -> bool {
        let info = ring.info;
        if self.attached.set(ring).is_err() {
            return false;
        }
        info!(
            if_index = info.if_index,
            slots = info.slots,
            mode = if info.steal { "steal" } else { "copy" },
            "RX kernel ring in use: our flows' packets come from dasio's filter, read per block"
        );
        true
    }

    /// No ring: the reason, logged once (never for [`Fallback::NotWindows`]).
    pub(super) fn not_used(&self, why: Fallback) {
        if self.fallback.set(why).is_err() || why == Fallback::NotWindows {
            return;
        }
        if why.expected() {
            info!(why = %why, "RX kernel ring not used: the flows read their sockets");
        } else {
            warn!(why = %why, "RX kernel ring not used: the flows read their sockets");
        }
    }

    /// Why no ring, once that was decided.
    pub(super) fn fallback(&self) -> Option<Fallback> {
        self.fallback.get().copied()
    }

    /// The pairs the filter's table holds now and their version (the
    /// writer re-reads them when the version moved).
    pub(super) fn active(&self) -> &Cell<MAX_MATCHES> {
        &self.active
    }

    /// Sets the filter's match table from `dest` when its generation is
    /// newer than the table's (the publish's, after the destinations moved,
    /// and the ring's open). Before the call the active set narrows to the
    /// pairs both tables hold; after a table the filter took, it is the new
    /// table; after a refusal it stays narrowed (a later change tries
    /// again). The control side only: never on the hot path.
    pub(super) fn program(&self, dest: &RxDestinations) {
        let Some(ring) = self.attached.get() else {
            return;
        };
        let mut done = self
            .programmed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if done.is_some_and(|g| g >= dest.generation) {
            return;
        }
        let table = match_table(&dest.pairs);
        let before = self
            .active
            .read()
            .map_or([None; MAX_MATCHES], |(_, w)| active_pairs(&w));
        self.active
            .write(active_words(kept(&before, table.pairs())));
        let (input, len) = table.input();
        match ring.device.set_match(&input[..len]) {
            Ok(()) => {
                self.active.write(active_words(table.pairs()));
                *done = Some(dest.generation);
                drop(done);
                info!(
                    generation = dest.generation,
                    pairs = table.pairs().len(),
                    left_out = table.left_out,
                    "RX kernel ring: the filter's match table set from our flows"
                );
                if table.left_out > 0 {
                    warn!(
                        left_out = table.left_out,
                        held = MAX_MATCHES,
                        "RX kernel ring: more flow destinations than the filter's table holds; those flows read their sockets"
                    );
                }
            }
            Err(e) => {
                drop(done);
                warn!(
                    generation = dest.generation,
                    error = %e,
                    "RX kernel ring: the filter refused the match table; the flows it does not hold read their sockets"
                );
            }
        }
    }

    /// The source's state, while a ring is open.
    pub(super) fn view(&self) -> Option<KernelRing> {
        let ring = self.attached.get()?;
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let c = &self.counts;
        let matches = self.active.read().map_or(0, |(_, w)| {
            w.iter().filter(|&&w| word_pair(w).is_some()).count() as u32
        });
        Some(KernelRing {
            info: ring.info,
            detached: c.detached.load(Ordering::Relaxed),
            matches,
            packets: get(&c.packets),
            unrouted: get(&c.unrouted),
            bad_slots: get(&c.bad_slots),
            lost: get(&c.lost),
            full_reads: get(&c.full_reads),
            copies: get(&c.copies),
        })
    }

    /// Whether a ring is open and not detached.
    pub(super) fn live(&self) -> bool {
        self.attached.get().is_some() && !self.counts.detached.load(Ordering::Relaxed)
    }
}

/// Opens a ring of [`SLOTS`] slots in copy mode on the adapter holding
/// `ip` (Windows), or says why not.
pub(super) fn open(ip: Ipv4Addr) -> Result<Attached, Fallback> {
    #[cfg(windows)]
    {
        windows::open(ip, SLOTS, false)
    }
    #[cfg(not(windows))]
    {
        let _ = ip;
        Err(Fallback::NotWindows)
    }
}

/// Why a ring is not opened for an RX thread that writes the rings.
pub(super) fn thread_fallback() -> Fallback {
    if cfg!(windows) {
        Fallback::RxThreadWrites
    } else {
        Fallback::NotWindows
    }
}

#[cfg(test)]
mod tests;
