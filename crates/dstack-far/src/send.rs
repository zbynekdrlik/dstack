// SPDX-License-Identifier: MIT OR Apache-2.0

//! The far sender (dstack #543): cuts the audio into datagrams of
//! [`FRAMES`] frames, keeps the last of them ([`HISTORY_NS`] in
//! [`Packets::new`], [`FAR_HISTORY_NS`] in a far [`Sender`]) and sends again
//! what a NACK asks while it is kept.
//!
//! [`Packets`] is the pure part (no socket, no clock): what to send for the
//! audio given and for a NACK. [`Sender`] puts it on a UDP socket towards
//! one bridge and reads that bridge's NACKs between its sends.

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::rename::{PlanResult, RenameResult};
use crate::wire::{self, Audio, CHANNELS, Packet, Range};

/// The frames of one datagram: 5 ms at 48 kHz.
pub const FRAMES: usize = 240;
/// How long [`Packets::new`] keeps what it sent, for resends.
pub const HISTORY_NS: u64 = 1_000_000_000;
/// How long a far [`Sender`] keeps what it sent: past the default far
/// buffer, so the asks after a stall as long as the buffer still find their
/// packets (dstack #543).
pub const FAR_HISTORY_NS: u64 = 2_000_000_000;

const _: () = assert!(FAR_HISTORY_NS > crate::receive::BUFFER_NS);
/// The most datagrams one [`Sender::serve_nacks`] reads (a flood of them
/// never holds the caller's audio thread).
pub const MAX_NACK_READS: usize = 64;

const _: () = assert!(FRAMES <= wire::MAX_FRAMES);

/// The datagrams a sender keeps for `rate`: [`HISTORY_NS`] of packets of
/// `frames`, rounded up.
pub fn history_len(rate: u32, frames: usize) -> usize {
    history_len_for(rate, frames, HISTORY_NS)
}

/// The datagrams `ns` of packets of `frames` at `rate` are, rounded up.
pub fn history_len_for(rate: u32, frames: usize, ns: u64) -> usize {
    let per_s = u64::from(rate).div_ceil(frames as u64);
    (per_s * ns).div_ceil(1_000_000_000) as usize
}

/// The sender's counts.
#[derive(Debug, Default)]
pub struct SendStats {
    /// New datagrams ([`Packets::push`]), each counted once: also one its
    /// `send` keeps off the wire (the SNV trial's drop, dstack #524).
    pub packets: AtomicU64,
    /// Datagrams sent again on a NACK.
    pub resent: AtomicU64,
    /// Packets a NACK asked that the history no longer (or never) held.
    pub unavailable: AtomicU64,
    /// NACKs read from the bridge.
    pub nacks: AtomicU64,
    /// Sends that failed.
    pub send_errors: AtomicU64,
    /// The Dante name the bridge last sent ([`wire::KIND_NAME`], dstack
    /// #543).
    name: Mutex<Option<String>>,
    /// The bridge's last answers to a rename plan and a rename
    /// ([`wire::KIND_PLANNED`], [`wire::KIND_RENAMED`], dstack #543).
    planned: Mutex<Option<PlanResult>>,
    renamed: Mutex<Option<RenameResult>>,
}

