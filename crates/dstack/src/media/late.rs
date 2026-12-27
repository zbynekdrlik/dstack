//! The late watch: once a second, each TX flow whose packets were older
//! than the latency their receiver plays at since the last look gets one
//! warning line, with the count, the oldest packet and the receiver's own
//! latency. The receiver counts each such packet late (Dante Controller's
//! Latency tab), so the log says when our side was late. A flow whose
//! receiver's latency is unknown is never called late (the owner's ruling,
//! dstack #1: DVS plays at 10 ms, and packets of 1.15 ms were warned late
//! against our advertised latency). A receiver that counts late packets while this
//! stays quiet points past our send: the OS's send path or the network
//! (dstack #1: SongPlayer's flow, 24 late at the FOH card at 12:08:53 on
//! 1.11, and no line on our side to say whose).

use tracing::{info, warn};

use super::ring::Counters;

mod kring;
use super::rx::runs::{LostRuns, RunsSeen};
use super::rx::{MAX_FLOWS as RX_FLOWS, RxShared};
use super::tx::split::Us;
use super::tx::{MAX_FLOWS, TxShared};

/// How often the watch looks, ns.
pub const EVERY_NS: u64 = 1_000_000_000;

/// One flow's late packets since the last look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Late {
    /// The TX flow's slot.
    pub slot: usize,
    /// Packets older than the latency their receiver plays at.
    pub packets: u64,
    /// The oldest packet in that time, ns past its stamp.
    pub age_peak_ns: u64,
    /// Of `packets`, those the relay thread sent while the TX thread blocked
    /// its bounded escape (dstack #177).
    pub relayed: u64,
    /// The shortest time from the last bounded escape's start to one of
    /// them, ns (`None`: no escape before them).
    pub since_escape_ns: Option<u64>,
}

/// What [`LateWatch::look`] reads of one slot at a look.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LateCounts {
    /// Packets older than their receiver's latency since the device
    /// started.
    pub packets: u64,
    /// Of them, the relay thread's.
    pub relayed: u64,
    /// The oldest packet since the last look, ns past its stamp.
    pub age_peak_ns: u64,
    /// The shortest time from an escape's start to a late packet since the
    /// last look, ns.
    pub since_escape_ns: Option<u64>,
}

/// The watch's memory: each slot's late counts at the last look.
#[derive(Debug, Default)]
pub struct LateWatch {
    seen: [u64; MAX_FLOWS],
    seen_relayed: [u64; MAX_FLOWS],
    /// Each slot's late packets the relay thread sent from its queue
    /// (dstack #485), at the last look.
    seen_queued: [u64; MAX_FLOWS],
    next_ns: Option<u64>,
}

impl LateWatch {
    pub const fn new() -> Self {
        LateWatch {
            seen: [0; MAX_FLOWS],
            seen_relayed: [0; MAX_FLOWS],
            seen_queued: [0; MAX_FLOWS],
            next_ns: None,
        }
    }

    /// At `now_ns`, a look once [`EVERY_NS`] has passed since the last
    /// (the first call only learns the counts): each slot's counts from
    /// `take` (cumulative ones, and the peak and the time since an escape,
    /// taken at every look so a report covers that second only). The slots
    /// whose count rose; empty between looks.
    pub fn look(&mut self, now_ns: u64, take: impl Fn(usize) -> LateCounts) -> Vec<Late> {
        match self.due(now_ns) {
            Some(first) => self.looked(first, take),
            None => Vec::new(),
        }
    }

    /// Whether a look is due at `now_ns` (`Some`, true for the first, which
    /// only learns), and the next one's time set; `None` between looks.
    fn due(&mut self, now_ns: u64) -> Option<bool> {
        if self.next_ns.is_some_and(|next| now_ns < next) {
            return None;
        }
        let first = self.next_ns.is_none();
        self.next_ns = Some(now_ns.saturating_add(EVERY_NS));
        Some(first)
    }

