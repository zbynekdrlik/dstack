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
//!   table); a flow past them reads its socket. A pair the filter holds
//!   keeps its place: a new flow never evicts a running one.
//! - **Who reads it:** the rings' writer when it drains per block (the
//!   engine's pump, or an app's consumer: [`super::RxShared::pump_intake`],
//!   [`super::RxShared::app_intake`]; in the low-latency profile the pump
//!   for the slots the filter's table holds, [`super::RxShared::ring_intake`],
//!   while the RX thread writes the rest and drops the ring slots' socket
//!   copies, `split.rs`); it needs no wake. It is opened at that claim,
//!   never for the RX thread (its poll would need the ring's wake event). Each drain reads every packet published
//!   ([`layout::Reader`]), routes it by its (destination, port) to the flow
//!   slot whose plan receives there, and places it exactly as a socket's
//!   datagram (`intake::receive`); then gives the tail back.
//! - **Which slots:** a slot reads the ring only while its destination is
//!   in the table the filter holds now (the active set, written after the
//!   filter took the table, and narrowed to the pairs of both tables
//!   before a change; a narrowing waits until no drain still applies the
//!   wider set, `Shared::enter`/`applying`/`leave`, so a pair leaves the
//!   filter only once no drain drops its socket copies). Every other slot
//!   reads its socket as before.
//! - **No packet twice, none lost** (`intake/ring.rs`): in copy mode the
//!   flow sockets still receive the same packets; a slot that reads the
//!   ring drops its socket's datagrams (counted [`KernelRing::copies`],
//!   never `stray`) BEFORE the drain reads the head, and the filter puts a
//!   frame into the ring before it hands it up, so each dropped datagram
//!   is read from the ring. A slot coming to the ring reads its socket
//!   first (what came before the filter took its pair is only there); a
//!   slot leaving it (the table narrowed, the ring detached) reads the
//!   ring once more, then its socket; after either switch, at that drain
//!   and the next, the slot drops what the other source placed already
//!   (frames in a run it recorded while it touched the ring; a hole given
//!   up is in no run, so its filler plays as before), until a packet past
//!   its furthest end comes or the clock is on another time base. A slot
//!   that reads only its socket keeps today's order. In steal mode the socket
//!   simply gets nothing. dstack opens copy mode (steal mode is dasio's
//!   next step on mbc).
//! - **The arrival stamp** (item 4): the ring's receive time is 100 ns
//!   interrupt time; the drain reads the interrupt time and the wall clock
//!   together, with its own clocks at its start, and each packet's arrival
//!   is the wall clock less its age on the interrupt clock (a packet stamped
//!   after that read is 0 old). So its wake delay is exactly the interrupt
//!   clock's difference, and a slot read from the ring gets the wire
//!   lateness, the wake and write delays and the network latency dstack
//!   #234 has only on Linux ([`super::RxShared::stamped`]).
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
//!   rebind of the adapter) is read once more, then every slot is back on
//!   its socket, with a warning.
//! - **Closed and opened again** (`keep.rs`): the control side closes a
//!   detached ring's handle once no reader is in its mapping (an open one
//!   keeps the filter from stopping), and opens a ring again at growing
//!   waits; the slots then join it as at a first open.

use std::fmt;
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use tracing::{info, warn};

use super::RxDestinations;
use crate::media::tx::Cell;

#[cfg(test)]
pub(crate) mod fixture;
pub mod ioctl;
mod keep;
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
    /// The RX thread writes the rings (a device without a pump, or a pump
    /// that claimed none): a ring is read only per block, by a drain.
    RxThreadWrites,
    /// The device has no RX channel: it takes none of the adapter's 4
    /// rings (the low-latency claim, dstack #464).
    NoRx,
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
    /// An app that runs without elevation on a PC with the filter
    /// ([`Fallback::NoAccess`]) is usual too.
    pub fn expected(&self) -> bool {
        matches!(
            self,
            Fallback::NotWindows
                | Fallback::RxThreadWrites
                | Fallback::NoRx
                | Fallback::NoDevice
                | Fallback::NoAccess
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
                "the RX thread writes the rings (no engine pump): a ring is read only by a drain per block"
            ),
            Fallback::NoRx => write!(f, "the device has no RX channel: it takes no ring"),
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
    /// Which of the device's rings it is, from 1 ([`Shared::attach`]).
    pub(super) number: u64,
}

