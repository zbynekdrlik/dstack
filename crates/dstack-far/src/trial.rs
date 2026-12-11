// SPDX-License-Identifier: MIT OR Apache-2.0

//! The SNV trial of resend on request (dstack #524): the far transport's
//! resend (A) run at Dante's shape between two hosts, to measure what a
//! resend recovers before a fixed deadline on a real NIC.
//!
//! It reuses the far transport as it is: [`crate::send::Packets`] (the
//! sender's history) and [`crate::send::answer`] (its NACK answers) on the
//! sending host, [`FarBuffer`] (its NACK timing and counters) on the
//! receiving one. Only the shape differs from
//! the far mode: [`RATE`] 96 kHz, [`FRAMES`] 32 frames a datagram
//! ([`PACKETS_PER_S`] 3000 a second, Dante's), stereo 16-bit, unicast.
//!
//! - **The deadline** D is the receive buffer ([`Settings::buffer_ns`],
//!   `--buffer-ms`): the reserve the owner would approve. The first ask
//!   comes [`GRACE_PARTS`]ths of D after a gap is seen, the asks repeat
//!   every [`RETRY_PARTS`]th of D (at least [`MIN_RETRY_NS`]), unless set.
//! - **A deterministic loss** ([`Dropper`], `--drop-every N`): every Nth
//!   new datagram of the trial's own stream is kept in the history and not
//!   sent, so the receiver must ask for it. The last one is always sent
//!   (a drop after it would never be seen).
//! - **The request-to-reply time** ([`Replies`]): from a sequence's FIRST
//!   ask to its resend's arrival (recovered or too late), so it holds the
//!   network both ways, the sender's answer and every ask a lost resend
//!   cost; a late ORIGINAL is no reply. Each second's times are exact (at
//!   most [`MAX_SECOND_REPLIES`]); the run's are in 1 us steps up to
//!   [`HISTOGRAM_US`] ([`Histogram`]).
//! - **The totals end with the stream** ([`Trial::after_end`]): the frames
//!   released past the newest new datagram's end are the stopped stream's
//!   silent tail, not a loss, until a newer datagram comes.
//! - **The sender answers a NACK the moment it comes** (`trial/run.rs`): a
//!   thread of its own blocks in a read with no timeout, so the sender
//!   wakes only when a datagram is due or a NACK arrives, never to look
//!   (a production Windows PC has one timer CPU, `.claude/rules/
//!   windows-waits.md`). It is woken to stop by a datagram to its own
//!   address ([`wake_to`]).
//! - **The receiver** ([`Trial`]) is pure on the caller's clock (ns): the
//!   datagrams with the time they came, and a tick that releases the due
//!   audio and gives the NACK due. Its glue (sockets, loops, the JSON
//!   lines) is `trial/run.rs`, its command line [`cli`].
//!
//! It is not a Dante device: it joins no group, answers no Dante request
//! and touches no production flow. Each run is one process for a bounded
//! time.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use crate::receive::{Arrival, Counters, Counts, Due, FarBuffer, Settings};
use crate::wire::{self, CHANNELS, Packet, Range};

pub mod cli;
pub mod run;