    /// A due look's reports ([`LateWatch::look`]).
    fn looked(&mut self, first: bool, take: impl Fn(usize) -> LateCounts) -> Vec<Late> {
        let mut out = Vec::new();
        for (slot, (seen, seen_relayed)) in self
            .seen
            .iter_mut()
            .zip(self.seen_relayed.iter_mut())
            .enumerate()
        {
            let now = take(slot);
            let rose = now.packets.saturating_sub(*seen);
            let relayed = now.relayed.saturating_sub(*seen_relayed);
            *seen = now.packets;
            *seen_relayed = now.relayed;
            if rose > 0 && !first {
                out.push(Late {
                    slot,
                    packets: rose,
                    age_peak_ns: now.age_peak_ns,
                    relayed,
                    since_escape_ns: now.since_escape_ns,
                });
            }
        }
        out
    }

    /// [`LateWatch::look`] on `tx`'s flows, each report logged as a warning:
    /// with how many of the packets the relay thread sent and how long after
    /// the last bounded escape began (`since_escape_us`, absent without
    /// one), so a late pass reads as the relay's or the TX thread's own
    /// (dstack #177); and with the TX thread's longest pass, its largest
    /// pass CPU time (`-` unmeasured) and its largest oversleep since the
    /// last look (`pass_max_us`, `pass_max_cpu_us`, `oversleep_max_us`;
    /// dstack #485), taken at every look, so a late pass reads as run long
    /// (CPU near wall), held (wall far above CPU: a DPC, an ISR or another
    /// thread) or woken late. On a host frame sender's device it also
    /// carries the relay thread's socket sends (dstack #485): the longest
    /// a socket packet waited for it since the last look
    /// (`queue_wait_max_us`) and the packets the pass sent itself because
    /// its queue was full (`queue_full`, since the start), and per flow the
    /// late packets the relay thread sent from that queue (`queued`); those
    /// never count in `relayed`, which stays the escape relay's (#177).
    pub fn watch(&mut self, now_ns: u64, tx: &TxShared) {
        let Some(first) = self.due(now_ns) else {
            return;
        };
        let thread = tx.tx_thread_stats().take_look();
        // The relay thread's socket sends (dstack #485): absent without a
        // host frame sender.
        let queue = tx.tx_queue().map(|q| (q.full, tx.take_queue_wait_peak()));
        let queued: [Option<u64>; MAX_FLOWS] = std::array::from_fn(|s| tx.over_latency_queued(s));
        // Every slot's peak taken at once, into the 10 s window an app's
        // status reads without taking (dstack #500, `TxShared::tx_age_view`).
        let peaks = tx.take_age_peaks();
        let take = |s: usize| LateCounts {
            packets: tx.lane(s).over_latency,
            relayed: tx.over_latency_relayed(s),
            age_peak_ns: peaks[s],
            since_escape_ns: tx.take_since_escape(s),
        };
        let lates = self.looked(first, take);
        let rose_queued: [Option<u64>; MAX_FLOWS] = std::array::from_fn(|s| {
            queued[s].map(|n| {
                let rose = n.saturating_sub(self.seen_queued[s]);
                self.seen_queued[s] = n;
                rose
            })
        });
        for late in lates {
            // The flow's other end (dstack #266), read here on the watch's
            // thread, never by the TX thread; a multicast flow has no one
            // receiver (`-`), its `dest` is the group.
            let (receiver, dest) = tx.lock().table.flow(late.slot).map_or_else(
                || (String::from("-"), String::from("-")),
                |f| (named(&f.rx_host), f.dest.to_string()),
            );
            warn!(
                receiver = %receiver,
                dest = %dest,
                slot = late.slot,
                packets = late.packets,
                age_peak_us = late.age_peak_ns / 1_000,
                receiver_latency_us = tx.lane(late.slot).receiver_latency_ns / 1_000,
                relayed = late.relayed,
                queued = rose_queued[late.slot],
                since_escape_us = late.since_escape_ns.map(|ns| ns / 1_000),
                pass_max_us = thread.pass_ns / 1_000,
                pass_max_cpu_us = %Us(thread.pass_cpu_ns),
                oversleep_max_us = thread.oversleep_ns / 1_000,
                queue_wait_max_us = queue.map(|(_, ns)| ns / 1_000),
                queue_full = queue.map(|(full, _)| full),
                "TX packets older than the latency their receiver plays at: \
                 it counts them late"
            );
        }
    }
}