/// The open ring as its writer uses it inside one drain
/// ([`Shared::enter_ring`]).
#[derive(Debug, Clone, Copy)]
pub(super) struct Live {
    pub(super) number: u64,
    pub(super) mem: RingMem,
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
            number: 0,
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
    /// The filter detached it: every flow reads its socket again, until a
    /// ring opens again.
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

/// The open ring and its table as the control side last set it.
#[derive(Debug)]
struct Programmed {
    /// The open ring, held here only (a moment longer by
    /// [`Shared::attached`]'s caller): dropped, its handle closes.
    ring: Option<Arc<Attached>>,
    /// The destinations' generation it was set from (`None`: never).
    generation: Option<u64>,
    /// The pairs the filter holds, in the table's order.
    held: [SocketAddrV4; MAX_MATCHES],
    len: usize,
}

impl Programmed {
    fn held(&self) -> &[SocketAddrV4] {
        &self.held[..self.len]
    }

    /// Takes the ring out; its table is gone with it.
    fn unset(&mut self) -> Option<Arc<Attached>> {
        self.generation = None;
        self.len = 0;
        self.ring.take()
    }
}

/// [`Shared::writer`] while no drain reads the active set.
const IDLE: u64 = 0;
/// [`Shared::writer`] while a drain is about to read it.
const ENTERING: u64 = u64::MAX;
/// The longest the control side waits for a running drain before it
/// narrows the filter's table ([`Shared::program`]): a drain takes well
/// under a millisecond; a thread held past this is warned.
pub(super) const WRITER_WAIT: std::time::Duration = std::time::Duration::from_millis(200);

/// Whether the writer's state `state` ([`Shared::writer`]) uses no active
/// set older than `version`: idle, or applying `version` or later.
fn applied(state: u64, version: u32) -> bool {
    match state {
        IDLE => true,
        ENTERING => false,
        s => s > u64::from(version),
    }
}

/// Whether a fallback is logged as a WARN: never in the low-latency
/// profile's open (`quiet`, dstack #464: a PC whose filter cannot give a
/// ring runs exactly as before it had one, so its every device start says
/// why in an INFO line), else when it is not a PC's usual state
/// ([`Fallback::expected`]).
pub(super) fn warns(why: Fallback, quiet: bool) -> bool {
    !quiet && !why.expected()
}

/// The device's ring source: the open ring, why none, the table the filter
/// holds, the counts.
#[derive(Debug)]
pub(super) struct Shared {
    /// The open ring for its readers, null without one: read only inside a
    /// section (`drain`, `look`; `keep.rs`).
    live: AtomicPtr<Attached>,
    /// The ring's writer in the mapping: a drain.
    drain: keep::Section,
    /// The RX thread in it, under the low-latency split
    /// ([`Shared::copies`]).
    look: keep::Section,
    /// The last ring its writer is done with ([`Shared::done_with`]).
    done: AtomicU64,
    /// The rings attached so far: the newest one's number.
    opened: AtomicU64,
    /// What the newest ring is (kept once it is closed).
    info: Mutex<Option<RingInfo>>,
    /// The close and the next open (`keep.rs`).
    keeper: Mutex<keep::Keeper>,
    /// Tests: what the next open gives instead of the OS's (a ring built
    /// in memory, or a fallback).
    #[cfg(test)]
    test_open: Mutex<Option<Result<Attached, Fallback>>>,
    fallback: OnceLock<Fallback>,
    /// The pairs the filter's table holds now, for the writer (seqlocked).
    active: Cell<MAX_MATCHES>,
    /// The open ring and the filter's table as last set.
    programmed: Mutex<Programmed>,
    /// The writer's drain: [`IDLE`], [`ENTERING`], or the active set's
    /// version it applies plus 1 ([`Shared::enter`], [`Shared::program`]).
    writer: AtomicU64,
    /// The flow slots whose packets the last drain read from the ring, one
    /// bit each (their receive times are stamped: [`super::RxShared::stamped`]).
    ring_slots: AtomicU32,
    pub(super) counts: Counts,
}

impl Default for Shared {
    fn default() -> Self {
        Shared {
            live: AtomicPtr::new(std::ptr::null_mut()),
            drain: keep::Section::default(),
            look: keep::Section::default(),
            done: AtomicU64::new(0),
            opened: AtomicU64::new(0),
            info: Mutex::new(None),
            keeper: Mutex::default(),
            #[cfg(test)]
            test_open: Mutex::new(None),
            fallback: OnceLock::new(),
            active: Cell::new(),
            programmed: Mutex::new(Programmed {
                ring: None,
                generation: None,
                held: [SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0); MAX_MATCHES],
                len: 0,
            }),
            writer: AtomicU64::new(IDLE),
            ring_slots: AtomicU32::new(0),
            counts: Counts::default(),
        }
    }
}

