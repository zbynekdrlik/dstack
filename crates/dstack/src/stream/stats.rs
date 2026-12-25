// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The pump's counts ([`PumpStats`]) and the numbers its view gives the
//! engine's status and the device's control socket ([`PumpView`]): written
//! by the pump's thread, read by the control side. Moved out of the
//! pump's module unchanged (dstack #346), so the pump itself stays under
//! its size budget.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use dstack_audio_io::StreamStats;
use dstack_audio_io::hist::{HistSnapshot, StreamHists};
use dstack_audio_io::telemetry::period_ns;

use super::split::Peak;
use super::split::worst::{WorstDrain, WorstDrains};
use super::wake::{self, WakeLateness};
use super::{Cause, Due, Map, Timing};
use crate::media::tx::ns_of;

/// The pump's counts: written by its thread, read by the engine's control
/// thread and the device's control socket.
pub struct PumpStats {
    pub(super) frames: u32,
    /// D and P, samples: the pump's timing, moved when the device latency
    /// changes ([`PumpStats::retimed`]).
    pub(super) offset: AtomicU64,
    pub(super) playout: AtomicU64,
    /// W, samples: fixed for the pump's life (a new latency moves P and D).
    pub(super) margin: u64,
    pub(super) rx_margin: u64,
    /// The pump leads ([`Timing::leads`], dstack #476) under (a)
    /// ([`Timing::network`]): fixed for its life (a new latency moves H with
    /// P).
    pub(super) leads: bool,
    pub(super) network: u64,
    /// One block's period, ns: a block longer than this is an overrun.
    pub(super) period_ns: u64,
    /// The last step was on the media clock (not free pacing).
    pub(super) media: AtomicBool,
    pub(super) running: AtomicBool,
    pub(super) faulted: AtomicBool,
    pub(super) blocks: AtomicU64,
    pub(super) late: AtomicU64,
    pub(super) missed: AtomicU64,
    pub(super) overruns: AtomicU64,
    /// The re-bootstraps by [`Cause`] (dstack #281); their sum is the
    /// total, so a reader's total and causes always agree.
    pub(super) rebootstraps_late: AtomicU64,
    pub(super) rebootstraps_clock_back: AtomicU64,
    pub(super) rebootstraps_reanchor: AtomicU64,
    pub(super) rebootstraps_retime: AtomicU64,
    /// The sample rate, Hz: a lateness in samples as ns.
    pub(super) rate: u32,
    /// How late the pump woke ([`wake`], dstack #281).
    pub(super) wakes: WakeLateness,
    /// The longest block since the start and since the pump watch's last
    /// look, ns ([`PumpStats::take_second_max_us`]; dstack #1: the watch's
    /// line reports that second's, not the longest since the start).
    pub(super) process_ns: Peak,
    /// The faulting block's own time; stored before `faulted`.
    pub(super) fault_ns: AtomicU64,
    pub(super) fault: Mutex<Option<String>>,
    pub(super) hists: StreamHists,
    /// Pair reads the play-time filter rejected ([`app_offset`], dstack
    /// #295).
    pub(super) play_at_rejected: AtomicU64,
    /// Blocks whose play time moved over [`super::play_at::STEP_NS`] off their
    /// media time, and the largest deviation, ns (dstack #305).
    pub(super) play_at_steps: AtomicU64,
    pub(super) play_at_max_dev_ns: AtomicU64,
    /// Blocks with an output the TX thread had already sent as silence
    /// (dstack #346, [`PumpView::writes_after_send`]).
    pub(super) writes_after_send: AtomicU64,
    /// The pump's lost time split by cause (dstack #354, [`super::split`]):
    /// the sleep's oversleep, each drain's time and datagrams, each block's
    /// thread CPU time (measured once any block's was).
    pub(super) oversleep_ns: Peak,
    pub(super) drain_ns: Peak,
    pub(super) drain_datagrams: Peak,
    /// Each second's worst drain, all its fields from that one drain
    /// (dstack #526, [`super::split::worst`]).
    pub(super) worst_drain: WorstDrains,
    pub(super) process_cpu_ns: Peak,
    pub(super) cpu_measured: AtomicBool,
    /// Each pass's wall time, from its clock read to the next sleep's ask
    /// (every block and drain it ran and the time between them), with its
    /// own thread CPU time, one word a pass ([`pass_word`], dstack #408):
    /// the peak is the longest pass and that pass's CPU time.
    pub(super) pass: Peak,
    /// The pump reads or writes any channel ([`PumpStats::for_map`], dstack
    /// #461): a pump with none (dsend's, whose TX thread fills L and R, on a
    /// device with no RX channel) loses no audio when it re-bootstraps.
    pub(super) owns_channels: bool,
    /// The pump thread's id ([`super::split::runq::thread`], dstack #526),
    /// 0 before it started: whose waits for a CPU the pump watch reads.
    pub(super) thread: AtomicU32,
}

