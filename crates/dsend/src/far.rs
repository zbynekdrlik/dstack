// SPDX-License-Identifier: MIT OR Apache-2.0

//! dsend's far mode (dstack #543): a PC with no wired Dante leg (a
//! notebook on Wi-Fi) sends its captured output over routed IP to a far
//! bridge (`dstack_far::bridge`, hosted by dcontroller), which plays it
//! into a Dante device of its own. `--bridge <host:port>` starts it; dsend
//! then makes no Dante device.
//!
//! - The capture is the same as a Dante run's: the loopback callback
//!   writes its FIFO ([`crate::capture::push_interleaved`]).
//! - A far thread ([`Far`], `far/run.rs`) wakes every [`WAKE`], pops what
//!   the FIFO holds ([`next_pop`]), takes channels 1 and 2 ([`pack`]: a
//!   mono output on both, a 5.1 output's front pair) and hands them to
//!   [`dstack_far::send::Sender::send`], then answers the bridge's NACKs.
//!   No converter and no player on this path: the stream goes at the
//!   capture's own rate, and the bridge's app-clock bridge follows the
//!   sender's clock into Dante.
//! - Another capture (an output chosen in dtray, a reopen after a stall)
//!   is handed to the thread ([`Far::feed`]) and starts a new stream (a
//!   new `Sender`, a new stream id), which the bridge counts and buffers
//!   again. The counts ([`Counts`]) add up over the streams.
//! - The UDP socket binds the default route's address (`--ip` or
//!   `--iface` name another), so it works with no Dante leg.
//! - The status ([`status_json`], [`line`](fn@line)) goes once a second to
//!   `<state file>.far.json` ([`status_path`], [`write_status`]: written,
//!   then renamed over), which dtray reads, and into the log every 10 s.
//!   A clean stop removes the file, so a file left behind is a dsend that
//!   died (dtray shows it as stopped once it is 5 s old).
//!
//! The thread loop is glue (`far/run.rs`, out of the mutation gate,
//! proven by `tests/far_path.rs`); every decision it makes is a function
//! here, each unit-tested.

use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use dstack_endpoint::map;
use dstack_endpoint::status::status_name;
use dstack_far::send::{FRAMES, SendStats};
use dstack_far::wire::CHANNELS;

mod run;
pub use run::{Far, Feed, Reading, resolve};

/// The far thread's wake: one datagram of [`FRAMES`] frames at 48 kHz.
pub const WAKE: Duration = Duration::from_millis(5);
const _: () = assert!(FRAMES as u64 * 1_000_000_000 / 48_000 == 5_000_000);
/// The most frames one pop takes (the thread's block buffer); what the
/// FIFO holds past it goes in the next pops of the same wake.
pub const CHUNK: usize = 2 * FRAMES;
/// The status file's extension after the state file's stem.
pub const STATUS_EXTENSION: &str = "far.json";
/// The status file's format, `version` in it.
pub const STATUS_VERSION: u64 = 1;

/// The frames the far thread pops next while the FIFO holds `held`: all
/// of them, at most [`CHUNK`] at once (0: nothing to pop).
pub fn next_pop(held: usize) -> usize {
    held.min(CHUNK)
}

/// The first IPv4 address of `found` (a looked-up `--bridge`): the stream
/// is sent from an IPv4 address, so an IPv6 one cannot be reached.
pub fn first_v4(found: impl IntoIterator<Item = SocketAddr>) -> Option<SocketAddr> {
    found.into_iter().find(SocketAddr::is_ipv4)
}

/// Appends a channel-major `block` of `channels` channels and `frames`
/// frames to `out` as interleaved stereo: channels 1 and 2, a mono block
/// on both ([`dstack_endpoint::map::source`] onto 2 outputs).
pub fn pack(block: &[f64], channels: usize, frames: usize, out: &mut Vec<f32>) {
    let sources: [map::Source; CHANNELS] =
        std::array::from_fn(|c| map::source(c, CHANNELS, channels));
    for f in 0..frames {
        for s in sources {
            out.push(map::sample(s, block, frames, f) as f32);
        }
    }
}

/// The sender's counts at one reading ([`SendStats`]), added up over the
/// streams of a run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Datagrams sent the first time.
    pub packets: u64,
    /// Datagrams sent again on a NACK.
    pub resent: u64,
    /// Packets a NACK asked that the history no longer held.
    pub unavailable: u64,
    /// NACKs read from the bridge.
    pub nacks: u64,
    /// Sends that failed.
    pub send_errors: u64,
}

impl Counts {
    /// `s`'s counts now.
    pub fn of(s: &SendStats) -> Counts {
        let r = |c: &AtomicU64| c.load(Ordering::Relaxed);
        Counts {
            packets: r(&s.packets),
            resent: r(&s.resent),
            unavailable: r(&s.unavailable),
            nacks: r(&s.nacks),
            send_errors: r(&s.send_errors),
        }
    }