impl Shared {
    /// The open ring, for the control side and a claim (it takes a lock,
    /// and its last holder closes it: never on the hot path).
    pub(super) fn attached(&self) -> Option<Arc<Attached>> {
        self.programmed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ring
            .clone()
    }

    /// The rings attached so far: the newest one's number (0: none).
    fn opened(&self) -> u64 {
        self.opened.load(Ordering::Relaxed)
    }

    /// The open ring for a reader.
    ///
    /// # Safety
    ///
    /// The caller is inside one of the two sections, and uses nothing of
    /// the ring after it left it.
    unsafe fn live(&self) -> Option<&Attached> {
        // SAFETY: the pointer is the `Arc`'s in `programmed`; the control
        // side sets it to null and drops that only once both sections were
        // seen past every stay that could have read it (`keep.rs`).
        unsafe { self.live.load(Ordering::SeqCst).as_ref() }
    }

    /// The ring's writer goes into the mapping, until
    /// [`Shared::leave_ring`]: the open ring, whose memory it uses only
    /// until then.
    pub(super) fn enter_ring(&self) -> Option<Live> {
        self.drain.enter();
        // SAFETY: inside `drain`; its copy of the memory is used only
        // inside it (`RingSide`, by this doc).
        let ring = unsafe { self.live() }?;
        Some(Live {
            number: ring.number,
            mem: ring.mem,
            clock: ring.clock,
        })
    }

    /// The ring's writer is out of the mapping.
    pub(super) fn leave_ring(&self) {
        self.drain.leave();
    }

    /// Takes `ring` as the device's ring (`false`: one is open already, and
    /// `ring` is dropped, which closes it).
    pub(super) fn attach(&self, mut ring: Attached) -> bool {
        let info = ring.info;
        let mut table = self
            .programmed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if table.ring.is_some() {
            return false;
        }
        ring.number = self.opened() + 1;
        self.opened.store(ring.number, Ordering::Relaxed);
        self.counts.detached.store(false, Ordering::Relaxed);
        *self.info.lock().unwrap_or_else(PoisonError::into_inner) = Some(info);
        let ring = table.ring.insert(Arc::new(ring));
        self.live
            .store(Arc::as_ptr(ring).cast_mut(), Ordering::SeqCst);
        drop(table);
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
        self.not_used_as(why, false);
    }

    /// [`Shared::not_used`], an INFO line whatever the reason when `quiet`
    /// ([`warns`]).
    pub(super) fn not_used_as(&self, why: Fallback, quiet: bool) {
        if self.fallback.set(why).is_err() || why == Fallback::NotWindows {
            return;
        }
        if warns(why, quiet) {
            warn!(why = %why, "RX kernel ring not used: the flows read their sockets");
        } else {
            info!(why = %why, "RX kernel ring not used: the flows read their sockets");
        }
    }