/// The trial's rate: the Dante network's.
pub const RATE: u32 = 96_000;
/// The frames of one datagram: Dante's 32 at 96 kHz.
pub const FRAMES: usize = 32;
/// Datagrams a second.
pub const PACKETS_PER_S: u64 = RATE as u64 / FRAMES as u64;
const _: () = assert!(PACKETS_PER_S * FRAMES as u64 == RATE as u64);
const _: () = assert!(FRAMES <= wire::MAX_FRAMES);
/// The first ask comes D / this after a gap.
pub const GRACE_PARTS: u64 = 10;
/// The asks repeat every D / this.
pub const RETRY_PARTS: u64 = 4;
/// The asks repeat at most this often (a small D never floods the sender).
pub const MIN_RETRY_NS: u64 = 100_000;
/// The receiver's idle time: 1 s, the trial's own (the far mode's was 1 s
/// until dstack #543 moved it to [`crate::receive::IDLE_NS`]). The trial
/// measures Dante-shape deadlines of at most `trial/cli.rs`'s `MAX_MS`
/// (1 s) and reports a longer stall as one (idle, a restart); it is not the
/// far mode's Wi-Fi regime.
pub const IDLE_NS: u64 = 1_000_000_000;
/// The most request-to-reply times one second keeps (a second has at most
/// [`PACKETS_PER_S`] packets to ask for).
pub const MAX_SECOND_REPLIES: usize = 8192;
/// The run's histogram holds this, in 1 us steps; a time past it counts
/// in the top bucket (its max stays exact).
pub const HISTOGRAM_US: usize = 100_000;
/// The frames one [`FarBuffer::take`] releases at most.
const TAKE_CHUNK: usize = 4096;

/// The receiver's settings for a deadline of `buffer_ns`: the grace and
/// the retry given, or scaled to it (module doc).
pub fn settings(buffer_ns: u64, grace_ns: Option<u64>, retry_ns: Option<u64>) -> Settings {
    Settings {
        buffer_ns,
        max_buffer_ns: buffer_ns,
        nack_grace_ns: grace_ns.unwrap_or(buffer_ns / GRACE_PARTS),
        nack_retry_ns: retry_ns.unwrap_or((buffer_ns / RETRY_PARTS).max(MIN_RETRY_NS)),
        idle_ns: IDLE_NS,
    }
}

/// The deterministic loss (module doc): every `every`th of `total` new
/// datagrams is dropped, never the last; `every` 0 drops none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dropper {
    every: u64,
    total: u64,
    seen: u64,
    dropped: u64,
}

impl Dropper {
    pub fn new(every: u64, total: u64) -> Dropper {
        Dropper {
            every,
            total,
            seen: 0,
            dropped: 0,
        }
    }

    /// Whether the next new datagram is dropped.
    pub fn drop_next(&mut self) -> bool {
        self.seen += 1;
        let drop =
            self.every != 0 && self.seen.is_multiple_of(self.every) && self.seen != self.total;
        if drop {
            self.dropped += 1;
        }
        drop
    }

    /// `n` new datagrams were skipped (never made, [`Schedule`]): they
    /// count as seen, none dropped, so the last is still the run's last.
    pub fn skip(&mut self, n: u64) {
        self.seen += n;
    }

    /// The datagrams dropped so far.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}

/// The times' summary, ns (`None` with no time).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    pub count: u64,
    pub min: Option<u64>,
    pub p50: Option<u64>,
    pub p99: Option<u64>,
    pub max: Option<u64>,
}

impl Summary {
    /// As JSON (nulls with no time).
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "count": self.count,
            "min": self.min,
            "p50": self.p50,
            "p99": self.p99,
            "max": self.max,
        })
    }
}

/// The nearest rank of percent `pct` among `n` (1-based).
pub fn rank(n: u64, pct: u64) -> u64 {
    (n * pct).div_ceil(100).max(1)
}

/// The summary of `times` (sorted here).
pub fn summary(times: &mut [u64]) -> Summary {
    times.sort_unstable();
    let n = times.len() as u64;
    let at = |pct| (n > 0).then(|| times[rank(n, pct) as usize - 1]);
    Summary {
        count: n,
        min: times.first().copied(),
        p50: at(50),
        p99: at(99),
        max: times.last().copied(),
    }
}

/// The run's times in 1 us steps (a bounded state for a run of any
/// length): bucket k holds the times in [k us, k + 1 us); the quantiles
/// read a bucket's upper edge, the min and max are exact.
#[derive(Debug, Clone)]
pub struct Histogram {
    buckets: Vec<u64>,
    count: u64,
    min: u64,
    max: u64,
}

impl Default for Histogram {
    fn default() -> Self {
        Histogram {
            buckets: vec![0; HISTOGRAM_US],
            count: 0,
            min: u64::MAX,
            max: 0,
        }
    }
}

