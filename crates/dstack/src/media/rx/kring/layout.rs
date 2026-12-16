// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The kernel RX ring's memory as dasio's filter lays it out (version 1,
//! dasio `drivers/ndis-pacer/core/rx_ring.h`; final after dasio's
//! copy-mode proof on mbc, 16.12.2026), and its one reader's side
//! ([`Reader`]): the header's check, a slot's metadata, the window of
//! slots to read with its lap, the tail given back.
//!
//! Little endian. A header page of [`HEADER_BYTES`]: the magic `DRXR`, the
//! version, the slot count (a power of 2, [`MIN_SLOTS`]..[`MAX_SLOTS`]),
//! the slot bytes, the data offset; `head` (8 bytes, written only by the
//! filter, published with release order) at [`OFF_HEAD`], `tail` (8 bytes,
//! written only by the reader) at [`OFF_TAIL`], `wake` at [`OFF_WAKE`]
//! (unused here: the pump reads per block and never waits on the ring),
//! `detached` at [`OFF_DETACHED`]. Then the slots: packet number `n` is in
//! slot `n & (slots - 1)`, [`META_BYTES`] of metadata (receive time in
//! 100 ns interrupt time, source and destination IPv4 as on the wire and
//! UDP ports, the payload's offset and length in the frame, the frame's
//! length, `n`'s low 32 bits), then the whole Ethernet frame.
//!
//! One slot is one packet of the sender. A NIC's UDP receive coalescing
//! joins several packets of a flow into one frame; the filter gives each a
//! slot of its own with the joined frame's headers, whose IP and UDP
//! lengths are the run's. So the payload comes from the slot's payload
//! offset and length only, never from the copied headers ([`parse_slot`]);
//! the packets of one joined frame share a receive time.

use std::fmt;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::ops::Range;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// The header's first word: the bytes "DRXR" in memory order.
pub const MAGIC: u32 = 0x5258_5244;
/// The layout this reader knows.
pub const VERSION: u32 = 1;
/// The header page; the first slot starts here.
pub const HEADER_BYTES: usize = 4096;
/// One slot: its metadata and its frame.
pub const SLOT_BYTES: usize = 2048;
/// A slot's metadata before its frame.
pub const META_BYTES: usize = 32;
/// The longest frame a slot holds.
pub const MAX_FRAME: usize = SLOT_BYTES - META_BYTES;
/// The fewest and the most slots of a ring.
pub const MIN_SLOTS: u32 = 64;
pub const MAX_SLOTS: u32 = 4096;
/// Where the header's words are.
pub const OFF_HEAD: usize = 64;
pub const OFF_TAIL: usize = 128;
pub const OFF_WAKE: usize = 192;
pub const OFF_DETACHED: usize = 256;
/// The header's first bytes [`check_header`] reads (magic to data offset).
pub const HEADER_FIELDS: usize = 20;

/// Why a ring's memory is not one this reader reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutError {
    /// Less than a header page.
    TooSmall {
        bytes: usize,
    },
    Magic(u32),
    Version(u32),
    SlotBytes(u32),
    DataOffset(u32),
    /// Not a power of 2 in [`MIN_SLOTS`]..[`MAX_SLOTS`].
    Slots(u32),
    /// The slots do not fit the memory.
    Size {
        slots: u32,
        bytes: usize,
    },
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LayoutError::TooSmall { bytes } => write!(f, "{bytes} bytes hold no header page"),
            LayoutError::Magic(m) => write!(f, "magic {m:#010x}, not DRXR"),
            LayoutError::Version(v) => write!(f, "layout version {v}, this reader reads {VERSION}"),
            LayoutError::SlotBytes(b) => write!(f, "slot bytes {b}, not {SLOT_BYTES}"),
            LayoutError::DataOffset(d) => write!(f, "data offset {d}, not {HEADER_BYTES}"),
            LayoutError::Slots(n) => {
                write!(f, "{n} slots, not a power of 2 in {MIN_SLOTS}..{MAX_SLOTS}")
            }
            LayoutError::Size { slots, bytes } => write!(f, "{slots} slots in {bytes} bytes"),
        }
    }
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    let mut w = [0u8; 8];
    w.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(w)
}

/// The slot count of a ring whose header begins with `header` in a
/// mapping of `bytes`, checked as dasio's reader checks it
/// (`rxring-reader.ps1`): magic, version 1, slot bytes 2048, data offset
/// 4096, a power-of-2 slot count in range, and the slots inside the
/// mapping.
pub fn check_header(header: &[u8; HEADER_FIELDS], bytes: usize) -> Result<u32, LayoutError> {
    if bytes < HEADER_BYTES {
        return Err(LayoutError::TooSmall { bytes });
    }
    let magic = u32_at(header, 0);
    if magic != MAGIC {
        return Err(LayoutError::Magic(magic));
    }
    let version = u32_at(header, 4);
    if version != VERSION {
        return Err(LayoutError::Version(version));
    }
    let slots = u32_at(header, 8);
    let slot_bytes = u32_at(header, 12);
    if slot_bytes as usize != SLOT_BYTES {
        return Err(LayoutError::SlotBytes(slot_bytes));
    }
    let data = u32_at(header, 16);
    if data as usize != HEADER_BYTES {
        return Err(LayoutError::DataOffset(data));
    }
    if !(MIN_SLOTS..=MAX_SLOTS).contains(&slots) || !slots.is_power_of_two() {
        return Err(LayoutError::Slots(slots));
    }
    if bytes < HEADER_BYTES + slots as usize * SLOT_BYTES {
        return Err(LayoutError::Size { slots, bytes });
    }
    Ok(slots)
}