/// That second's peaks of the lost time's split (dstack #354): the pump
/// watch takes them once a second, for its line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SecondSplit {
    /// The largest return of a sleep past its target, whole µs.
    pub oversleep_us: u64,
    /// The longest drain, whole µs, and the most datagrams one drain read.
    pub drain_us: u64,
    pub drain_datagrams: u64,
    /// The largest block's thread CPU time, whole µs (`None` where
    /// unmeasured: off Linux and Windows x86_64).
    pub process_cpu_us: Option<u64>,
    /// The longest pass, whole µs (from its clock read to its sleep's ask,
    /// dstack #408), and its thread CPU time's peak (`None`: unmeasured).
    pub pass_us: u64,
    pub pass_cpu_us: Option<u64>,
    /// The second's drain with the longest wall time, every field from
    /// that drain (dstack #526; `None`: no drain that second).
    pub worst_drain: Option<WorstDrain>,
}

/// The pump's numbers for the device's control socket (numbers only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PumpView {
    /// On the media clock (not free pacing).
    pub media: bool,
    /// D, samples: B + P + W, less the hand-off lead H when the pump
    /// leads (dstack #476).
    pub offset: u64,
    /// P, samples.
    pub playout: u64,
    pub blocks: u64,
    pub late: u64,
    /// Blocks skipped by re-bootstraps.
    pub missed: u64,
    /// Blocks longer than one period.
    pub overruns: u64,
    pub rebootstraps: u64,
    /// The longest block, whole µs.
    pub max_process_us: u64,
    /// The re-bootstraps by [`Cause`] (dstack #281): they add up to
    /// `rebootstraps`.
    pub rebootstraps_late: u64,
    pub rebootstraps_clock_back: u64,
    pub rebootstraps_reanchor: u64,
    pub rebootstraps_retime: u64,
    /// The latest wake since the start, whole µs: how far behind its due
    /// time the oldest block it found due was ([`wake`]).
    pub wake_behind_max_us: u64,
    /// The last whole minute's latest wake, whole µs (`None` before the
    /// pump watch took a minute).
    pub wake_behind_minute_max_us: Option<u64>,
    /// Pair reads of the media and the app's clock that the play-time
    /// filter rejected as torn ([`super::app_offset`], dstack #295).
    pub play_at_rejected: u64,
    /// Blocks whose play time moved more than [`super::play_at::STEP_NS`]
    /// off the media time since the block before ([`super::play_at`],
    /// dstack #305).
    pub play_at_steps: u64,
    /// The largest such deviation since the start, whole µs.
    pub play_at_max_dev_us: u64,
    /// Blocks with an output the TX thread had already sent as silence
    /// (dstack #346): it read some of the block's stamps before the block
    /// wrote them ([`crate::media::ring::Ring::put_at`]), so they went out
    /// as its lane's `holes`, whatever the cause. Most often a block that woke within W
    /// (no re-bootstrap, no skipped block) but ended past W + fpp + the TX
    /// margin of its due time; on a device with both directions also a block
    /// woken later than W (dstack #688); and the first block after a lower device
    /// latency (a smaller D) or a re-anchor, landing on stamps already
    /// sent.
    pub writes_after_send: u64,
    /// The lost time split by cause since the start (dstack #354,
    /// [`super::split`]): the largest return of a sleep past its target,
    /// whole µs (a late wake with this near its `wake_behind` was the
    /// scheduler's) ...
    pub oversleep_max_us: u64,
    /// ... the longest socket drain before a block, whole µs, and the most
    /// datagrams one drain read (0 while the pump writes no RX ring) ...
    pub drain_max_us: u64,
    pub drain_max_datagrams: u64,
    /// ... and the largest block's thread CPU time, whole µs, beside
    /// `max_process_us` (its wall time): a block far longer than its CPU
    /// time was not run in its middle; one near its CPU time still may not
    /// have worked (host steal and interrupts count as the thread's on
    /// kernels that do not split them, [`super::split`]). `None` where
    /// unmeasured (off Linux and Windows x86_64).
    pub max_process_cpu_us: Option<u64>,
    /// The longest pass since the start, whole µs: from the pass's clock
    /// read to its sleep's ask, every block and drain in it and the time
    /// between them (dstack #408). A late wake whose sleep measured no
    /// oversleep (asked for a time already past) with this near its
    /// `wake_behind` lost the time in the pass before it ...
    pub pass_max_us: u64,
    /// ... and the largest pass's thread CPU time, whole µs: far under
    /// `pass_max_us`, the thread was not run in that pass. `None` where
    /// unmeasured.
    pub pass_max_cpu_us: Option<u64>,
}