impl Histogram {
    pub fn add(&mut self, ns: u64) {
        let k = ((ns / 1_000) as usize).min(HISTOGRAM_US - 1);
        self.buckets[k] += 1;
        self.count += 1;
        self.min = self.min.min(ns);
        self.max = self.max.max(ns);
    }

    /// The bucket's upper edge at percent `pct`, never past the max.
    fn at(&self, pct: u64) -> u64 {
        let want = rank(self.count, pct);
        let mut seen = 0;
        for (k, &c) in self.buckets.iter().enumerate() {
            seen += c;
            if seen >= want {
                return ((k as u64 + 1) * 1_000).min(self.max);
            }
        }
        self.max
    }

    pub fn summary(&self) -> Summary {
        if self.count == 0 {
            return Summary::default();
        }
        Summary {
            count: self.count,
            min: Some(self.min),
            p50: Some(self.at(50)),
            p99: Some(self.at(99)),
            max: Some(self.max),
        }
    }
}

/// The request-to-reply times (module doc).
#[derive(Debug, Default)]
pub struct Replies {
    /// Each asked sequence's first ask, ns.
    asked: HashMap<u32, i64>,
    second: Vec<u64>,
    run: Histogram,
}

impl Replies {
    /// A NACK of `ranges` went out at `now_ns`: each sequence not yet asked
    /// is asked from now.
    pub fn asked(&mut self, now_ns: i64, ranges: &[Range]) {
        for r in ranges {
            for k in 0..u32::from(r.count) {
                self.asked.entry(r.first.wrapping_add(k)).or_insert(now_ns);
            }
        }
    }

    /// The resend of `seq` came at `now_ns` (recovered or too late): its
    /// time, if it was asked.
    pub fn replied(&mut self, now_ns: i64, seq: u32) -> Option<u64> {
        let t = (now_ns - self.asked.remove(&seq)?).max(0) as u64;
        if self.second.len() < MAX_SECOND_REPLIES {
            self.second.push(t);
        }
        self.run.add(t);
        Some(t)
    }

    /// `seq` came, but not as a resend (its original, late): no reply.
    pub fn cancel(&mut self, seq: u32) {
        self.asked.remove(&seq);
    }

    /// A new run: every ask is forgotten (its sequences start again).
    pub fn clear(&mut self) {
        self.asked.clear();
    }

    /// Forgets the asks older than `age_ns` at `now_ns` (never answered).
    pub fn forget(&mut self, now_ns: i64, age_ns: i64) {
        self.asked.retain(|_, &mut t| now_ns - t <= age_ns);
    }

    /// The sequences still waiting for a reply.
    pub fn waiting(&self) -> usize {
        self.asked.len()
    }

    /// This second's summary; the next second starts empty.
    pub fn take_second(&mut self) -> Summary {
        let s = summary(&mut self.second);
        self.second.clear();
        s
    }

    /// The run's summary.
    pub fn run(&self) -> Summary {
        self.run.summary()
    }
}

/// `b` less `a`, each count (`a` read before `b`).
pub fn grew(a: &Counts, b: &Counts) -> Counts {
    Counts {
        received: b.received - a.received,
        lost: b.lost - a.lost,
        asked: b.asked - a.asked,
        recovered: b.recovered - a.recovered,
        too_late: b.too_late - a.too_late,
        concealed: b.concealed - a.concealed,
        duplicates: b.duplicates - a.duplicates,
        refused: b.refused - a.refused,
        restarts: b.restarts - a.restarts,
        idles: b.idles - a.idles,
        holds: b.holds - a.holds,
    }
}

/// The counts as JSON (the far buffer's names; `concealed` in frames).
pub fn counts_json(c: &Counts) -> serde_json::Value {
    serde_json::json!({
        "received": c.received,
        "lost": c.lost,
        "asked": c.asked,
        "recovered": c.recovered,
        "too_late": c.too_late,
        "concealed": c.concealed,
        "duplicates": c.duplicates,
        "refused": c.refused,
        "restarts": c.restarts,
        "idles": c.idles,
    })
}