/// One packet of a slot, as its metadata says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotPacket {
    /// When the filter received its frame, 100 ns interrupt time (the
    /// packets of one joined frame share it).
    pub time_100ns: u64,
    pub src: SocketAddrV4,
    pub dst: SocketAddrV4,
    /// The payload's bytes inside the slot (after the metadata): the
    /// slot's payload offset and length, never the copied headers'.
    pub payload: Range<usize>,
}

/// Why a slot is not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotError {
    /// The slot's number is not the one its place says (`want` is the
    /// low 32 bits of the packet number read).
    Sequence { want: u32, got: u32 },
    /// The lengths do not fit the slot: a frame longer than
    /// [`MAX_FRAME`], or a payload past the frame's end.
    Lengths { frame: u16, offset: u16, len: u16 },
}

/// Packet number `n`'s slot metadata `meta`: its addresses, receive time
/// and where its payload is (dstack #464's reader rule: the slot's payload
/// offset and length; a joined frame's slots keep the run's IP and UDP
/// lengths, which are wrong for the one packet).
pub fn parse_slot(meta: &[u8; META_BYTES], n: u64) -> Result<SlotPacket, SlotError> {
    let want = n as u32;
    let got = u32_at(meta, 28);
    if got != want {
        return Err(SlotError::Sequence { want, got });
    }
    let offset = u16_at(meta, 20);
    let len = u16_at(meta, 22);
    let frame = u16_at(meta, 24);
    let end = usize::from(offset) + usize::from(len);
    if usize::from(frame) > MAX_FRAME || end > usize::from(frame) {
        return Err(SlotError::Lengths { frame, offset, len });
    }
    let ip = |at: usize| Ipv4Addr::new(meta[at], meta[at + 1], meta[at + 2], meta[at + 3]);
    Ok(SlotPacket {
        time_100ns: u64_at(meta, 0),
        src: SocketAddrV4::new(ip(8), u16_at(meta, 16)),
        dst: SocketAddrV4::new(ip(12), u16_at(meta, 18)),
        payload: META_BYTES + usize::from(offset)..META_BYTES + end,
    })
}

/// The slots to read at one look: packet numbers `from..head`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub from: u64,
    pub head: u64,
    /// Packets the filter's head passed over before this reader read them
    /// (a lap: `head` more than a ring ahead of the tail). dasio's filter
    /// never laps (a full ring drops the packet there, its `Full`); a
    /// reader that trusts nothing still counts it, never silently.
    pub lost: u64,
    /// Every slot was unread at this look: the filter may have dropped
    /// packets since the last (its `Full`; they show as the flows' holes).
    pub full: bool,
    /// The head stood behind the tail: no packet to read, the tail goes
    /// back to the head.
    pub back: bool,
}

/// The window of a ring of `slots` slots whose filter published `head`
/// packets, read up to `tail`.
pub fn window(head: u64, tail: u64, slots: u32) -> Window {
    let slots = u64::from(slots);
    let Some(waiting) = head.checked_sub(tail) else {
        return Window {
            from: head,
            head,
            lost: 0,
            full: false,
            back: true,
        };
    };
    let lost = waiting.saturating_sub(slots);
    Window {
        from: tail + lost,
        head,
        lost,
        full: waiting >= slots,
        back: false,
    }
}

/// A ring's memory: the filter's mapping in this process (or a test's).
/// Only raw reads and atomics, never a reference into memory the filter
/// writes.
#[derive(Debug, Clone, Copy)]
pub struct RingMem {
    base: NonNull<u8>,
    bytes: usize,
}

// SAFETY: the memory is a mapping that stays put for the ring's life; its
// words shared with the filter are read and written through atomics, and
// a slot is read only between the head's acquire load and the tail's
// release store, while the filter does not write it.
unsafe impl Send for RingMem {}
unsafe impl Sync for RingMem {}