/// A peer's name for a log line (dstack #266): `-` for an empty one (a
/// multicast flow's receiver, a subscription without a device).
pub(crate) fn named(name: &str) -> String {
    if name.is_empty() {
        String::from("-")
    } else {
        name.to_owned()
    }
}

/// One TX flow's failed and retried sends since the last look (dasio
/// 2.11.2026: send errors on both FOH flows, about 100 every ~96 s;
/// WSAENOBUFS bursts, dstack #1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendErrors {
    /// The TX flow's slot.
    pub slot: usize,
    /// Sends that failed since the last look, after their retries (lost).
    pub errors: u64,
    /// Packets refused for a moment that went out on a retry since the
    /// last look (recovered, `media::tx::send_retry`).
    pub retried: u64,
    /// The last failed send's OS error (raw errno or WSA code; -1 without
    /// one), a retried one's too.
    pub os_error: i32,
}

impl SendErrors {
    /// Whether packets were lost (a warning), not only retried (info).
    pub fn lost(&self) -> bool {
        self.errors > 0
    }
}

/// The TX side's send-error watch: once a second, each flow whose failed
/// or retried sends rose gets one line with the counts and the OS error
/// code: a warning when packets were lost after their retries (the
/// receiver sees a hole), info when every refused packet went out on a
/// retry.
#[derive(Debug, Default)]
pub struct SendWatch {
    seen: [u64; MAX_FLOWS],
    seen_retries: [u64; MAX_FLOWS],
    next_ns: Option<u64>,
}

impl SendWatch {
    pub const fn new() -> Self {
        SendWatch {
            seen: [0; MAX_FLOWS],
            seen_retries: [0; MAX_FLOWS],
            next_ns: None,
        }
    }

    /// At `now_ns`, a look once [`EVERY_NS`] has passed (the first only
    /// learns): each slot's cumulative `(errors, retries, last OS error)`
    /// from `counts`. The slots whose errors or retries rose; empty between
    /// looks.
    pub fn look(
        &mut self,
        now_ns: u64,
        counts: impl Fn(usize) -> (u64, u64, i32),
    ) -> Vec<SendErrors> {
        if self.next_ns.is_some_and(|next| now_ns < next) {
            return Vec::new();
        }
        let first = self.next_ns.is_none();
        self.next_ns = Some(now_ns.saturating_add(EVERY_NS));
        let mut out = Vec::new();
        for (slot, (seen, seen_retries)) in self
            .seen
            .iter_mut()
            .zip(self.seen_retries.iter_mut())
            .enumerate()
        {
            let (now, retries, os_error) = counts(slot);
            let rose = now.saturating_sub(*seen);
            let retried = retries.saturating_sub(*seen_retries);
            *seen = now;
            *seen_retries = retries;
            if (rose > 0 || retried > 0) && !first {
                out.push(SendErrors {
                    slot,
                    errors: rose,
                    retried,
                    os_error,
                });
            }
        }
        out
    }

    /// [`SendWatch::look`] on `tx`'s flows, each report logged: a warning
    /// when packets were lost ([`SendErrors::lost`]), else info.
    pub fn watch(&mut self, now_ns: u64, tx: &TxShared) {
        let counts = |s| {
            let l = tx.lane(s);
            (l.send_errors, l.send_retries, l.last_os_error)
        };
        for e in self.look(now_ns, counts) {
            if e.lost() {
                warn!(
                    slot = e.slot,
                    errors = e.errors,
                    retried = e.retried,
                    os_error = e.os_error,
                    "TX sends failed after their retries (the packets were not sent: receivers see holes)"
                );
            } else {
                info!(
                    slot = e.slot,
                    retried = e.retried,
                    os_error = e.os_error,
                    "TX sends refused for a moment went out on a retry (no packet lost)"
                );
            }
        }
    }
}

