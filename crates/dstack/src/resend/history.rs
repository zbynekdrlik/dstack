// SPDX-License-Identifier: MIT OR Apache-2.0

//! The packets a TX device keeps for resends (dstack #524).
//!
//! Each TX flow slot has a ring of [`HISTORY`] entries, allocated by the
//! resend server the first time a receiver holds a lease on that slot's
//! flow ([`History::lease`]), never by the TX thread. While the slot's lease
//! lives the TX pass keeps each packet it sends ([`Kept::keep`]): its stamp,
//! its destination and its bytes, in the entry the stamp picks ((stamp /
//! fpp) mod [`HISTORY`]). Without a lease the TX pass reads one atomic and
//! keeps nothing.
//!
//! An entry is seqlocked (the TX thread is its only writer, the resend
//! server its reader): the writer makes the entry's word odd, stores the
//! fields and the bytes as atomic words, then makes it even; a reader that
//! meets a write, or sees the word move, tries again ([`READ_TRIES`]) and
//! then gives up (a torn read is never sent). No lock, no allocation, no
//! log in the TX pass.

use std::net::SocketAddrV4;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering, fence};

use super::wire::MAX_RESENT_PACKET;
use crate::media::packet::MEDIA_HEADER;
use crate::media::tx::MAX_FLOWS;

/// The packets kept a flow: at 96 kHz 85 ms of 32-frame packets, 43 ms of
/// 16-frame ones; a receiver asks again only within its own latency.
pub const HISTORY: usize = 256;

/// A kept packet's words.
const WORDS: usize = MAX_RESENT_PACKET.div_ceil(8);

/// How often a reader tries an entry that a write is changing.
pub const READ_TRIES: usize = 16;

/// A destination as one word, never 0 ([`dest_word`]).
pub fn dest_word(dest: SocketAddrV4) -> u64 {
    (1 << 48) + (u64::from(dest.ip().to_bits()) << 16) + u64::from(dest.port())
}

/// One kept packet.
#[derive(Debug)]
struct Entry {
    seq: AtomicU32,
    stamp: AtomicU64,
    /// [`dest_word`] of where it went; 0 before the first write.
    dest: AtomicU64,
    len: AtomicU32,
    words: [AtomicU64; WORDS],
}

impl Entry {
    fn new() -> Entry {
        Entry {
            seq: AtomicU32::new(0),
            stamp: AtomicU64::new(0),
            dest: AtomicU64::new(0),
            len: AtomicU32::new(0),
            words: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }
}

/// What a reader found for a stamp ([`Kept::find`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// The packet, its length in bytes (copied to the caller's buffer).
    Kept(usize),
    /// Not kept: never sent, gone from the ring, or sent elsewhere.
    Missing,
    /// Every try met a write under way.
    Torn,
}

/// One slot's ring (module doc).
#[derive(Debug)]
pub struct Kept {
    entries: Box<[Entry]>,
    /// The stamp of the packet kept last: where a NACK's stamps are read
    /// near ([`crate::clock::from_stamp`]).
    newest: AtomicU64,
}

impl Kept {
    fn new() -> Kept {
        Kept {
            entries: (0..HISTORY).map(|_| Entry::new()).collect(),
            newest: AtomicU64::new(0),
        }
    }

    fn entry(&self, stamp: u64, fpp: u16) -> &Entry {
        let at = (stamp / u64::from(fpp)) as usize % HISTORY;
        &self.entries[at]
    }

