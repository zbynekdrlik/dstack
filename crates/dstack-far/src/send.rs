// SPDX-License-Identifier: MIT OR Apache-2.0

//! The far sender (dstack #543): cuts the audio into datagrams of
//! [`FRAMES`] frames, keeps the last second of them ([`HISTORY_NS`]) and
//! sends again what a NACK asks while it is kept.
//!
//! [`Packets`] is the pure part (no socket, no clock): what to send for the
//! audio given and for a NACK. [`Sender`] puts it on a UDP socket towards
//! one bridge and reads that bridge's NACKs between its sends.

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::wire::{self, Audio, CHANNELS, Packet, Range};

/// The frames of one datagram: 5 ms at 48 kHz.
pub const FRAMES: usize = 240;
/// How long the sender keeps what it sent, for resends.
pub const HISTORY_NS: u64 = 1_000_000_000;
/// The most datagrams one [`Sender::serve_nacks`] reads (a flood of them
/// never holds the caller's audio thread).
pub const MAX_NACK_READS: usize = 64;

const _: () = assert!(FRAMES <= wire::MAX_FRAMES);

/// The datagrams a sender keeps for `rate`: [`HISTORY_NS`] of packets of
/// `frames`, rounded up.
pub fn history_len(rate: u32, frames: usize) -> usize {
    let per_s = u64::from(rate).div_ceil(frames as u64);
    (per_s * HISTORY_NS).div_ceil(1_000_000_000) as usize
}

/// The sender's counts.
#[derive(Debug, Default)]
pub struct SendStats {
    /// New datagrams: sent the first time, or kept unsent by a drop
    /// ([`Sender::send_dropping`]).
    pub packets: AtomicU64,
    /// Datagrams sent again on a NACK.
    pub resent: AtomicU64,
    /// Packets a NACK asked that the history no longer (or never) held.
    pub unavailable: AtomicU64,
    /// NACKs read from the bridge.
    pub nacks: AtomicU64,
    /// Sends that failed.
    pub send_errors: AtomicU64,
}

impl SendStats {
    fn add(c: &AtomicU64, n: u64) {
        c.fetch_add(n, Ordering::Relaxed);
    }

    /// The counts as JSON (for a status).
    pub fn json(&self) -> serde_json::Value {
        let r = |c: &AtomicU64| c.load(Ordering::Relaxed);
        serde_json::json!({
            "packets": r(&self.packets),
            "resent": r(&self.resent),
            "unavailable": r(&self.unavailable),
            "nacks": r(&self.nacks),
            "send_errors": r(&self.send_errors),
        })
    }
}

/// The pure sender (module doc).
#[derive(Debug)]
pub struct Packets {
    stream: u32,
    rate: u32,
    frames: usize,
    /// The next datagram's sequence and first sample.
    seq: u32,
    next: u64,
    /// Interleaved samples not yet a whole datagram.
    pending: Vec<i16>,
    /// The datagrams kept, by sequence modulo its length, each with its
    /// sequence.
    history: Vec<(u32, Vec<u8>)>,
    stats: Arc<SendStats>,
}

impl Packets {
    /// A stream `stream` at `rate`, datagrams of `frames` frames.
    pub fn new(stream: u32, rate: u32, frames: usize) -> Packets {
        assert!(
            (1..=wire::MAX_FRAMES).contains(&frames),
            "frames 1..={}",
            wire::MAX_FRAMES
        );
        let len = history_len(rate, frames);
        Packets {
            stream,
            rate,
            frames,
            seq: 0,
            next: 0,
            pending: Vec::new(),
            history: (0..len).map(|_| (u32::MAX, Vec::new())).collect(),
            stats: Arc::default(),
        }
    }

    /// The counts.
    pub fn stats(&self) -> Arc<SendStats> {
        Arc::clone(&self.stats)
    }

    /// The stream id.
    pub fn stream(&self) -> u32 {
        self.stream
    }

    /// The frames written so far (whole datagrams and the part pending).
    pub fn written(&self) -> u64 {
        self.next + (self.pending.len() / CHANNELS) as u64
    }

    /// Takes interleaved stereo samples and hands each datagram it
    /// completes to `send` (kept in the history first).
    pub fn push(&mut self, interleaved: &[f32], mut send: impl FnMut(&[u8])) {
        debug_assert!(interleaved.len().is_multiple_of(CHANNELS));
        let whole = self.frames * CHANNELS;
        for &x in interleaved {
            self.pending.push(wire::to_i16(x));
            if self.pending.len() == whole {
                let slot = self.seq as usize % self.history.len();
                let head = Audio {
                    stream: self.stream,
                    seq: self.seq,
                    first: self.next,
                    rate: self.rate,
                    frames: self.frames as u16,
                    resend: false,
                };
                let (kept, bytes) = &mut self.history[slot];
                wire::write_audio(bytes, &head, &self.pending);
                *kept = self.seq;
                send(bytes);
                SendStats::add(&self.stats.packets, 1);
                self.pending.clear();
                self.seq = self.seq.wrapping_add(1);
                self.next += self.frames as u64;
            }
        }
    }