/// The host frame sender's watch (dstack #1, Windows): once a second, when
/// the sender refused whole batches since the last look, one warning with
/// their count and the last OS error. Their packets went out through the
/// UDP sockets (each counted in its lane), so the line says the sender
/// failed, not that packets were lost; never one line per packet.
#[derive(Debug, Default)]
pub struct HostWatch {
    seen: u64,
    /// The relay queue's `full` count at the last look (dstack #485).
    seen_full: u64,
    next_ns: Option<u64>,
}

impl HostWatch {
    pub const fn new() -> Self {
        HostWatch {
            seen: 0,
            seen_full: 0,
            next_ns: None,
        }
    }

    /// At `now_ns`, a look once [`EVERY_NS`] has passed (the first only
    /// learns): the batches refused since the last look, of the cumulative
    /// `refused`; `None` between looks and when none was.
    pub fn look(&mut self, now_ns: u64, refused: u64) -> Option<u64> {
        self.look_both(now_ns, refused, 0).0
    }

    /// [`HostWatch::look`] on the refused batches and, at the same look,
    /// the packets the pass sent itself because the relay thread's queue
    /// was full (dstack #485), both cumulative; each rise, `None` when it
    /// did not rise or between looks.
    pub fn look_both(
        &mut self,
        now_ns: u64,
        refused: u64,
        full: u64,
    ) -> (Option<u64>, Option<u64>) {
        if self.next_ns.is_some_and(|next| now_ns < next) {
            return (None, None);
        }
        let first = self.next_ns.is_none();
        self.next_ns = Some(now_ns.saturating_add(EVERY_NS));
        let rose = refused.saturating_sub(self.seen);
        self.seen = refused;
        let rose_full = full.saturating_sub(self.seen_full);
        self.seen_full = full;
        (
            (rose > 0 && !first).then_some(rose),
            (rose_full > 0 && !first).then_some(rose_full),
        )
    }

    /// [`HostWatch::look_both`] on `tx`'s host sender, a refusal and a
    /// full relay queue each logged as a warning (once a second at most).
    pub fn watch(&mut self, now_ns: u64, tx: &TxShared) {
        let (refused, os_error) = tx.host_refusals();
        let queue = tx.tx_queue().unwrap_or_default();
        let (batches, full) = self.look_both(now_ns, refused, queue.full);
        if let Some(batches) = batches {
            warn!(
                batches,
                os_error,
                "TX host frame sender refused whole batches: their packets went through the UDP socket"
            );
        }
        if let Some(packets) = full {
            warn!(
                packets,
                wait_max_us = queue.wait_max_ns / 1_000,
                "{QUEUE_FULL}"
            );
        }
    }
}

/// The warning after the TX passes sent socket packets themselves because
/// the relay thread's queue was full (dstack #485): the relay thread was
/// stuck behind slow socket sends for a whole queue, and the passes' NIC
/// flows waited behind those sends again.
pub const QUEUE_FULL: &str = "TX socket packets sent on the TX pass: the relay thread's queue was full (a slow socket send holds the pass's NIC flows again)";

/// One RX flow's losses since the last look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Loss {
    /// The RX flow's slot.
    pub slot: usize,
    /// Gaps: packets that began past the end of the one before.
    pub gaps: u64,
    /// The frames the gaps skipped.
    pub frames: u64,
    /// Datagrams the kernel dropped at the slot's socket (Linux).
    pub drops: u64,
}

impl Loss {
    /// When its newest packet was lost, ms since the Unix epoch, for the
    /// loss figures (dstack #673): `at`, or the look's `wall_ms` where the
    /// media clock gave no date (it came since the last look). `None` for
    /// drops alone: no gap, so nothing is lost yet.
    pub fn lost_unix_ms(&self, at: Option<u64>, wall_ms: u64) -> Option<u64> {
        (self.gaps > 0).then(|| at.unwrap_or(wall_ms))
    }
}

/// Each slot's drops so far: what `read` says, else the last look's
/// (`seen`). A read that missed a slot's row said 0 until v0.6.331, and the
/// next one counted all its old drops again (dstack #673).
fn kept_drops(read: Option<[Option<u64>; MAX_FLOWS]>, seen: &[u64; MAX_FLOWS]) -> [u64; MAX_FLOWS] {
    let read = read.unwrap_or_default();
    std::array::from_fn(|slot| read[slot].unwrap_or(seen[slot]))
}