    /// Keeps the packet `packet` stamped `stamp` (samples), one of `fpp`
    /// frames, sent to `dest`. The TX thread is the only caller. A packet
    /// past [`MAX_RESENT_PACKET`], shorter than a Dante packet's header (a
    /// write that failed) or of `fpp` 0 is not kept: `false`.
    pub fn keep(&self, stamp: u64, fpp: u16, dest: SocketAddrV4, packet: &[u8]) -> bool {
        if fpp == 0 || !(MEDIA_HEADER..=MAX_RESENT_PACKET).contains(&packet.len()) {
            return false;
        }
        let e = self.entry(stamp, fpp);
        e.seq.fetch_add(1, Ordering::Relaxed);
        fence(Ordering::Release);
        e.stamp.store(stamp, Ordering::Relaxed);
        e.dest.store(dest_word(dest), Ordering::Relaxed);
        e.len.store(packet.len() as u32, Ordering::Relaxed);
        for (word, chunk) in e.words.iter().zip(packet.chunks(8)) {
            let mut w = [0u8; 8];
            w[..chunk.len()].copy_from_slice(chunk);
            word.store(u64::from_le_bytes(w), Ordering::Relaxed);
        }
        e.seq.fetch_add(1, Ordering::Release);
        self.newest.store(stamp, Ordering::Relaxed);
        true
    }

    /// The stamp of the packet kept last (0 before any).
    pub fn newest(&self) -> u64 {
        self.newest.load(Ordering::Relaxed)
    }

    /// Copies the packet stamped `stamp`, one of `fpp` frames, that went to
    /// `dest`, into `out`.
    pub fn find(
        &self,
        stamp: u64,
        fpp: u16,
        dest: SocketAddrV4,
        out: &mut [u8; MAX_RESENT_PACKET],
    ) -> Found {
        if fpp == 0 {
            return Found::Missing;
        }
        let e = self.entry(stamp, fpp);
        for _ in 0..READ_TRIES {
            let s = e.seq.load(Ordering::Acquire);
            if s.is_multiple_of(2) {
                let ours = e.stamp.load(Ordering::Relaxed) == stamp
                    && e.dest.load(Ordering::Relaxed) == dest_word(dest);
                let len = (e.len.load(Ordering::Relaxed) as usize).min(MAX_RESENT_PACKET);
                if ours {
                    for (chunk, word) in out[..len].chunks_mut(8).zip(&e.words) {
                        let w = word.load(Ordering::Relaxed).to_le_bytes();
                        chunk.copy_from_slice(&w[..chunk.len()]);
                    }
                }
                fence(Ordering::Acquire);
                if e.seq.load(Ordering::Relaxed) == s {
                    return if ours {
                        Found::Kept(len)
                    } else {
                        Found::Missing
                    };
                }
            }
            std::hint::spin_loop();
        }
        Found::Torn
    }
}

/// Every TX slot's ring and lease flag (module doc).
#[derive(Debug)]
pub struct History {
    slots: [OnceLock<Kept>; MAX_FLOWS],
    leased: [AtomicBool; MAX_FLOWS],
}

impl Default for History {
    fn default() -> History {
        History::new()
    }
}

impl History {
    /// No ring allocated, no slot leased.
    pub fn new() -> History {
        History {
            slots: std::array::from_fn(|_| OnceLock::new()),
            leased: std::array::from_fn(|_| AtomicBool::new(false)),
        }
    }

    /// The ring the TX pass keeps `slot`'s packets in: `Some` only while a
    /// lease on it lives. One atomic load (two with a lease); never
    /// allocates.
    pub fn keeping(&self, slot: usize) -> Option<&Kept> {
        if self.leased.get(slot)?.load(Ordering::Acquire) {
            self.slots[slot].get()
        } else {
            None
        }
    }

    /// `slot`'s ring, leased or not (the server's reads); `None` before
    /// its first lease.
    pub fn kept(&self, slot: usize) -> Option<&Kept> {
        self.slots.get(slot)?.get()
    }

    /// Starts (`on`) or ends keeping `slot`'s packets. The first start
    /// allocates the slot's ring: call it from the server, never the TX
    /// thread. A slot past [`MAX_FLOWS`] is ignored.
    pub fn lease(&self, slot: usize, on: bool) {
        let Some(flag) = self.leased.get(slot) else {
            return;
        };
        if on {
            self.slots[slot].get_or_init(Kept::new);
        }
        flag.store(on, Ordering::Release);
    }

    /// Whether `slot`'s packets are kept now.
    pub fn leased(&self, slot: usize) -> bool {
        self.leased
            .get(slot)
            .is_some_and(|f| f.load(Ordering::Acquire))
    }
}

#[cfg(test)]
mod tests;
