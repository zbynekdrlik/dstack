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
//! - Another capture (a reopen after a stall, a changed output format) is
//!   handed to the thread ([`Far::feed`]) and starts a new stream (a new
//!   `Sender`, a new stream id), which the bridge counts and buffers
//!   again. The counts ([`Counts`]) add up over the streams. A far dsend
//!   has no Dante device for dtray's picker to reach: its status lists the
//!   outputs, and dtray writes a pick to `<state stem>.far.pick`
//!   ([`pick_path`]), which the session takes at its next wake
//!   ([`take_pick`], [`pick_of`]) and captures and saves as a Dante run's
//!   choice (dstack #543).
//! - dtray's requests to rename the bridge's Dante device (a plan, then
//!   the rename with or without re-routing the planned receivers) go the
//!   same way, through `<state stem>.far.rename` ([`rename_path`]); every
//!   decision is [`Renamer`]'s, the status's `rename_plan` and `rename`
//!   show where they stand (dstack #543, dcontroller#217).
//! - The UDP socket binds the address the PC sends to the bridge from
//!   ([`route_for`], #543; `--ip` or `--iface` name another), so it works
//!   with no Dante leg and over a VPN the bridge is reached through. The
//!   session checks the address every second; once it is gone (another
//!   Wi-Fi, a new lease) the thread binds the new route's
//!   ([`Far::rebind`], [`rebind_to`]), a new stream too. A route that
//!   moves while the address is still held only warns ([`route_moved`]).
//!   A change the thread cannot make yet (the socket refused) waits and is
//!   tried at every wake, warned once ([`Next`]).
//! - The status ([`status_json`], [`line`](fn@line)) goes once a second to
//!   `<state file>.far.json` ([`status_path`], [`write_status`]: written,
//!   then renamed over), which dtray reads, and into the log every 10 s.
//!   A clean stop (Ctrl+C) removes the file; a run that ends on an error,
//!   or a dsend killed, leaves it, and dtray shows it as stopped (red) once
//!   it is 5 s old, until dsend runs again with that state file.
//!
//! The thread loop is glue (`far/run.rs`, out of the mutation gate,
//! proven by `tests/it/far_path.rs`); every decision it makes is a function
//! here, each unit-tested.

use std::ffi::OsString;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use dstack::daemon::{IfAddr, Place};
use dstack_endpoint::map;
use dstack_endpoint::status::status_name;
use dstack_far::send::{FRAMES, SendStats};
use dstack_far::wire::CHANNELS;

mod rename;
mod run;
pub use rename::{
    Follow, REFUSED, RENAME_EXTENSION, REPLACED, Renamer, Request, StepShown, StepState, Took,
    name_refusal, rename_path, request_of,
};
pub use run::{Far, Feed, Reading, resolve};

/// The far thread's wake: one datagram of [`FRAMES`] frames at 48 kHz.
pub const WAKE: Duration = Duration::from_millis(5);
const _: () = assert!(FRAMES as u64 * 1_000_000_000 / 48_000 == 5_000_000);
/// The most frames one pop takes (the thread's block buffer); what the
/// FIFO holds past it goes in the next pops of the same wake.
pub const CHUNK: usize = 2 * FRAMES;
/// The status file's extension after the state file's stem.
pub const STATUS_EXTENSION: &str = "far.json";
/// A pick file's extension: dtray's output choice for a far dsend,
/// `<state file's stem>.far.pick` beside the status (dstack #543).
pub const PICK_EXTENSION: &str = "far.pick";
/// The status file's format, `version` in it.
pub const STATUS_VERSION: u64 = 1;

/// The frames the far thread pops next while the FIFO holds `held`: all
/// of them, at most [`CHUNK`] at once (0: nothing to pop).
pub fn next_pop(held: usize) -> usize {
    held.min(CHUNK)
}

/// The address the stream should move to, if any: none while the address
/// it is sent from (`current`) is still `held` by an interface of the PC
/// (a second network coming up beside it, a VPN, never moves a working
/// stream); else the place's address `found` by the session's lookup,
/// when there is one and it is another (`None`: no change, the sends fail
/// and are counted).
pub fn rebind_to(current: IpAddr, held: bool, found: Option<Ipv4Addr>) -> Option<IpAddr> {
    if held {
        return None;
    }
    let found = IpAddr::V4(found?);
    (found != current).then_some(found)
}