    /// Opens a ring on the adapter holding `ip` ([`open`]; tests: what
    /// [`Shared::offer`] left).
    pub(super) fn open(&self, ip: Ipv4Addr) -> Result<Attached, Fallback> {
        #[cfg(test)]
        if let Some(given) = self
            .test_open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            return given;
        }
        open(ip)
    }

    /// Tests: the next [`Shared::open`] gives `given`.
    #[cfg(test)]
    pub(super) fn offer(&self, given: Result<Attached, Fallback>) {
        *self
            .test_open
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(given);
    }

    /// Tests: whether an offered open is still untaken.
    #[cfg(test)]
    pub(super) fn offered(&self) -> bool {
        self.test_open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// Whether the filter puts `pair`'s frames into the ring now: a ring is
    /// open and not detached, and the active set holds the pair (written
    /// BEFORE a narrowing's IOCTL, so a reader that sees the pair after a
    /// fence saw it before the filter stopped copying it). The RX thread's
    /// check before it drops a socket copy under the low-latency split
    /// (dstack #464, `split::drop_copies`): a copy dropped is in the ring.
    pub(super) fn copies(&self, pair: SocketAddrV4) -> bool {
        self.look.enter();
        // SAFETY: inside `look`, and only this expression uses it.
        let copying = unsafe { self.live() }.is_some_and(|ring| !ring.mem.detached());
        self.look.leave();
        copying
            && self
                .active
                .read()
                .is_some_and(|(_, w)| active_pairs(&w).contains(&Some(pair)))
    }

    /// Why no ring, once that was decided.
    pub(super) fn fallback(&self) -> Option<Fallback> {
        self.fallback.get().copied()
    }

    /// The pairs the filter's table holds now and their version (the
    /// writer re-reads them when the version moved).
    #[cfg(test)]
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
        let mut done = self
            .programmed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(ring) = done.ring.clone() else {
            return;
        };
        if done.generation.is_some_and(|g| g >= dest.generation) {
            return;
        }
        // A running flow keeps its place: a new one never evicts it.
        let table = match_table(done.held(), &dest.pairs);
        let before = self
            .active
            .read()
            .map_or([None; MAX_MATCHES], |(_, w)| active_pairs(&w));
        let narrowed = kept(&before, table.pairs()).count() < before.iter().flatten().count();
        self.active
            .write(active_words(kept(&before, table.pairs())));
        // A drain that read the wider set drops a leaving slot's socket
        // copies; the filter stops copying it only once no drain does.
        if narrowed {
            self.wait_for_writer(self.active.version());
        }
        let (input, len) = table.input();
        match ring.device.set_match(&input[..len]) {
            Ok(()) => {
                self.active.write(active_words(table.pairs()));
                done.generation = Some(dest.generation);
                done.held[..table.pairs().len()].copy_from_slice(table.pairs());
                done.len = table.pairs().len();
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

    /// Waits until no drain uses an active set older than `version`: the
    /// writer is idle (its next drain reads the set written before this
    /// call) or applies `version` or later. At most [`WRITER_WAIT`], then a
    /// warning (the table changes all the same).
    fn wait_for_writer(&self, version: u32) {
        // Pairs with `enter`'s store and fence: one of the two sees the
        // other (the set was written before this fence).
        std::sync::atomic::fence(Ordering::SeqCst);
        let start = std::time::Instant::now();
        loop {
            if applied(self.writer.load(Ordering::SeqCst), version) {
                return;
            }
            if start.elapsed() >= WRITER_WAIT {
                warn!(
                    wait_ms = WRITER_WAIT.as_millis() as u64,
                    "RX kernel ring: a drain held the old match table past the wait; the table narrows all the same"
                );
                return;
            }
            std::thread::sleep(std::time::Duration::from_micros(100));
        }
    }

    /// The writer's drain begins: it reads the active set (the words and
    /// their version, `None` while a write is under way); then it says
    /// which it applies ([`Shared::applying`]) until [`Shared::leave`].
    pub(super) fn enter(&self) -> Option<(u32, [u64; MAX_MATCHES])> {
        self.writer.store(ENTERING, Ordering::SeqCst);
        std::sync::atomic::fence(Ordering::SeqCst);
        self.active.read()
    }

    /// The drain applies the active set of `version` (`None`: none read
    /// yet, so no slot reads the ring and none drops a copy: any narrowing
    /// is safe).
    pub(super) fn applying(&self, version: Option<u32>) {
        let state = version.map_or(u64::from(u32::MAX), u64::from) + 1;
        self.writer.store(state, Ordering::SeqCst);
    }

    /// The writer's drain is done with the active set.
    pub(super) fn leave(&self) {
        self.writer.store(IDLE, Ordering::SeqCst);
    }

    /// The flow slots the last drain read from the ring (`mask`, one bit
    /// each).
    pub(super) fn set_ring_slots(&self, mask: u32) {
        self.ring_slots.store(mask, Ordering::Relaxed);
    }

    /// Whether the last drain read flow slot `slot` from the ring.
    pub(super) fn ring_slot(&self, slot: usize) -> bool {
        1u32.checked_shl(slot as u32)
            .is_some_and(|bit| self.ring_slots.load(Ordering::Relaxed) & bit != 0)
    }

    /// The source's state, once a ring was open (`detached` while it is
    /// closed).
    pub(super) fn view(&self) -> Option<KernelRing> {
        let info = (*self.info.lock().unwrap_or_else(PoisonError::into_inner))?;
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let c = &self.counts;
        let matches = self.active.read().map_or(0, |(_, w)| {
            w.iter().filter(|&&w| word_pair(w).is_some()).count() as u32
        });
        Some(KernelRing {
            info,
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