impl RingMem {
    /// The ring at `base`, `bytes` long; `None` for a null or not 8-byte
    /// aligned base, or less than a header page.
    ///
    /// # Safety
    ///
    /// `base` must point at `bytes` bytes readable, and writable at the
    /// tail word, for as long as this value (or a copy) is used; another
    /// party may write them only as the ring's contract allows (the
    /// header's head and detached words, a slot the reader has given back).
    pub unsafe fn new(base: *mut u8, bytes: usize) -> Option<RingMem> {
        let base = NonNull::new(base)?;
        (base.as_ptr() as usize).is_multiple_of(8).then_some(())?;
        (bytes >= HEADER_BYTES).then_some(RingMem { base, bytes })
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// The header's fields [`check_header`] reads.
    pub fn header(&self) -> [u8; HEADER_FIELDS] {
        let mut out = [0u8; HEADER_FIELDS];
        // SAFETY: inside the header page (`new` checked its size).
        unsafe { std::ptr::copy_nonoverlapping(self.base.as_ptr(), out.as_mut_ptr(), out.len()) };
        out
    }

    fn word64(&self, at: usize) -> &AtomicU64 {
        // SAFETY: `at` is a header offset, 8-aligned in an 8-aligned
        // mapping of at least a header page; the word is only ever
        // accessed atomically.
        unsafe { AtomicU64::from_ptr(self.base.as_ptr().add(at).cast()) }
    }

    /// The packets the filter published (acquire: their slots are then
    /// written).
    pub fn head(&self) -> u64 {
        self.word64(OFF_HEAD).load(Ordering::Acquire)
    }

    /// The tail as the header holds it.
    pub fn tail(&self) -> u64 {
        self.word64(OFF_TAIL).load(Ordering::Relaxed)
    }

    /// Gives the slots before `tail` back to the filter (release: every
    /// read of them is done).
    pub fn set_tail(&self, tail: u64) {
        self.word64(OFF_TAIL).store(tail, Ordering::Release);
    }

    /// The filter detached the ring (a pause or detach of the adapter, or
    /// its close): no packet comes any more.
    pub fn detached(&self) -> bool {
        // SAFETY: as `word64`, a 4-byte word at a 4-aligned offset.
        let w = unsafe { AtomicU32::from_ptr(self.base.as_ptr().add(OFF_DETACHED).cast()) };
        w.load(Ordering::Acquire) != 0
    }

    /// Where slot `index`'s bytes begin; `None` past the mapping.
    fn slot_at(&self, index: usize) -> Option<usize> {
        let at = HEADER_BYTES.checked_add(index.checked_mul(SLOT_BYTES)?)?;
        (at.checked_add(SLOT_BYTES)? <= self.bytes).then_some(at)
    }

    /// Slot `index`'s metadata.
    pub fn meta(&self, index: usize) -> Option<[u8; META_BYTES]> {
        let at = self.slot_at(index)?;
        let mut out = [0u8; META_BYTES];
        // SAFETY: inside the mapping (`slot_at`); a published slot the
        // filter does not write until the tail passes it.
        unsafe {
            std::ptr::copy_nonoverlapping(self.base.as_ptr().add(at), out.as_mut_ptr(), META_BYTES)
        };
        Some(out)
    }

    /// Copies `range` of slot `index` (inside the slot) into the start of
    /// `out`; the bytes copied (0 when it does not fit either).
    pub fn copy(&self, index: usize, range: Range<usize>, out: &mut [u8]) -> usize {
        let Some(at) = self.slot_at(index) else {
            return 0;
        };
        let len = range.end.saturating_sub(range.start);
        if range.end > SLOT_BYTES || len > out.len() {
            return 0;
        }
        // SAFETY: inside the slot, inside the mapping; `out` holds `len`.
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.base.as_ptr().add(at + range.start),
                out.as_mut_ptr(),
                len,
            )
        };
        len
    }
}

/// The ring's one reader: its own tail, given back after each read.
#[derive(Debug)]
pub struct Reader {
    mem: RingMem,
    slots: u32,
    tail: u64,
}

impl Reader {
    /// The reader of `mem`, its header checked ([`check_header`]); it
    /// starts at the header's tail.
    pub fn new(mem: RingMem) -> Result<Reader, LayoutError> {
        let slots = check_header(&mem.header(), mem.bytes())?;
        Ok(Reader {
            tail: mem.tail(),
            mem,
            slots,
        })
    }

    pub fn slots(&self) -> u32 {
        self.slots
    }

    /// The tail this reader holds.
    pub fn tail(&self) -> u64 {
        self.tail
    }

    pub fn detached(&self) -> bool {
        self.mem.detached()
    }

    /// The slots published and not read yet ([`window`]).
    pub fn window(&self) -> Window {
        window(self.mem.head(), self.tail, self.slots)
    }

    fn index(&self, n: u64) -> usize {
        (n & u64::from(self.slots - 1)) as usize
    }

    /// Packet number `n` ([`parse_slot`]); a slot outside the mapping
    /// reads as a wrong sequence (never with a valid header).
    pub fn packet(&self, n: u64) -> Result<SlotPacket, SlotError> {
        let meta = self.mem.meta(self.index(n)).ok_or(SlotError::Sequence {
            want: n as u32,
            got: 0,
        })?;
        parse_slot(&meta, n)
    }

    /// Packet number `n`'s payload into `out`; its length (0 when it does
    /// not fit `out`).
    pub fn payload(&self, n: u64, p: &SlotPacket, out: &mut [u8]) -> usize {
        self.mem.copy(self.index(n), p.payload.clone(), out)
    }

    /// Every packet before `upto` is read: the tail moves there and goes
    /// back to the filter.
    pub fn release(&mut self, upto: u64) {
        self.tail = upto;
        self.mem.set_tail(upto);
    }
}

#[cfg(test)]
mod tests;