/// The RX side's loss watch (iemmixer 1.11: one packet now and then missing
/// from a flow): once a second, each flow whose gaps or socket drops rose
/// gets one warning line. A gap without drops means the packet never
/// reached our socket (the sender, the network, the NIC); drops mean the
/// kernel dropped it at our socket.
#[derive(Debug, Default)]
pub struct RxWatch {
    seen: [(u64, u64, u64); MAX_FLOWS],
    /// This watch's own place in each slot's lost runs (dstack #524).
    runs: [RunsSeen; RX_FLOWS],
    /// The kernel ring's counts at the last look (dstack #464).
    ring: kring::RingSides,
    next_ns: Option<u64>,
}

impl RxWatch {
    pub const fn new() -> Self {
        RxWatch {
            seen: [(0, 0, 0); MAX_FLOWS],
            runs: [RunsSeen::NONE; RX_FLOWS],
            ring: kring::RingSides::new(),
            next_ns: None,
        }
    }

    /// At `now_ns`, a look once [`EVERY_NS`] has passed (the first only
    /// learns): each slot's cumulative `(gaps, gap frames, drops)` from
    /// `counts`. The slots where any rose; empty between looks.
    pub fn look(&mut self, now_ns: u64, counts: impl Fn(usize) -> (u64, u64, u64)) -> Vec<Loss> {
        if self.next_ns.is_some_and(|next| now_ns < next) {
            return Vec::new();
        }
        let first = self.next_ns.is_none();
        self.next_ns = Some(now_ns.saturating_add(EVERY_NS));
        let mut out = Vec::new();
        for (slot, seen) in self.seen.iter_mut().enumerate() {
            let now = counts(slot);
            let loss = Loss {
                slot,
                gaps: now.0.saturating_sub(seen.0),
                frames: now.1.saturating_sub(seen.1),
                drops: now.2.saturating_sub(seen.2),
            };
            *seen = now;
            if !first && (loss.gaps > 0 || loss.drops > 0) {
                out.push(loss);
            }
        }
        out
    }

    /// [`RxWatch::look`] on `rx`'s flows, each loss logged as a warning
    /// that names the flow's transmitter (dstack #266): its Dante name from
    /// `device` (the slot's flow's, read only for a slot that lost packets)
    /// and the address its audio came from; `-` for either unknown.
    pub fn watch(&mut self, now_ns: u64, rx: &RxShared, device: impl Fn(usize) -> Option<String>) {
        let _ = self.watch_at(now_ns, None, rx, device);
    }