    /// Answers a NACK of this stream: every packet of `ranges` still kept
    /// goes to `send` again, marked as a resend; the rest is counted
    /// unavailable. Returns the packets sent again.
    pub fn resend(
        &mut self,
        ranges: impl Iterator<Item = Range>,
        mut send: impl FnMut(&[u8]),
    ) -> u64 {
        let mut sent = 0;
        let len = self.history.len();
        for r in ranges {
            // A range past the history's length holds packets it cannot
            // have: counted at once, never walked (a forged NACK of 65535
            // must not hold the caller).
            let walked = usize::from(r.count).min(len);
            SendStats::add(
                &self.stats.unavailable,
                (usize::from(r.count) - walked) as u64,
            );
            for k in 0..walked as u32 {
                let seq = r.first.wrapping_add(k);
                // Only sequences already sent: a sequence the history
                // holds from a full turn ago is another packet.
                let age = self.seq.wrapping_sub(seq);
                let (kept, bytes) = &mut self.history[seq as usize % len];
                if *kept == seq && age != 0 && age as usize <= len {
                    wire::mark_resend(bytes, true);
                    send(bytes);
                    wire::mark_resend(bytes, false);
                    sent += 1;
                } else {
                    SendStats::add(&self.stats.unavailable, 1);
                }
            }
        }
        SendStats::add(&self.stats.resent, sent);
        sent
    }
}

/// A stream id for a sender's run: from the time and the process, never 0.
pub fn stream_id() -> u32 {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let x = t ^ (u64::from(std::process::id()) << 32) ^ dstack::clock::app_monotonic_ns() as u64;
    // A 64-bit mix (splitmix64's finalizer) folded to 32 bits.
    let mut z = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    ((z >> 32) as u32 ^ z as u32).max(1)
}

/// A far sender on a UDP socket (module doc).
#[derive(Debug)]
pub struct Sender {
    socket: UdpSocket,
    bridge: SocketAddr,
    packets: Packets,
    buf: Vec<u8>,
}

impl Sender {
    /// A sender bound to `bind` (port 0: any) sending to `bridge`, its
    /// audio at `rate`, as a new stream ([`stream_id`]).
    pub fn new(bind: SocketAddr, bridge: SocketAddr, rate: u32) -> io::Result<Sender> {
        Sender::with_frames(bind, bridge, rate, FRAMES)
    }

    /// [`Sender::new`] with datagrams of `frames` frames (1..=
    /// [`wire::MAX_FRAMES`]; the far mode's is [`FRAMES`]). The SNV trial
    /// sends Dante's shape with it (dstack #524: 32 frames at 96 kHz).
    pub fn with_frames(
        bind: SocketAddr,
        bridge: SocketAddr,
        rate: u32,
        frames: usize,
    ) -> io::Result<Sender> {
        let socket = UdpSocket::bind(bind)?;
        socket.set_nonblocking(true)?;
        // A bridge not yet listening must not end the NACK reads in a
        // connection reset (Windows).
        dstack::winsock::no_connreset(&socket)?;
        let packets = Packets::new(stream_id(), rate, frames);
        tracing::info!(
            bridge = %bridge,
            rate,
            stream = packets.stream(),
            frames,
            "far sender: sending to the bridge"
        );
        Ok(Sender {
            socket,
            bridge,
            packets,
            buf: vec![0; wire::MAX_DATAGRAM],
        })
    }

    /// The address it sends from.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// The counts.
    pub fn stats(&self) -> Arc<SendStats> {
        self.packets.stats()
    }

    /// The stream id.
    pub fn stream(&self) -> u32 {
        self.packets.stream()
    }

    /// Sends the interleaved stereo samples (whole datagrams; the rest
    /// waits for the next call), then answers the NACKs that came.
    pub fn send(&mut self, interleaved: &[f32]) {
        self.send_dropping(interleaved, || false);
    }

    /// [`Sender::send`], asking `drop` before each new datagram goes out: a
    /// datagram it drops is kept in the history (a NACK resends it) but not
    /// sent. A deterministic loss on the SNV trial's own stream (dstack
    /// #524); the far mode never drops.
    pub fn send_dropping(&mut self, interleaved: &[f32], mut drop: impl FnMut() -> bool) {
        let (socket, bridge, stats) = (&self.socket, self.bridge, self.packets.stats());
        self.packets.push(interleaved, |b| {
            if !drop() {
                send_to(socket, b, bridge, &stats);
            }
        });
        self.serve_nacks();
    }

    /// Reads the NACKs waiting (only the bridge's, only this stream's; at
    /// most [`MAX_NACK_READS`] datagrams) and sends again what they ask.
    pub fn serve_nacks(&mut self) {
        let stats = self.packets.stats();
        for _ in 0..MAX_NACK_READS {
            let (n, from) = match self.socket.recv_from(&mut self.buf) {
                Ok(r) => r,
                // Nothing waiting (would block), or a refused send's ICMP
                // that some OSes return as a read error: the next call
                // reads again.
                Err(_) => return,
            };
            if !from_bridge(from, self.bridge) {
                continue;
            }
            let Ok(Packet::Nack { stream, ranges }) = wire::parse(&self.buf[..n]) else {
                continue;
            };
            if stream != self.packets.stream() {
                continue;
            }
            SendStats::add(&stats.nacks, 1);
            let (socket, bridge) = (&self.socket, self.bridge);
            self.packets
                .resend(wire::ranges(ranges), |b| send_to(socket, b, bridge, &stats));
        }
    }
}

/// Whether a datagram from `from` is the bridge's (its address; the port
/// too unless the bridge's is 0).
pub fn from_bridge(from: SocketAddr, bridge: SocketAddr) -> bool {
    from.ip().to_canonical() == bridge.ip().to_canonical()
        && (bridge.port() == 0 || from.port() == bridge.port())
}

fn send_to(socket: &UdpSocket, bytes: &[u8], to: SocketAddr, stats: &SendStats) {
    if socket.send_to(bytes, to).is_err() {
        SendStats::add(&stats.send_errors, 1);
    }
}

#[cfg(test)]
mod tests;