impl PumpStats {
    /// The counts of a pump with `timing` at `rate` Hz; the histograms are
    /// sized for one block at the rate (allocated here, before the thread).
    pub fn new(timing: Timing, rate: u32) -> Self {
        let frames = u32::try_from(timing.block).unwrap_or(u32::MAX);
        let period = period_ns(frames, f64::from(rate.max(1)));
        PumpStats {
            frames,
            offset: AtomicU64::new(timing.offset()),
            playout: AtomicU64::new(timing.playout),
            margin: timing.margin,
            rx_margin: timing.rx_margin,
            leads: timing.leads,
            network: timing.network,
            period_ns: period,
            media: AtomicBool::new(false),
            running: AtomicBool::new(false),
            faulted: AtomicBool::new(false),
            blocks: AtomicU64::new(0),
            late: AtomicU64::new(0),
            missed: AtomicU64::new(0),
            overruns: AtomicU64::new(0),
            rebootstraps_late: AtomicU64::new(0),
            rebootstraps_clock_back: AtomicU64::new(0),
            rebootstraps_reanchor: AtomicU64::new(0),
            rebootstraps_retime: AtomicU64::new(0),
            rate,
            wakes: WakeLateness::new(),
            process_ns: Peak::default(),
            fault_ns: AtomicU64::new(0),
            fault: Mutex::new(None),
            hists: StreamHists::new(period),
            play_at_rejected: AtomicU64::new(0),
            play_at_steps: AtomicU64::new(0),
            play_at_max_dev_ns: AtomicU64::new(0),
            writes_after_send: AtomicU64::new(0),
            oversleep_ns: Peak::default(),
            drain_ns: Peak::default(),
            drain_datagrams: Peak::default(),
            worst_drain: WorstDrains::default(),
            process_cpu_ns: Peak::default(),
            cpu_measured: AtomicBool::new(false),
            pass: Peak::default(),
            owns_channels: true,
            thread: AtomicU32::new(0),
        }
    }

    /// These counts for a pump on `map` of a device with `device_rx` RX
    /// channels (dstack #461): whether it owns any channel, an RX channel it
    /// reads or a TX channel it writes for the app, or any RX channel of the
    /// device (in the normal profile the pump writes the RX rings, which
    /// another reader may use). A pump built with [`PumpStats::new`] alone
    /// owns channels.
    pub fn for_map(self, map: &Map, device_rx: usize) -> Self {
        PumpStats {
            owns_channels: !map.rx.is_empty() || !map.tx.is_empty() || device_rx > 0,
            ..self
        }
    }

    /// Whether the pump reads or writes any channel of the app
    /// ([`PumpStats::for_map`]): its re-bootstrap then loses audio.
    pub fn owns_channels(&self) -> bool {
        self.owns_channels
    }

    /// The calling thread is the pump's (once, at its start; dstack #526).
    pub(crate) fn on_this_thread(&self) {
        self.thread
            .store(super::split::runq::thread(), Ordering::Relaxed);
    }