    /// [`RxWatch::watch`] with the media clock's now in samples
    /// (`media_now`, `None`: not read), so each warning also dates its
    /// newest lost packet on the wall clock (`last_lost_unix_ms`, dstack
    /// #408, [`lost_unix_ms`]): the warning itself comes once a second,
    /// about the flow's latency to 1 s after the loss. Each warning also
    /// lists the second's lost runs one by one (dstack #524,
    /// [`run_words`]): `lost_runs`, `lost_runs_dropped` and the first
    /// listed run's date, `lost_runs_first_unix_ms`. With a kernel ring open
    /// one more line says which side of it they went missing on
    /// (`kring::Sides`, dstack #464).
    ///
    /// Hands back what the look found, empty when nothing was lost, for
    /// the manager ([`crate::subscribe::Manager::note_losses`], dstack
    /// #707); `None` between looks.
    pub fn watch_at(
        &mut self,
        now_ns: u64,
        media_now: Option<u64>,
        rx: &RxShared,
        device: impl Fn(usize) -> Option<String>,
    ) -> Option<Vec<Loss>> {
        if self.next_ns.is_some_and(|next| now_ns < next) {
            return None;
        }
        // dstack #524: a watch's first look learns where each slot's runs
        // are, before the counts learn: a run recorded between the two is
        // listed later, never skipped.
        if self.next_ns.is_none() {
            for (slot, seen) in self.runs.iter_mut().enumerate() {
                rx.lost_runs(slot, seen);
            }
        }
        let drops = rx.socket_drops();
        let dropped = kept_drops(drops, &self.seen.map(|(_, _, d)| d));
        let counts = |s: usize| {
            let lane = rx.lane(s);
            let d = dropped.get(s).copied().unwrap_or(0);
            (lane.gaps, lane.gap_frames, d)
        };
        let losses = self.look(now_ns, counts);
        // dstack #464: which side of a kernel ring the packets went
        // missing on, one line a look with a loss.
        let sides = self.ring.look(rx.kernel_ring());
        if !losses.is_empty()
            && let Some(sides) = sides
        {
            kring::log_loss(&sides);
        }
        // The writer adds a gap after its run (release): every run whose
        // gap these counts hold is visible past this fence.
        std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
        // dstack #673: the look's drops and its newest loss, for the loss
        // figures.
        let rise = losses.iter().map(|l| l.drops).sum();
        let mut newest = None;
        for loss in &losses {
            let (name, source) = transmitter(rx, loss.slot, &device);
            let wall_ms = crate::stream::wake::unix_ms_now();
            let at = lost_unix_ms(
                rx.lane(loss.slot).last_lost_at,
                media_now,
                rx.rate(),
                wall_ms,
            );
            newest = newest.max(loss.lost_unix_ms(at, wall_ms));
            // The slot's runs only with a line: runs not taken wait in its
            // ring for the line that counts their gaps.
            let lost = self
                .runs
                .get_mut(loss.slot)
                .map_or_else(LostRuns::default, |seen| rx.lost_runs(loss.slot, seen));
            let first_at = lost
                .runs()
                .first()
                .and_then(|r| lost_unix_ms(Some(r.start), media_now, rx.rate(), wall_ms));
            warn!(
                device = %name,
                source = %source,
                slot = loss.slot,
                gaps = loss.gaps,
                frames = loss.frames,
                socket_drops = loss.drops,
                last_lost_unix_ms = %at.map_or_else(|| "-".to_string(), |ms| ms.to_string()),
                lost_runs = %run_words(&lost),
                lost_runs_dropped = lost.dropped,
                lost_runs_first_unix_ms = %first_at.map_or_else(|| "-".to_string(), |ms| ms.to_string()),
                "RX packets missing from a flow: with no socket drops they never reached our socket"
            );
        }
        rx.note_losses(drops.map(|_| rise), newest);
        Some(losses)
    }
}

/// A look's lost runs as the loss warning prints them (dstack #524):
/// `<start>+<frames>` each (the start in samples on the flow's media
/// timeline, the sender's stamps'), comma-separated in the order given up;
/// `-` for none.
pub fn run_words(lost: &LostRuns) -> String {
    use std::fmt::Write as _;
    if lost.runs().is_empty() {
        return "-".to_string();
    }
    let mut out = String::new();
    for (k, r) in lost.runs().iter().enumerate() {
        let comma = if k == 0 { "" } else { "," };
        // Writing into a String cannot fail.
        let _ = write!(out, "{comma}{}+{}", r.start, r.frames);
    }
    out
}

/// The newest lost packet's wall time, ms since the Unix epoch (dstack
/// #408): its media position `last_at` (samples) taken back from the media
/// clock's now (`media_now`, samples at `rate`) onto the wall clock read
/// with it (`wall_ms`). `None` when either is unread, or when the position
/// is ahead of now or more than [`LOST_AGE_MAX_MS`] behind it: another
/// time base's, no date to give.
pub fn lost_unix_ms(
    last_at: Option<u64>,
    media_now: Option<u64>,
    rate: u32,
    wall_ms: u64,
) -> Option<u64> {
    let behind = media_now?.checked_sub(last_at?)?;
    let age_ms = behind.saturating_mul(1_000) / u64::from(rate.max(1));
    (age_ms <= LOST_AGE_MAX_MS).then(|| wall_ms.saturating_sub(age_ms))
}