/// Whether `from`, the address the stream is sent from, is still one of
/// the PC's `addrs` (an address still listed on a link that is down counts
/// as held: the PC's list carries no link state).
pub fn held(from: IpAddr, addrs: &[Ipv4Addr]) -> bool {
    addrs.iter().any(|&a| IpAddr::V4(a) == from)
}

/// The PC's addresses a far stream to `bridge` may be sent from
/// (dstack #543, 9.12.2026): a link-local address (169.254.0.0/16, what
/// Windows gives an adapter whose DHCP or VPN has not given its address
/// yet: Tailscale's adapter before it is up) never reaches a bridge that
/// is not link-local, so it is left out, and a start waits on until the
/// interface has its real address. A link-local bridge keeps them.
pub fn sendable(mut addrs: Vec<IfAddr>, bridge: SocketAddr) -> Vec<IfAddr> {
    addrs.retain(|a| sends_from(a.ip, bridge));
    addrs
}

/// Whether a far stream to `bridge` may be sent from `ip` (#543): any
/// address but a link-local one to a bridge that is not link-local.
pub fn sends_from(ip: Ipv4Addr, bridge: SocketAddr) -> bool {
    let bridge_link_local = match bridge.ip() {
        IpAddr::V4(b) => b.is_link_local(),
        IpAddr::V6(_) => false,
    };
    bridge_link_local || !ip.is_link_local()
}

/// The route to the bridge's source address ([`route_for`]'s answer) as
/// an address to send from: `None` (no route yet) for one [`sends_from`]
/// refuses, so a start waits on and a wake does not move there (#543).
pub fn route_source(route: Option<Ipv4Addr>, bridge: SocketAddr) -> Option<Ipv4Addr> {
    route.filter(|&ip| sends_from(ip, bridge))
}

/// A start's refusal of `--ip` naming a link-local address for a bridge
/// it cannot reach (#543): that address never becomes another, so a wait
/// for it would never end. `--iface` is waited for (its real address
/// comes when the DHCP or VPN is up).
pub fn refuse_place(place: &Place, bridge: SocketAddr) -> Result<(), String> {
    match place {
        Place::Ip(ip) if !sends_from(*ip, bridge) => Err(
            "--ip names a link-local address (169.254.0.0/16), which cannot reach the far bridge: \
             name the address the PC reaches the bridge from, or the interface with --iface"
                .to_string(),
        ),
        _ => Ok(()),
    }
}

/// What a wake says when the place's interface holds only a link-local
/// address (`all`: every address of the PC, `sendable`: [`sendable`]'s
/// of them): the stream stays where it is until the interface has its
/// real address (#543). `None` otherwise.
pub fn link_local_only(place: &Place, all: &[IfAddr], sendable: &[IfAddr]) -> Option<String> {
    let Place::Iface(name) = place else {
        return None;
    };
    let mine = |addrs: &[IfAddr]| addrs.iter().any(|a| &a.name == name);
    (mine(all) && !mine(sendable)).then(|| {
        "the interface the far stream is sent from holds only a link-local address, which cannot reach the bridge: the stream moves once it has its real address".to_string()
    })
}

/// The move the session asks of the far thread now: `to`
/// ([`rebind_to`]'s answer) unless it is the move already asked
/// (`requested`), which the thread is still trying; a move the thread made
/// (`from` is it) is no longer pending. `requested` follows.
pub fn request(requested: &mut Option<IpAddr>, from: IpAddr, to: Option<IpAddr>) -> Option<IpAddr> {
    if *requested == Some(from) {
        *requested = None;
    }
    let to = to?;
    if *requested == Some(to) {
        return None;
    }
    *requested = Some(to);
    Some(to)
}

/// The status's last second: the counts at the last status and how much
/// they grew in the second before it. The 10 s log line reads the same
/// [`Second::grew`] the status was written with, never a recount (which,
/// right after the status, reads 0).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Second {
    last: Counts,
    grew: Counts,
}

impl Second {
    /// A status at the counts `now`: how much they grew since the last.
    pub fn tick(&mut self, now: Counts) -> Counts {
        self.grew = now.since(self.last);
        self.last = now;
        self.grew
    }

    /// The last status's growth.
    pub fn grew(&self) -> Counts {
        self.grew
    }
}

/// Whether the error `now` (`None`: none) is logged: only when it is not
/// the one logged last (`last`), which it becomes; no error clears it, so
/// the same error after a success is logged again.
pub fn warn_new(last: &mut Option<String>, now: Option<&str>) -> bool {
    if last.as_deref() == now {
        return false;
    }
    *last = now.map(str::to_string);
    now.is_some()
}