    /// Both added (a stream's counts onto the run's before it).
    pub fn plus(self, o: Counts) -> Counts {
        Counts {
            packets: self.packets + o.packets,
            resent: self.resent + o.resent,
            unavailable: self.unavailable + o.unavailable,
            nacks: self.nacks + o.nacks,
            send_errors: self.send_errors + o.send_errors,
        }
    }

    /// How much each count grew since `before` (0 for one that went down).
    pub fn since(self, before: Counts) -> Counts {
        Counts {
            packets: self.packets.saturating_sub(before.packets),
            resent: self.resent.saturating_sub(before.resent),
            unavailable: self.unavailable.saturating_sub(before.unavailable),
            nacks: self.nacks.saturating_sub(before.nacks),
            send_errors: self.send_errors.saturating_sub(before.send_errors),
        }
    }
}

/// What the far status shows.
#[derive(Debug, Clone, Copy)]
pub struct FarView<'a> {
    /// The run's name (`--name`, else `<host>-dsend`).
    pub name: &'a str,
    /// `--bridge` as given, and the address it was found at.
    pub bridge: &'a str,
    pub to: Option<SocketAddr>,
    /// The address the stream is sent from.
    pub from: Option<SocketAddr>,
    /// The captured output's name and rate, Hz.
    pub output: &'a str,
    pub in_rate: u32,
    /// The capture handed over frames in the last second.
    pub capturing: bool,
    /// The stream id now, and how many streams the run started.
    pub stream: u32,
    pub streams: u64,
    /// The counts over the run, and how much they grew in the last second.
    pub counts: Counts,
    pub grew: Counts,
    /// Captured frames the FIFO dropped (the far thread did not pop them
    /// in time), over the current capture.
    pub overflows: u64,
    /// When this status was made, unix ms (dtray judges its age).
    pub unix_ms: u64,
}

/// The status's `state`: `warn` while the capture stopped, or when a send
/// failed or a NACK asked a packet no longer kept in the last second;
/// else `ok`.
pub fn state(v: &FarView<'_>) -> &'static str {
    if !v.capturing || v.grew.send_errors > 0 || v.grew.unavailable > 0 {
        "warn"
    } else {
        "ok"
    }
}

/// dtray's line: `<output> (48000 Hz) to <bridge>: capturing, resent 3,
/// unavailable 0, send errors 0`.
pub fn short_line(v: &FarView<'_>) -> String {
    let capture = if v.capturing {
        "capturing"
    } else {
        "no capture"
    };
    format!(
        "{} ({} Hz) to {}: {capture}, resent {}, unavailable {}, send errors {}",
        status_name(v.output),
        v.in_rate,
        v.bridge,
        v.counts.resent,
        v.counts.unavailable,
        v.counts.send_errors
    )
}

/// The log's line every 10 s: [`short_line`], the stream and every count.
pub fn line(v: &FarView<'_>) -> String {
    let c = &v.counts;
    format!(
        "{}; stream {:08x} (of {}), packets {}, nacks {}, capture overflows {}",
        short_line(v),
        v.stream,
        v.streams,
        c.packets,
        c.nacks,
        v.overflows
    )
}

/// The status as one JSON object (the file dtray reads): `version`,
/// `name`, `bridge`, `to`, `from`, `output`, `in_rate`, `capturing`,
/// `state` ([`state`]), `line` ([`short_line`]), `stream`, `streams`, the
/// counts, `overflows` and `unix_ms`.
pub fn status_json(v: &FarView<'_>) -> String {
    let c = &v.counts;
    let addr = |a: Option<SocketAddr>| a.map(|a| a.to_string());
    serde_json::json!({
        "version": STATUS_VERSION,
        "name": v.name,
        "bridge": v.bridge,
        "to": addr(v.to),
        "from": addr(v.from),
        "output": status_name(v.output),
        "in_rate": v.in_rate,
        "capturing": v.capturing,
        "state": state(v),
        "line": short_line(v),
        "stream": v.stream,
        "streams": v.streams,
        "packets": c.packets,
        "resent": c.resent,
        "unavailable": c.unavailable,
        "nacks": c.nacks,
        "send_errors": c.send_errors,
        "overflows": v.overflows,
        "unix_ms": v.unix_ms,
    })
    .to_string()
}

/// The status file of the run whose state file is `state`:
/// `<state file's stem>.far.json` beside it.
pub fn status_path(state: &Path) -> PathBuf {
    state.with_extension(STATUS_EXTENSION)
}

/// Writes `text` to `path` whole: into `<path>.tmp`, then renamed over
/// `path`, so a reader never sees half a file.
pub fn write_status(path: &Path, text: &str) -> io::Result<()> {
    let tmp = path.with_extension(format!("{STATUS_EXTENSION}.tmp"));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

/// Removes the status file at `path` (a clean stop, a run that is no far
/// sender); no file is no error.
pub fn remove_status(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Unix ms now (the status's time).
pub fn unix_ms_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests;