/// The oldest loss [`lost_unix_ms`] dates, ms: the watch looks once a
/// second, so a real loss is at most a few seconds old there.
pub const LOST_AGE_MAX_MS: u64 = 60_000;

/// How often the RX minute watch looks, ns.
pub const MINUTE_NS: u64 = 60_000_000_000;

/// The RX side's minute watch: once a minute, each flow whose packets came
/// reordered (overtaken on the way, each filling its hole) gets one INFO
/// line, apart from the loss watch's warning: a reordering link shows
/// without a loss alarm (dstack #278). And each flow with stamped, placed packets
/// (Linux) gets one INFO line of its minute's wake delay and network
/// latency, the only way to read them from an app without a status socket
/// (dstack #234: OBS's dante-input), now with each packet's write delay
/// too. And each flow whose channels' rings read holes in the minute gets
/// one INFO line of the minute's holes, written-late samples, late packets
/// and the engine's re-bootstraps (dstack #234): each stall gets its
/// minute, where the status has only totals.
#[derive(Debug)]
pub struct RxMinute {
    reordered: [u64; RX_FLOWS],
    /// Each RX channel's ring counts at the last look.
    rings: Vec<Counters>,
    rx_late: [u64; RX_FLOWS],
    rebootstraps: u64,
    next_ns: Option<u64>,
    /// The kernel RX ring source's counts at the last look (dstack #464).
    ring: kring::RingMinute,
}

/// One RX flow's hole counts of a minute (dstack #234): its holes line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HoleCounts {
    /// Samples its channels' rings read as holes (start holes not).
    pub holes: u64,
    /// Samples its channels' rings refused as written late.
    pub written_late: u64,
    /// Its packets past the playout plus the block (`late`).
    pub rx_late: u64,
}

impl Default for RxMinute {
    fn default() -> Self {
        Self::new()
    }
}

impl RxMinute {
    pub const fn new() -> Self {
        RxMinute {
            reordered: [0; RX_FLOWS],
            rings: Vec::new(),
            rx_late: [0; RX_FLOWS],
            rebootstraps: 0,
            next_ns: None,
            ring: kring::RingMinute::new(),
        }
    }

    /// At `now_ns`, a look once [`MINUTE_NS`] has passed (the first only
    /// learns): each slot's cumulative reordered packets from `reordered`.
    /// `Some` with each slot's rise at a look after the first, `None`
    /// otherwise; `first` tells the first look.
    pub fn look(
        &mut self,
        now_ns: u64,
        reordered: impl Fn(usize) -> u64,
    ) -> Option<(bool, [u64; RX_FLOWS])> {
        if self.next_ns.is_some_and(|next| now_ns < next) {
            return None;
        }
        let first = self.next_ns.is_none();
        self.next_ns = Some(now_ns.saturating_add(MINUTE_NS));
        let rose = std::array::from_fn(|slot| {
            let now = reordered(slot);
            let rose = now.saturating_sub(self.reordered[slot]);
            self.reordered[slot] = now;
            rose
        });
        Some((first, rose))
    }

    /// At a look, each RX channel's flow slot now and its ring's
    /// cumulative counts (`rings`), and each slot's cumulative late packets
    /// (`rx_late`): each slot's rise since the last look (kept for the
    /// next). A slot's holes and written-late samples are its channels'
    /// rings' own rises, so a channel routed in brings none of its past;
    /// a count that fell (a ring of a rebuilt device) rises by 0.
    pub fn holes_rose(
        &mut self,
        rings: &[(Option<usize>, Counters)],
        rx_late: impl Fn(usize) -> u64,
    ) -> [HoleCounts; RX_FLOWS] {
        self.rings.resize(rings.len(), Counters::default());
        let mut out = [HoleCounts::default(); RX_FLOWS];
        for (&(slot, now), seen) in rings.iter().zip(self.rings.iter_mut()) {
            if let Some(o) = slot.and_then(|s| out.get_mut(s)) {
                o.holes += now.holes.saturating_sub(seen.holes);
                o.written_late += now.late.saturating_sub(seen.late);
            }
            *seen = now;
        }
        for (slot, (o, seen)) in out.iter_mut().zip(self.rx_late.iter_mut()).enumerate() {
            let now = rx_late(slot);
            o.rx_late = now.saturating_sub(*seen);
            *seen = now;
        }
        out
    }