/// The changes waiting for the far thread's next stream: the newest
/// capture handed over, the newest address to send from, and whether a
/// refused try was warned (once until one is made).
#[derive(Debug)]
pub struct Next<F> {
    feed: Option<F>,
    bind: Option<IpAddr>,
    warned: bool,
}

impl<F> Default for Next<F> {
    fn default() -> Self {
        Next {
            feed: None,
            bind: None,
            warned: false,
        }
    }
}

impl<F> Next<F> {
    /// A capture handed over: the newest wins.
    pub fn feed(&mut self, f: F) {
        self.feed = Some(f);
    }

    /// An address to send from: the newest wins.
    pub fn bind(&mut self, ip: IpAddr) {
        self.bind = Some(ip);
    }

    /// Whether a new stream is due.
    pub fn due(&self) -> bool {
        self.feed.is_some() || self.bind.is_some()
    }

    /// The capture and the address waiting (`None`: the current one stays).
    pub fn waiting(&self) -> (Option<&F>, Option<IpAddr>) {
        (self.feed.as_ref(), self.bind)
    }

    /// The new stream was made of what waits: takes it.
    pub fn made(&mut self) -> (Option<F>, Option<IpAddr>) {
        self.warned = false;
        (self.feed.take(), self.bind.take())
    }

    /// The new stream was refused: what waits stays for the next try;
    /// true for the first refusal since the last stream made (warn it).
    pub fn refused(&mut self) -> bool {
        !std::mem::replace(&mut self.warned, true)
    }
}

/// The address the far stream to `bridge` goes from when no `--ip` or
/// `--iface` names one: the source the OS picks for the bridge's address
/// (`None` while there is no route to it), never the default route's
/// (#543: a bridge reached over a VPN refuses the default route's
/// address).
pub fn route_for(bridge: SocketAddr) -> Result<Option<Ipv4Addr>, String> {
    dstack::host::route_to(bridge)
}

/// What a far start waiting for its `--ip` or `--iface` logs (#543: no
/// Dante device here, so never "the device's address").
pub fn place_words(place: &Place) -> &'static str {
    match place {
        Place::Ip(_) => "the address the far stream is sent from",
        Place::Iface(_) => "the interface the far stream is sent from",
    }
}

/// What the session says when the route to the bridge leaves from
/// another address (`route`) than the one the stream is sent from
/// (`from`), which the PC still holds: the stream stays on `from`
/// ([`rebind_to`]), and the line names both (logged once until it
/// changes, [`warn_new`]). `None` while they agree or there is no route.
pub fn route_moved(from: IpAddr, route: Option<Ipv4Addr>) -> Option<String> {
    let route = IpAddr::V4(route?);
    (route != from).then(|| {
        format!(
            "the route to the bridge now leaves from {route}; the far stream stays on {from} while the PC holds it (restart dsend to move it)"
        )
    })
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
    /// What the start still waits for (the network, the bridge's name),
    /// before anything is captured or sent.
    pub waiting: Option<&'a str>,
    /// Captured frames the FIFO dropped (the far thread did not pop them
    /// in time), over the current capture.
    pub overflows: u64,
    /// When this status was made, unix ms (dtray judges its age).
    pub unix_ms: u64,
    /// The Dante name the bridge gives this sender, once it sent one
    /// ([`Far::dante_name`], dstack #543).
    pub dante_name: Option<&'a str>,
    /// The outputs dtray's picker offers, and the one captured (dstack
    /// #543; none while the start waits).
    pub outputs: &'a [String],
    pub current: Option<usize>,
    /// The captured output's volume last read (dstack #565,
    /// [`crate::volume::Gain::heard`]); none while the start waits.
    pub volume: Option<crate::volume::Heard>,
    /// dtray's last rename plan and rename, and where they stand (dstack
    /// #543; none before the first).
    pub rename_plan: Option<&'a StepShown>,
    pub rename: Option<&'a StepShown>,
}