/// What a datagram was to the trial's receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    /// Audio of the sender, and what the far buffer made of it.
    Audio(Arrival),
    /// Not from the sender's address.
    Other,
    /// From the sender, not an audio datagram.
    Malformed,
}

/// The trial's receiver (module doc), on the caller's clock.
#[derive(Debug)]
pub struct Trial {
    far: FarBuffer,
    counters: Arc<Counters>,
    buffer_ns: i64,
    from: IpAddr,
    /// Where the NACKs go: the address the sender's audio last came from.
    reply_to: Option<SocketAddr>,
    replies: Replies,
    ranges: Vec<Range>,
    scratch: Vec<f64>,
    /// The newest new datagram's end (its first frame past it): never a
    /// resend's, which re-sends an earlier one.
    new_end: Option<u64>,
    /// The silent tails of the runs a newer run replaced (a tx started
    /// again within one rx run): no loss either.
    retired_tail: u64,
    second_from: Counts,
    pub other: u64,
    pub malformed: u64,
    pub nacks: u64,
    /// Lost datagrams whose ORIGINAL came late (after the grace, reordered
    /// or delayed), not their resend: never timed as a reply.
    pub late_originals: u64,
}

impl Trial {
    /// A receiver with `settings`, taking only `from`'s datagrams.
    pub fn new(settings: Settings, from: IpAddr) -> Trial {
        let far = FarBuffer::new(settings);
        Trial {
            counters: far.counters(),
            far,
            buffer_ns: settings.buffer_ns as i64,
            from,
            reply_to: None,
            replies: Replies::default(),
            ranges: Vec::new(),
            scratch: vec![0.0; TAKE_CHUNK * CHANNELS],
            new_end: None,
            retired_tail: 0,
            second_from: Counts::default(),
            other: 0,
            malformed: 0,
            nacks: 0,
            late_originals: 0,
        }
    }

    /// Takes the datagram `bytes` from `src` that came at `now_ns`.
    pub fn on_datagram(&mut self, now_ns: i64, bytes: &[u8], src: SocketAddr) -> Taken {
        if !crate::bridge::is_sender(src, self.from) {
            self.other += 1;
            return Taken::Other;
        }
        let Ok(Packet::Audio(head, pcm)) = wire::parse(bytes) else {
            self.malformed += 1;
            return Taken::Malformed;
        };
        let tail = self.after_end();
        let arrival = self.far.on_packet(now_ns, &head, pcm);
        if arrival == Arrival::Refused {
            return Taken::Audio(arrival);
        }
        self.reply_to = Some(src);
        let end = head.first + u64::from(head.frames);
        if arrival == Arrival::Started {
            // A new run: its sequences start again, and so does its end;
            // the old run's tail stays a tail.
            self.retired_tail += tail;
            self.replies.clear();
            self.new_end = Some(end);
        } else if !head.resend {
            self.new_end = Some(self.new_end.map_or(end, |e| e.max(end)));
        }
        if matches!(arrival, Arrival::Recovered | Arrival::TooLate) {
            if head.resend {
                self.replies.replied(now_ns, head.seq);
            } else {
                self.replies.cancel(head.seq);
                self.late_originals += 1;
            }
        }
        Taken::Audio(arrival)
    }

    /// Releases the audio due at `now_ns` and writes the NACK due into
    /// `out`: where it goes, or `None` when none is due.
    pub fn tick(&mut self, now_ns: i64, out: &mut Vec<u8>) -> Option<SocketAddr> {
        if let Due::Stream(n) = self.far.due(now_ns) {
            for at in (0..n).step_by(TAKE_CHUNK) {
                self.far.take((n - at).min(TAKE_CHUNK), &mut self.scratch);
            }
        }
        self.replies.forget(now_ns, self.buffer_ns + IDLE_NS as i64);
        let to = self.reply_to?;
        let stream = self.far.due_nacks(now_ns, &mut self.ranges)?;
        self.replies.asked(now_ns, &self.ranges);
        wire::write_nack(out, stream, &self.ranges);
        self.nacks += 1;
        Some(to)
    }