    /// The pump thread's id, 0 before it started (dstack #526).
    pub(crate) fn thread(&self) -> u32 {
        self.thread.load(Ordering::Relaxed)
    }

    /// One block's own time (the pump thread): counted, the longest kept
    /// (since the start and since the watch's last look), its histogram,
    /// an overrun when longer than one period.
    pub(super) fn record(&self, took_ns: u64) {
        self.blocks.fetch_add(1, Ordering::Relaxed);
        self.process_ns.record(took_ns);
        self.hists.process.record(took_ns);
        if took_ns > self.period_ns {
            self.overruns.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The longest block since the last call, whole µs, and a fresh start
    /// for the next (the pump watch, once a second).
    pub(crate) fn take_second_max_us(&self) -> u64 {
        self.process_ns.take_second() / 1_000
    }

    /// A block's own thread CPU time, ns (the pump thread; dstack #354).
    pub(crate) fn record_cpu(&self, cpu_ns: u64) {
        self.process_cpu_ns.record(cpu_ns);
        self.cpu_measured.store(true, Ordering::Relaxed);
    }

    /// A pass that took `wall_ns` from its clock read to its sleep's ask
    /// and `cpu_ns` of the thread's CPU time (`None`: unmeasured), the
    /// pump thread (dstack #408): a pass far longer than its CPU time was
    /// not run between its blocks, where no block's peak sees it.
    pub(crate) fn passed(&self, wall_ns: u64, cpu_ns: Option<u64>) {
        self.pass.record(pass_word(wall_ns, cpu_ns));
    }

    /// A sleep that returned `ns` past its target (the pump thread; dstack
    /// #354).
    pub(crate) fn overslept(&self, ns: u64) {
        self.oversleep_ns.record(ns);
    }

    /// The pump thread slept until media time `target_ns`, reading the
    /// media clock just before the sleep (`asked_ns`) and just after it
    /// returned (`woke_ns`; `None`: not read), with the clock's epoch
    /// unchanged across it (`same_epoch`; a new epoch moved the clock):
    /// how late it returned is recorded ([`super::split::oversleep_ns`],
    /// dstack #354) and returned, ns, for the wake after it (dstack #370,
    /// [`super::Pump::slept`]). A sleep asked for a time already past
    /// records nothing (its lateness is the blocks' and drains' before
    /// it): `None`, as for a clock not read or a new epoch.
    pub fn slept(
        &self,
        target_ns: u64,
        asked_ns: Option<u64>,
        woke_ns: Option<u64>,
        same_epoch: bool,
    ) -> Option<u64> {
        let (Some(asked), Some(woke), true) = (asked_ns, woke_ns, same_epoch) else {
            return None;
        };
        let late = super::split::oversleep_ns(target_ns, asked, woke)?;
        self.overslept(late);
        Some(late)
    }

    /// A socket drain before a block that took `ns` and read `datagrams`
    /// (the pump thread; dstack #354).
    pub(crate) fn drained(&self, ns: u64, datagrams: u64) {
        self.drain_ns.record(ns);
        self.drain_datagrams.record(datagrams);
    }

    /// That second's split of the lost time since the last call, and a
    /// fresh start for the next (the pump watch, once a second; dstack
    /// #354).
    pub(crate) fn take_second_split(&self) -> SecondSplit {
        let cpu = self.process_cpu_ns.take_second() / 1_000;
        let pass = self.pass.take_second();
        SecondSplit {
            oversleep_us: self.oversleep_ns.take_second() / 1_000,
            drain_us: self.drain_ns.take_second() / 1_000,
            drain_datagrams: self.drain_datagrams.take_second(),
            process_cpu_us: self.cpu_measured.load(Ordering::Relaxed).then_some(cpu),
            pass_us: pass_wall_us(pass),
            pass_cpu_us: pass_cpu_us(pass),
            worst_drain: self.worst_drain.take().map(WorstDrain::from),
        }
    }

    /// The pump plays at `timing` now (its W unchanged).
    pub(super) fn retimed(&self, timing: Timing) {
        self.offset.store(timing.offset(), Ordering::Relaxed);
        self.playout.store(timing.playout, Ordering::Relaxed);
    }

    /// A re-bootstrap for `cause` that skipped `skipped` blocks: counted
    /// in its cause's count (the total is their sum).
    ///
    /// The cause is counted FIRST and `missed` is added with `Release`
    /// (dstack #332): a reader that loads `missed` with `Acquire` before
    /// the causes ([`PumpStats::view`]) never sees skipped blocks whose
    /// cause is not counted yet.
    pub(crate) fn rebootstrapped(&self, skipped: u64, cause: Cause) {
        let by_cause = match cause {
            Cause::Late => &self.rebootstraps_late,
            Cause::ClockBack => &self.rebootstraps_clock_back,
            Cause::Reanchor => &self.rebootstraps_reanchor,
            Cause::Retime => &self.rebootstraps_retime,
        };
        by_cause.fetch_add(1, Ordering::Relaxed);
        self.missed.fetch_add(skipped, Ordering::Release);
    }

    /// A wake on the media clock whose first due answer was `due`, `behind`
    /// samples after the oldest due block's time (the pump thread): a run
    /// or a re-bootstrap for lateness is recorded as the wake's lateness
    /// (late from one block behind, as [`Blocks::next`] counts it), with
    /// how late the sleep before it returned (`oversleep_ns`, `None`:
    /// unmeasured; dstack #370); a wait (nothing due yet) or a clock gone
    /// back is no lateness.
    pub(super) fn woke(&self, behind: u64, due: Due, oversleep_ns: Option<u64>) {
        let rebootstrap = match due {
            Due::Run { .. } => false,
            Due::Rebootstrap {
                cause: Cause::Late, ..
            } => true,
            Due::Wait { .. } | Due::Rebootstrap { .. } => return,
        };
        let late = behind >= u64::from(self.frames);
        self.wakes.record(
            ns_of(behind, self.rate),
            late,
            rebootstrap,
            oversleep_ns,
            wake::unix_ms_now,
        );
    }

    /// A block with an output the TX thread had already sent as silence
    /// (the pump thread; dstack #346, [`PumpView::writes_after_send`]).
    pub(crate) fn wrote_after_send(&self) {
        self.writes_after_send.fetch_add(1, Ordering::Relaxed);
    }

    /// How late the pump woke: the buckets, the recent late wakes
    /// ([`WakeLateness`]).
    pub fn wakes(&self) -> &WakeLateness {
        &self.wakes
    }

    /// The processor panicked in a block of `took_ns`: its message and its
    /// time, then the flag (a reader that sees the fault sees both).
    pub(super) fn fault(&self, message: String, took_ns: u64) {
        *self.fault.lock().unwrap_or_else(PoisonError::into_inner) = Some(message);
        self.fault_ns.store(took_ns.max(1), Ordering::Release);
        self.faulted.store(true, Ordering::Release);
    }

    /// The pump as a stream: frames B, callbacks the blocks, late, missed
    /// the skipped blocks, overruns, resets the re-bootstraps; no card, so
    /// no reopen.
    pub fn stream_stats(&self) -> StreamStats {
        let faulted = self.faulted.load(Ordering::Acquire);
        StreamStats {
            frames: self.frames,
            callbacks: self.blocks.load(Ordering::Relaxed),
            late: self.late.load(Ordering::Relaxed),
            missed: self.missed.load(Ordering::Acquire),
            overruns: self.overruns.load(Ordering::Relaxed),
            resets: self.view().rebootstraps,
            faulted,
            running: self.running.load(Ordering::Acquire),
            max_process_ns: self.process_ns.max(),
            fault: self
                .fault
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            last_reopen_us: 0,
            // Read after `faulted`, which is stored after it.
            fault_callback_ns: self.fault_ns.load(Ordering::Acquire),
        }
    }

    /// The stream histograms since the start: the interval between two
    /// blocks' starts and each block's own time.
    pub fn histograms(&self) -> HistSnapshot {
        self.hists.snapshot()
    }

    /// The pump's timing now: B, W and the lead's switch (fixed) and P
    /// (moved with the device latency, H with it); one load, so
    /// B + P + W - H is always a D the pump had.
    pub fn timing(&self) -> Timing {
        Timing {
            block: u64::from(self.frames),
            playout: self.playout.load(Ordering::Relaxed),
            margin: self.margin,
            rx_margin: self.rx_margin,
            leads: self.leads,
            network: self.network,
        }
    }

    /// Marks the pump running, as [`super::spawn`] does (a watch test's
    /// pump without a thread).
    #[cfg(test)]
    pub(crate) fn mark_running(&self) {
        self.running.store(true, Ordering::Release);
    }

    /// The numbers the device's control socket shows.
    pub fn view(&self) -> PumpView {
        // `missed` first, with Acquire: every cause counted before those
        // blocks is visible below (dstack #332, [`PumpStats::rebootstrapped`]).
        let missed = self.missed.load(Ordering::Acquire);
        let late = self.rebootstraps_late.load(Ordering::Relaxed);
        let clock_back = self.rebootstraps_clock_back.load(Ordering::Relaxed);
        let reanchor = self.rebootstraps_reanchor.load(Ordering::Relaxed);
        let retime = self.rebootstraps_retime.load(Ordering::Relaxed);
        PumpView {
            media: self.media.load(Ordering::Relaxed),
            offset: self.offset.load(Ordering::Relaxed),
            playout: self.playout.load(Ordering::Relaxed),
            blocks: self.blocks.load(Ordering::Relaxed),
            late: self.late.load(Ordering::Relaxed),
            missed,
            overruns: self.overruns.load(Ordering::Relaxed),
            rebootstraps: late + clock_back + reanchor + retime,
            max_process_us: self.process_ns.max() / 1_000,
            rebootstraps_late: late,
            rebootstraps_clock_back: clock_back,
            rebootstraps_reanchor: reanchor,
            rebootstraps_retime: retime,
            wake_behind_max_us: self.wakes.max_us(),
            wake_behind_minute_max_us: self.wakes.minute_max_us(),
            play_at_rejected: self.play_at_rejected.load(Ordering::Relaxed),
            play_at_steps: self.play_at_steps.load(Ordering::Relaxed),
            play_at_max_dev_us: self.play_at_max_dev_ns.load(Ordering::Relaxed) / 1_000,
            writes_after_send: self.writes_after_send.load(Ordering::Relaxed),
            oversleep_max_us: self.oversleep_ns.max() / 1_000,
            drain_max_us: self.drain_ns.max() / 1_000,
            drain_max_datagrams: self.drain_datagrams.max(),
            max_process_cpu_us: self
                .cpu_measured
                .load(Ordering::Relaxed)
                .then(|| self.process_cpu_ns.max() / 1_000),
            pass_max_us: pass_wall_us(self.pass.max()),
            pass_max_cpu_us: pass_cpu_us(self.pass.max()),
        }
    }
}

/// The largest whole µs a half of a pass word holds.
const PASS_HALF_MAX: u64 = 0xffff_fffe;

/// A pass's peak word (dstack #408): its wall time in whole µs in the high
/// half, its own thread CPU time in whole µs plus 1 in the low half (0:
/// unmeasured), each capped at [`PASS_HALF_MAX`]. One `fetch_max` on it
/// keeps the longest pass with that pass's CPU time, never another
/// pass's; a tie on the wall time keeps the larger CPU time.
pub(super) fn pass_word(wall_ns: u64, cpu_ns: Option<u64>) -> u64 {
    let wall = (wall_ns / 1_000).min(PASS_HALF_MAX);
    let cpu = cpu_ns.map_or(0, |ns| (ns / 1_000).min(PASS_HALF_MAX) + 1);
    // The halves are disjoint: a sum, not an `|` (whose `^` mutant gives
    // the same word).
    (wall << 32) + cpu
}

/// A pass word's wall time, whole µs.
pub(super) fn pass_wall_us(word: u64) -> u64 {
    word >> 32
}

/// A pass word's CPU time, whole µs; `None` when unmeasured.
pub(super) fn pass_cpu_us(word: u64) -> Option<u64> {
    (word & 0xffff_ffff).checked_sub(1)
}