/// The status's `state`: `warn` while the start waits or the capture
/// stopped, or when in the
/// last second nothing was sent (a new stream refused: the thread still
/// on a capture that stopped), a send failed or a NACK asked a packet no
/// longer kept; else `ok`.
pub fn state(v: &FarView<'_>) -> &'static str {
    if v.waiting.is_some()
        || !v.capturing
        || v.grew.packets == 0
        || v.grew.send_errors > 0
        || v.grew.unavailable > 0
    {
        "warn"
    } else {
        "ok"
    }
}

/// dtray's line: `<output> (48000 Hz) to <bridge>: capturing, resent 3,
/// unavailable 0, send errors 0` (`no capture` while the capture stopped,
/// `capturing, nothing sent` when no datagram went in the last second;
/// `waiting for <what>` while the start waits).
pub fn short_line(v: &FarView<'_>) -> String {
    if let Some(what) = v.waiting {
        return format!("waiting for {what}");
    }
    let capture = match (v.capturing, v.grew.packets) {
        (false, _) => "no capture",
        (true, 0) => "capturing, nothing sent",
        (true, _) => "capturing",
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
/// counts, `overflows`, `unix_ms`, `dante_name` (the bridge's name for
/// this sender, null before it sent one, dstack #543), and `picker`
/// (dtray's Output picker, the shape of an app status's part: `outputs`
/// by the names a status shows, `output` the index of the one captured,
/// null while the start waits; `output` beside it stays the captured
/// output's name), `volume` (the captured output's level in dB and
/// mute, [`crate::volume::status`], dstack #565; null before a read),
/// `rename_plan` and `rename` (dtray's last rename plan and rename and
/// where they stand, [`StepShown::plan_json`],
/// [`StepShown::rename_json`]; null before the first, dstack #543).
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
        "dante_name": v.dante_name,
        "volume": crate::volume::status(v.volume),
        "picker": {
            "outputs": v.outputs.iter().map(|o| status_name(o)).collect::<Vec<_>>(),
            "output": v.current,
        },
        "rename_plan": v.rename_plan.map(StepShown::plan_json),
        "rename": v.rename.map(StepShown::rename_json),
    })
    .to_string()
}

/// The status file of the run whose state file is `state`:
/// `<state file's stem>.far.json` beside it.
pub fn status_path(state: &Path) -> PathBuf {
    state.with_extension(STATUS_EXTENSION)
}

/// The pick file of the run whose state file is `state` (dtray writes it,
/// dsend takes it at its next wake: dstack #543).
pub fn pick_path(state: &Path) -> PathBuf {
    state.with_extension(PICK_EXTENSION)
}

/// The pick at `path`, read and removed (`None` when there is none).
pub fn take_pick(path: &Path) -> io::Result<Option<String>> {
    // Renamed first, then read: a pick dtray writes meanwhile lands as a
    // new file for the next take, never removed unread.
    let taking = taking_path(path);
    match std::fs::rename(path, &taking) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(()) => {}
    }
    let words = std::fs::read_to_string(&taking);
    // A file left here is renamed over by the next take: no error of its
    // own (the pick read is applied either way).
    let _ = std::fs::remove_file(&taking);
    words.map(Some)
}

/// Where [`take_pick`] moves a pick before it reads it: `<path>.taking`.
pub fn taking_path(path: &Path) -> PathBuf {
    let mut name = OsString::from(path.as_os_str());
    name.push(".taking");
    PathBuf::from(name)
}

/// The bridge's Dante name `heard` against the one the status shows
/// (`shown`): when it is a new one it becomes `shown`, and the one it
/// replaced comes back (`Some(None)` for the first) for the log; `None`
/// when nothing new was heard (dstack #543).
pub fn name_heard(shown: &mut Option<String>, heard: Option<String>) -> Option<Option<String>> {
    if heard.is_none() || heard == *shown {
        return None;
    }
    Some(std::mem::replace(shown, heard))
}

/// The output dtray's pick `words` (`output <n> <name>`, the app
/// command's words) asks of `outputs`, `None` when it is `current`
/// already; an error for words that are no pick or name an output the
/// list no longer has there.
pub fn pick_of(words: &str, outputs: &[String], current: usize) -> Result<Option<usize>, String> {
    let n = crate::status::parse_command(words, outputs)?;
    Ok((n != current).then_some(n))
}

/// The file a status is written to before it is renamed over `path`:
/// `<path>.tmp`.
pub fn tmp_path(path: &Path) -> PathBuf {
    let mut name = OsString::from(path.as_os_str());
    name.push(".tmp");
    PathBuf::from(name)
}

/// Writes `text` to `path` whole: into [`tmp_path`], then renamed over
/// `path`, so a reader never sees half a file.
pub fn write_status(path: &Path, text: &str) -> io::Result<()> {
    let tmp = tmp_path(path);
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