    /// The counts now.
    pub fn counts(&self) -> Counts {
        self.counters.read()
    }

    /// The frames released past the newest new datagram's end: all
    /// concealed, and no loss while nothing newer came (a stream that stops
    /// plays on as silence until it is idle). Once a newer datagram comes
    /// they are inside the stream: a real loss again.
    pub fn after_end(&self) -> u64 {
        match (self.far.next_frame(), self.new_end) {
            (Some(play), Some(end)) => play.saturating_sub(end),
            _ => 0,
        }
    }

    /// Every run's silent tail: [`Trial::after_end`] and the tails of the
    /// runs a newer one replaced.
    pub fn tails(&self) -> u64 {
        self.retired_tail + self.after_end()
    }

    /// The counts up to the stream's end: [`Trial::counts`] less
    /// [`Trial::tails`] from the concealed.
    pub fn settled(&self) -> Counts {
        let mut c = self.counts();
        c.concealed = c.concealed.saturating_sub(self.tails());
        c
    }

    /// The sequences asked and not yet answered.
    pub fn waiting(&self) -> usize {
        self.replies.waiting()
    }

    /// The line of second `second` (1 from the start): the counts grown in
    /// it and its request-to-reply times; the next second starts there.
    pub fn second(&mut self, second: u64) -> serde_json::Value {
        let now = self.counters.read();
        let grown = grew(&self.second_from, &now);
        self.second_from = now;
        serde_json::json!({
            "second": second,
            "counts": counts_json(&grown),
            "reply_ns": self.replies.take_second().json(),
        })
    }

    /// The run's last line: the counts up to the stream's end, the
    /// concealed frames after it, and the run's request-to-reply times.
    pub fn totals(&self, seconds: u64) -> serde_json::Value {
        serde_json::json!({
            "totals": true,
            "seconds": seconds,
            "counts": counts_json(&self.settled()),
            "concealed_after_end": self.tails(),
            "reply_ns": self.replies.run().json(),
            "nacks_sent": self.nacks,
            "unanswered": self.waiting(),
            "late_originals": self.late_originals,
            "other_senders": self.other,
            "malformed": self.malformed,
        })
    }
}

/// The sender's datagrams due `elapsed_ns` after its start, at most
/// `total`: datagram k (from 0) is due at k / [`PACKETS_PER_S`] s, the
/// first at once.
pub fn due_packets(elapsed_ns: u64, total: u64) -> u64 {
    (elapsed_ns * PACKETS_PER_S / 1_000_000_000 + 1).min(total)
}

/// When datagram `k` is due after the start, ns, rounded UP: the first
/// ns at which [`due_packets`] counts it, so a wake at `due_ns(k)` always
/// sends it (rounded down, a wake there sent nothing and the loop woke
/// again at once).
pub fn due_ns(k: u64) -> u64 {
    (k * 1_000_000_000).div_ceil(PACKETS_PER_S)
}

/// A send-loop gap above this is logged (WARN) and counted: the sender's
/// thread wakes every 333 us, so a few ms is a held thread (#524: the dsg
/// tx stopped ~6.2 s and ~1.6 s, which nothing showed).
pub const GAP_WARN_NS: u64 = 5_000_000;

/// What the send loop does at a wake ([`Schedule::wake`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wake {
    /// Overdue datagrams left out first, never made nor sent: the part of
    /// a backlog older than the sender's history (#524).
    pub skip: u64,
    /// Then this many datagrams made and sent, in order.
    pub send: u64,
    /// The time since the previous wake that sent, ns, when it is above
    /// [`GAP_WARN_NS`].
    pub gap_ns: Option<u64>,
}