    /// At a look, the engine's cumulative re-bootstraps `now` (0 without
    /// an engine): their rise since the last look (kept for the next).
    pub fn rebootstraps_rose(&mut self, now: u64) -> u64 {
        let rose = now.saturating_sub(self.rebootstraps);
        self.rebootstraps = now;
        rose
    }

    /// [`RxMinute::look`] on `rx`'s flows: at each look every slot's
    /// minute is taken ([`RxShared::take_minute`]; the first look's only
    /// starts the next minute clean), and each flow's reorders and timing
    /// of the minute logged at INFO with its transmitter, as the loss
    /// watch names it (`device` is read only for a slot with a line).
    /// `rebootstraps` is the engine's cumulative count (`None`: no engine
    /// attached, read as 0), on each holes line as the device's rise.
    pub fn watch(
        &mut self,
        now_ns: u64,
        rx: &RxShared,
        rebootstraps: Option<u64>,
        device: impl Fn(usize) -> Option<String>,
    ) {
        let Some((first, rose)) = self.look(now_ns, |s| rx.lane(s).reordered) else {
            return;
        };
        let rebootstraps = self.rebootstraps_rose(rebootstraps.unwrap_or(0));
        // dstack #464: the kernel ring's minute (its detach at once).
        if let Some(r) = self.ring.rose(rx.kernel_ring())
            && (!first || r.detached)
        {
            kring::log(&r);
        }
        let rings: Vec<_> = rx
            .routes_settled()
            .into_iter()
            .zip(rx.rings().iter())
            .map(|(route, ring)| (route.map(|r| r.flow), ring.counters()))
            .collect();
        let holes = self.holes_rose(&rings, |s| rx.lane(s).late);
        for (slot, (&reordered, holes)) in rose.iter().zip(holes).enumerate() {
            let timing = rx.take_minute(slot);
            let write = rx.take_write_minute(slot);
            if first {
                continue;
            }
            if holes.holes > 0 {
                let (name, source) = transmitter(rx, slot, &device);
                info!(
                    device = %name,
                    source = %source,
                    slot,
                    holes = holes.holes,
                    written_late = holes.written_late,
                    rx_late = holes.rx_late,
                    rebootstraps,
                    "RX holes in the last minute"
                );
            }
            if reordered > 0 {
                let (name, source) = transmitter(rx, slot, &device);
                info!(
                    device = %name,
                    source = %source,
                    slot,
                    reordered,
                    "RX packets reordered on the way in the last minute, not lost: each filled its hole"
                );
            }
            if let (Some(wake), Some(net)) = timing {
                let (name, source) = transmitter(rx, slot, &device);
                info!(
                    device = %name,
                    source = %source,
                    slot,
                    packets = wake.packets,
                    wake_delay_p50_us = wake.p50_us,
                    wake_delay_p99_us = wake.p99_us,
                    wake_delay_p999_us = wake.p999_us,
                    wake_delay_max_us = wake.max_us,
                    write_delay_p999_us = write.map_or(0, |w| w.p999_us),
                    write_delay_max_us = write.map_or(0, |w| w.max_us),
                    network_latency_min_us = net.min_us,
                    network_latency_p99_us = net.p99_us,
                    network_latency_max_us = net.max_us,
                    "RX flow timing in the last minute: the RX thread's wake delay and the measured network latency"
                );
            }
        }
    }
}

/// Slot `slot`'s transmitter as the RX lines name it: its Dante name from
/// `device` and the address its audio came from; `-` for either unknown.
fn transmitter(
    rx: &RxShared,
    slot: usize,
    device: &impl Fn(usize) -> Option<String>,
) -> (String, String) {
    let name = device(slot).map_or_else(|| String::from("-"), |d| named(&d));
    let source = rx
        .source(slot)
        .map_or_else(|| String::from("-"), |s| s.to_string());
    (name, source)
}

#[cfg(test)]
mod tests;