/// `m`'s value, a poisoned lock's too.
fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl SendStats {
    fn add(c: &AtomicU64, n: u64) {
        c.fetch_add(n, Ordering::Relaxed);
    }

    /// The Dante name the bridge gave this sender's stream, once it sent
    /// one (an older bridge never does).
    pub fn dante_name(&self) -> Option<String> {
        self.name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The bridge sent `name`.
    fn named(&self, name: &str) {
        let mut held = self
            .name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if held.as_deref() != Some(name) {
            *held = Some(name.to_string());
        }
    }

    /// The bridge's last answer to a rename plan (of any id: the asker
    /// matches its own, [`crate::rename::Asking`]); `None` before the first.
    pub fn plan_result(&self) -> Option<PlanResult> {
        held(&self.planned).clone()
    }

    /// The bridge's last answer to a rename, as [`SendStats::plan_result`].
    pub fn rename_result(&self) -> Option<RenameResult> {
        held(&self.renamed).clone()
    }

    /// Forgets the bridge's last answers (a new request starts: an answer
    /// to an earlier one must not be read as its).
    pub fn forget_rename(&self) {
        *held(&self.planned) = None;
        *held(&self.renamed) = None;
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
    /// A stream `stream` at `rate`, datagrams of `frames` frames, keeping
    /// [`HISTORY_NS`] of them.
    pub fn new(stream: u32, rate: u32, frames: usize) -> Packets {
        Packets::with_history(stream, rate, frames, HISTORY_NS)
    }

    /// As [`Packets::new`], keeping `history_ns` of them.
    pub fn with_history(stream: u32, rate: u32, frames: usize, history_ns: u64) -> Packets {
        assert!(
            (1..=wire::MAX_FRAMES).contains(&frames),
            "frames 1..={}",
            wire::MAX_FRAMES
        );
        let len = history_len_for(rate, frames, history_ns);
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

    /// Leaves out the next `datagrams` datagrams (dstack #524, the trial's
    /// sender after a stall): their sequences and frames pass with nothing
    /// made, sent, kept or counted, so a NACK of one is unavailable. Only
    /// between whole datagrams (nothing pending).
    pub fn skip(&mut self, datagrams: u64) {
        assert!(self.pending.is_empty(), "skip only between whole datagrams");
        self.seq = self.seq.wrapping_add(datagrams as u32);
        self.next += datagrams * self.frames as u64;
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

/// Ids made in this process so far: each call's own, so two calls never
/// mix the same input.
static MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A stream id for a sender's run: from the time, the process and the
/// process's own count, never 0.
pub fn stream_id() -> u32 {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    stream_id_counted(
        t,
        std::process::id(),
        dstack::clock::app_monotonic_ns() as u64,
        MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    )
}

/// [`stream_id_counted`] at the count 0.
pub fn stream_id_of(t: u64, pid: u32, mono: u64) -> u32 {
    stream_id_counted(t, pid, mono, 0)
}

/// [`stream_id`] of the wall time `t` (ns), the process `pid`, the
/// monotonic time `mono` (ns) and the process's count `n`. The times are
/// ADDED, never XOR-ed: both of Windows' clocks step in 100 ns, and a
/// step both made cancelled in a XOR when their low bits agreed (two ids
/// 1 ms apart were one, windows-2025 CI run 48410361445). The count, by an
/// odd constant, keeps two calls of one process apart even when the clocks
/// read the same.
pub fn stream_id_counted(t: u64, pid: u32, mono: u64, n: u64) -> u32 {
    let x = t
        .wrapping_add(mono.rotate_left(29))
        .wrapping_add(n.wrapping_mul(0x9e37_79b9_7f4a_7c15))
        ^ (u64::from(pid) << 32);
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
        let socket = UdpSocket::bind(bind)?;
        socket.set_nonblocking(true)?;
        // A bridge not yet listening must not end the NACK reads in a
        // connection reset (Windows).
        dstack::winsock::no_connreset(&socket)?;
        let packets = Packets::with_history(stream_id(), rate, FRAMES, FAR_HISTORY_NS);
        tracing::info!(
            bridge = %bridge,
            rate,
            stream = packets.stream(),
            frames = FRAMES,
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
        let (socket, bridge, stats) = (&self.socket, self.bridge, self.packets.stats());
        self.packets
            .push(interleaved, |b| send_to(socket, b, bridge, &stats));
        self.serve_nacks();
    }

    /// Asks the bridge what renaming its Dante device `name` would do
    /// (request `id`, a PLAN; dstack #543): sent once, the asker sends it
    /// again until the answer comes ([`crate::rename::Asking`]); the answer
    /// is kept in [`SendStats::plan_result`] as NACKs are read.
    pub fn plan(&mut self, id: u32, name: &str) {
        let mut out = Vec::with_capacity(wire::ASK_HEAD + wire::MAX_NAME);
        wire::write_plan(&mut out, id, name);
        send_to(&self.socket, &out, self.bridge, &self.packets.stats);
    }

    /// Asks the bridge to rename its Dante device `name`, re-routing the
    /// receivers its plan `id` returned when `reroute` (a RENAME), as
    /// [`Sender::plan`]; the answer is kept in [`SendStats::rename_result`].
    pub fn rename(&mut self, id: u32, name: &str, reroute: bool) {
        let mut out = Vec::with_capacity(wire::ASK_HEAD + wire::MAX_NAME);
        wire::write_rename(&mut out, id, name, reroute);
        send_to(&self.socket, &out, self.bridge, &self.packets.stats);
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
            let (socket, bridge) = (&self.socket, self.bridge);
            answer(&mut self.packets, &self.buf[..n], from, bridge, |b| {
                send_to(socket, b, bridge, &stats)
            });
        }
    }
}

/// Answers one datagram a sender read from `from`: a NACK of `packets`'
/// stream from `bridge` ([`from_bridge`]) is counted in
/// [`SendStats::nacks`] and what it asks goes to `send` again
/// ([`Packets::resend`]); the bridge's NAME is kept
/// ([`SendStats::dante_name`], dstack #543), and its answers to a rename
/// plan and a rename ([`SendStats::plan_result`],
/// [`SendStats::rename_result`]); anything else is ignored.
/// Returns whether it was such a NACK. [`Sender::serve_nacks`] calls it for each datagram it
/// reads; the SNV trial's sender from its own NACK reader thread (dstack
/// #524).
pub fn answer(
    packets: &mut Packets,
    datagram: &[u8],
    from: SocketAddr,
    bridge: SocketAddr,
    send: impl FnMut(&[u8]),
) -> bool {
    if !from_bridge(from, bridge) {
        return false;
    }
    let (stream, ranges) = match wire::parse(datagram) {
        Ok(Packet::Nack { stream, ranges }) => (stream, ranges),
        Ok(Packet::Name(name)) => {
            packets.stats.named(name);
            return false;
        }
        Ok(Packet::Planned(a)) => {
            *held(&packets.stats.planned) = Some(PlanResult {
                id: a.id,
                ok: a.ok,
                name: a.name.to_string(),
                receivers: a.names.to_vec(),
                reason: a.reason.map(str::to_string),
            });
            return false;
        }
        Ok(Packet::Renamed(a)) => {
            *held(&packets.stats.renamed) = Some(RenameResult {
                id: a.id,
                ok: a.ok,
                name: a.name.to_string(),
                rerouted: a.names.to_vec(),
                reason: a.reason.map(str::to_string),
            });
            return false;
        }
        _ => return false,
    };
    if stream != packets.stream() {
        return false;
    }
    SendStats::add(&packets.stats.nacks, 1);
    packets.resend(wire::ranges(ranges), send);
    true
}

/// Whether a datagram from `from` is the bridge's (its address; the port
/// too unless the bridge's is 0).
pub fn from_bridge(from: SocketAddr, bridge: SocketAddr) -> bool {
    from.ip().to_canonical() == bridge.ip().to_canonical()
        && (bridge.port() == 0 || from.port() == bridge.port())
}

/// Sends `bytes` to `to`, a failure counted in [`SendStats::send_errors`].
pub(crate) fn send_to(socket: &UdpSocket, bytes: &[u8], to: SocketAddr, stats: &SendStats) {
    if socket.send_to(bytes, to).is_err() {
        SendStats::add(&stats.send_errors, 1);
    }
}

#[cfg(test)]
mod tests;