/// The sender's schedule (pure, on the elapsed time since its start):
/// datagram k is due at [`due_ns`]`(k)`; a wake sends what is due. After a
/// stall it sends at most `keep` datagrams of the backlog (the newest: the
/// history's length, what a NACK can still get) and skips the older ones,
/// which no deadline can use and which, sent at once, overflowed the
/// receiver (#524, the dsg trial: a 6 s backlog in one burst). Each gap
/// above [`GAP_WARN_NS`] between two sending wakes is counted.
#[derive(Debug, Clone)]
pub struct Schedule {
    total: u64,
    keep: u64,
    made: u64,
    skipped: u64,
    last_wake_ns: Option<u64>,
    gaps: u64,
    max_gap_ns: u64,
}

impl Schedule {
    /// `total` datagrams, at most `keep` (at least 1) of a backlog sent.
    pub fn new(total: u64, keep: u64) -> Schedule {
        Schedule {
            total,
            keep: keep.max(1),
            made: 0,
            skipped: 0,
            last_wake_ns: None,
            gaps: 0,
            max_gap_ns: 0,
        }
    }

    /// The wake at `elapsed_ns`: what to skip and send now.
    pub fn wake(&mut self, elapsed_ns: u64) -> Wake {
        let due = due_packets(elapsed_ns, self.total).max(self.made);
        let owed = due - self.made;
        let skip = owed.saturating_sub(self.keep);
        let send = owed - skip;
        let mut gap_ns = None;
        if send > 0 {
            if let Some(last) = self.last_wake_ns {
                let gap = elapsed_ns.saturating_sub(last);
                if gap > GAP_WARN_NS {
                    self.gaps += 1;
                    self.max_gap_ns = self.max_gap_ns.max(gap);
                    gap_ns = Some(gap);
                }
            }
            self.last_wake_ns = Some(elapsed_ns);
        }
        self.made = due;
        self.skipped += skip;
        Wake { skip, send, gap_ns }
    }

    /// When the next datagram is due, ns after the start; `None` once all
    /// are made or skipped.
    pub fn next_due_ns(&self) -> Option<u64> {
        (self.made < self.total).then(|| due_ns(self.made))
    }

    /// Datagrams made or skipped so far.
    pub fn made(&self) -> u64 {
        self.made
    }

    /// Datagrams skipped so far.
    pub fn skipped(&self) -> u64 {
        self.skipped
    }

    /// Gaps above [`GAP_WARN_NS`] so far, and the longest, ns.
    pub fn gaps(&self) -> (u64, u64) {
        (self.gaps, self.max_gap_ns)
    }
}

/// Where the sender's NACK reader is woken to stop: its socket's own
/// address, at loopback when the socket is bound to the unspecified one
/// (Windows refuses a send to 0.0.0.0).
pub fn wake_to(local: SocketAddr) -> SocketAddr {
    let ip = match local.ip() {
        IpAddr::V4(a) if a.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(a) if a.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    SocketAddr::new(ip, local.port())
}

/// A run of this many failed reads in a row ends the receiver's run, or
/// the sender's NACK reader (a socket that only fails; a refused NACK's
/// error comes once a NACK).
pub const MAX_READ_ERRORS: u64 = 1000;

/// What the receiver (or the sender's NACK reader) does with a failed
/// read, the `in_a_row`th in a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadFailure {
    /// The first of a run: logged.
    Warn,
    /// Within a run: counted only.
    Quiet,
    /// [`MAX_READ_ERRORS`] in a row: the run ends with the error.
    End,
}

/// The decision on the `in_a_row`th failed read in a row.
pub fn read_failure(in_a_row: u64) -> ReadFailure {
    if in_a_row >= MAX_READ_ERRORS {
        ReadFailure::End
    } else if in_a_row == 1 {
        ReadFailure::Warn
    } else {
        ReadFailure::Quiet
    }
}

#[cfg(test)]
mod tests;
