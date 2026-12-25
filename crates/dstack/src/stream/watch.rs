// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The pump watch (dstack #1, intercom 4.11.2026): once a second, when the
//! engine's pump re-bootstrapped, skipped blocks, overran or wrote a block
//! after the TX thread sent its stamps (dstack #346) in that second,
//! one warning line with the device, the counts that grew, that second's
//! longest block and the pump's timing (B, W, P, D). The pump only counts
//! ([`super::PumpStats`]); this runs on the daemon's tick, never on the
//! real-time pump thread, and never logs per event. A gap in an app's RX or
//! a TX hole in the same second as this line with `rebootstraps` or
//! `missed` grown is the pump falling more than its RX margin
//! (`rx_margin`, W unless the device sets more) behind its block: `missed`
//! blocks are lost on both sides. With
//! `writes_after_send` grown, only the TX side lost: the TX thread sent a block's stamps as
//! silence before the block wrote them (dstack #346): alone, a block that
//! woke between W and the RX margin late (dstack #688: `behind_max_us` over
//! W; its inputs reached the app), or one that woke within W but ended past
//! the TX thread's slack (W, fpp and the TX margin from its due time), with
//! no re-bootstrap; beside a
//! `retime` or `reanchor`, the first block on the new timing landing on
//! stamps already sent; with
//! only `overruns` grown, blocks took longer than their period (an
//! unoptimised converter in a debug build, dstack #1). A gap without the
//! line is the network or the RX/TX path. A pump that owns no channels
//! ([`PumpStats::owns_channels`], dstack #461: dsend's, whose TX thread
//! fills L and R) loses nothing that way: its second is an info line,
//! [`PUMP_NO_LOSS`], with `lost_samples=0` in place of `missed` and
//! `writes_after_send`.
//!
//! The line names the re-bootstraps' causes (`cause`, [`cause_word`]:
//! `late`, `clock_back`, `reanchor`, `retime`, joined by `+`; `none` when
//! only overruns or `writes_after_send` grew) and that second's latest
//! wake (`behind_max_us`, [`super::wake`], dstack #281), split by cause
//! (dstack #354, [`super::split`]): that second's latest sleep return past
//! its target (`oversleep_max_us`: near `behind_max_us`, the scheduler ran
//! the thread late), longest socket drain and most datagrams one drain read
//! (`drain_max_us`, `drain_max_datagrams`) and largest block's thread CPU
//! time (`max_process_cpu_us`, `-` where unmeasured: far under
//! `max_process_us`, the block was not run in its middle) and longest
//! pass with its thread CPU time (`pass_max_us`, `pass_max_cpu_us`,
//! dstack #408: from a pass's clock read to its sleep's ask, so a late
//! wake whose sleep measured no oversleep shows where it lost the time).
//! Before the oversleep stands `runq_wait_max_us` (dstack #526, `-` off
//! Linux): the most time the pump's thread spent ready without a CPU
//! in one of the daemon's ticks. How to read it beside a large oversleep:
//! [`super::split::runq`].
//! Both lines end with that second's worst drain (dstack #526,
//! [`super::split::worst`]): every field from the ONE drain with the
//! longest wall time, never two drains' maxima (`worst_drain_us`,
//! `worst_drain_datagrams`, `worst_drain_slots`, `worst_drain_slot_max`,
//! `worst_drain_capped`, `worst_drain_gap_us`, `worst_drain_read_max_us`,
//! `worst_drain_slow_reads`; [`WorstWords`]).
//! Every
//! [`MINUTE_NS`] the watch also ends the pump's wake minute
//! ([`super::wake::WakeLateness::take_minute`]), which the status shows,
//! and logs one info line ([`REJECTED_LINE`]) when the play-time filter
//! rejected torn clock pairs in that minute (`play_at_rejected`,
//! [`super::app_offset`], dstack #295). A pump whose blocks stop rising
//! while the clock is ready is [`stall`]'s (dstack #440).

use tracing::{info, warn};

use super::app_offset::REJECTED_LINE;
use super::split::runq::RunWait;
use super::split::worst::WorstDrain;
use super::{PumpStats, PumpView, SecondSplit};
use crate::media::late::{EVERY_NS, MINUTE_NS};

/// The text of the pump watch's warning: the line a consumer greps for.
pub const PUMP_WARNING: &str = "engine pump lost or overran blocks this second";

/// The pump watch's line for a pump that owns no channels (dstack #461,
/// [`PumpStats::owns_channels`]: dsend's, whose TX thread fills L and R):
/// its re-bootstrap or overrun loses no audio, so it is an info line that
/// says what was lost (`lost_samples=0`), never `missed` blocks, with
/// [`PUMP_WARNING`]'s timing fields.
pub const PUMP_NO_LOSS: &str =
    "engine pump re-bootstrapped or overran this second: it owns no channels, no audio lost";

/// What grew in the pump's counts since the last look.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Grew {
    /// Times the schedule started again (more than W behind, a clock that
    /// went back, a new epoch, a new device latency).
    pub rebootstraps: u64,
    /// Blocks those re-bootstraps skipped (lost on both sides).
    pub missed: u64,
    /// Blocks that took longer than one period.
    pub overruns: u64,
    /// The re-bootstraps by cause ([`super::Cause`], dstack #281).
    pub late: u64,
    pub clock_back: u64,
    pub reanchor: u64,
    pub retime: u64,
    /// Blocks written after the TX thread sent their stamps as silence
    /// (dstack #346, [`PumpView::writes_after_send`]): lost on the TX
    /// side, with no re-bootstrap.
    pub writes_after_send: u64,
}

/// The causes of the re-bootstraps that grew, as the warning names them:
/// `late`, `clock_back`, `reanchor`, `retime` in that order, joined by `+`;
/// `none` when none grew (only overruns or `writes_after_send`).
pub fn cause_word(grew: &Grew) -> String {
    let words: Vec<&str> = [
        (grew.late, "late"),
        (grew.clock_back, "clock_back"),
        (grew.reanchor, "reanchor"),
        (grew.retime, "retime"),
    ]
    .into_iter()
    .filter(|&(n, _)| n > 0)
    .map(|(_, word)| word)
    .collect();
    if words.is_empty() {
        "none".to_string()
    } else {
        words.join("+")
    }
}

/// A block's thread CPU time as the warning shows it: whole µs, `-` where
/// unmeasured (dstack #354).
pub fn cpu_word(us: Option<u64>) -> String {
    us.map_or_else(|| "-".to_string(), |us| us.to_string())
}

/// A second's worst drain ([`SecondSplit::worst_drain`], dstack #526) as
/// the line's fields show it: numbers in whole µs, `capped` as `true` or
/// `false`, every field `-` in a second with no drain and the gap `-` for
/// the pump's first drain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorstWords {
    pub us: String,
    pub datagrams: String,
    pub slots: String,
    pub slot_max: String,
    pub capped: String,
    pub gap_us: String,
    pub read_max_us: String,
    pub slow_reads: String,
}

impl WorstWords {
    pub fn of(worst: Option<WorstDrain>) -> Self {
        let word = |f: fn(&WorstDrain) -> String| worst.as_ref().map_or_else(|| "-".to_string(), f);
        WorstWords {
            us: word(|w| w.us.to_string()),
            datagrams: word(|w| w.datagrams.to_string()),
            slots: word(|w| w.slots.to_string()),
            slot_max: word(|w| w.slot_max.to_string()),
            capped: word(|w| w.capped.to_string()),
            gap_us: word(|w| cpu_word(w.gap_us)),
            read_max_us: word(|w| w.read_max_us.to_string()),
            slow_reads: word(|w| w.slow_reads.to_string()),
        }
    }
}

/// The watch's memory: the counts at the last look.
#[derive(Debug, Default)]
pub struct PumpWatch {
    seen: Grew,
    next_ns: Option<u64>,
    /// When the pump's wake minute ends next (`None`: the next look starts
    /// one).
    minute_ns: Option<u64>,
    /// The address of the engine's counts at the last watch: another
    /// engine (a later attach) is learnt afresh.
    engine: usize,
    /// The engine's `play_at_rejected` when the minute started.
    rejected: u64,
    /// The pump thread's waits for a CPU, read at every tick (dstack #526).
    runq: RunWait,
}

impl PumpWatch {
    pub const fn new() -> Self {
        PumpWatch {
            seen: Grew {
                rebootstraps: 0,
                missed: 0,
                overruns: 0,
                late: 0,
                clock_back: 0,
                reanchor: 0,
                retime: 0,
                writes_after_send: 0,
            },
            next_ns: None,
            minute_ns: None,
            engine: 0,
            rejected: 0,
            runq: RunWait::new(),
        }
    }

    /// At `now_ns`, a look once [`EVERY_NS`] has passed since the last (the
    /// first only learns the counts): what grew in `view` since then;
    /// `None` between looks and when nothing grew. Counts that went down (a
    /// new engine attached) count as no growth and are learnt.
    pub fn look(&mut self, now_ns: u64, view: &PumpView) -> Option<Grew> {
        self.looked(now_ns, view).flatten()
    }

    /// [`PumpWatch::look`], told apart: `None` between looks, `Some` at a
    /// look (with what grew, if anything reportable did).
    fn looked(&mut self, now_ns: u64, view: &PumpView) -> Option<Option<Grew>> {
        if self.next_ns.is_some_and(|next| now_ns < next) {
            return None;
        }
        let first = self.next_ns.is_none();
        self.next_ns = Some(now_ns.saturating_add(EVERY_NS));
        let now = Grew {
            rebootstraps: view.rebootstraps,
            missed: view.missed,
            overruns: view.overruns,
            late: view.rebootstraps_late,
            clock_back: view.rebootstraps_clock_back,
            reanchor: view.rebootstraps_reanchor,
            retime: view.rebootstraps_retime,
            writes_after_send: view.writes_after_send,
        };
        let seen = std::mem::replace(&mut self.seen, now);
        let grew = Grew {
            rebootstraps: now.rebootstraps.saturating_sub(seen.rebootstraps),
            missed: now.missed.saturating_sub(seen.missed),
            overruns: now.overruns.saturating_sub(seen.overruns),
            late: now.late.saturating_sub(seen.late),
            clock_back: now.clock_back.saturating_sub(seen.clock_back),
            reanchor: now.reanchor.saturating_sub(seen.reanchor),
            retime: now.retime.saturating_sub(seen.retime),
            writes_after_send: now.writes_after_send.saturating_sub(seen.writes_after_send),
        };
        let any = grew.rebootstraps > 0
            || grew.missed > 0
            || grew.overruns > 0
            || grew.writes_after_send > 0;
        Some((any && !first).then_some(grew))
    }

    /// Whether the pump's wake minute ends at this look at `now_ns`: once
    /// [`MINUTE_NS`] has passed since the minute started (the first look
    /// starts one).
    fn minute_ends(&mut self, now_ns: u64) -> bool {
        let ends = self.minute_ns.is_some_and(|end| now_ns >= end);
        if ends || self.minute_ns.is_none() {
            self.minute_ns = Some(now_ns.saturating_add(MINUTE_NS));
        }
        ends
    }

    /// [`PumpWatch::look`] on the engine `stats` of the device `device`
    /// (`None` before an engine is attached: nothing), a growth logged as
    /// one warning ([`PUMP_WARNING`]) whose `max_process_us` is that
    /// second's longest block and `behind_max_us` that second's latest
    /// wake (both taken at every look, a quiet one too; the largest since
    /// the start stay in the pump's view), with the causes of the
    /// re-bootstraps that grew (`cause`, [`cause_word`]). Every
    /// [`MINUTE_NS`] a look ends the pump's wake minute, with one info line
    /// ([`REJECTED_LINE`]) when play-time pairs were rejected in it. Counts from
    /// another engine than the last watch's (a later attach) are only
    /// learnt, as a first look.
    pub fn watch(&mut self, now_ns: u64, device: &str, stats: Option<&PumpStats>) {
        let Some(stats) = stats else { return };
        let engine = std::ptr::from_ref(stats).addr();
        if engine != self.engine {
            self.engine = engine;
            self.next_ns = None;
            self.minute_ns = None;
        }
        let view = stats.view();
        // After the counts: a late wake they hold had its wait before it.
        self.runq
            .read(now_ns, super::split::runq::wait_ns(stats.thread()));
        let Some(grew) = self.looked(now_ns, &view) else {
            return;
        };
        // Every look starts the next second's longest block and latest
        // wake afresh.
        let second_max_us = stats.take_second_max_us();
        let behind_max_us = stats.wakes().take_second_max_us();
        let runq_wait_us = self.runq.take();
        let split: SecondSplit = stats.take_second_split();
        let first_minute = self.minute_ns.is_none();
        if self.minute_ends(now_ns) {
            stats.wakes().take_minute();
            let rejected = view.play_at_rejected.saturating_sub(self.rejected);
            if rejected > 0 {
                info!(
                    device,
                    rejected,
                    total = view.play_at_rejected,
                    "{REJECTED_LINE}"
                );
            }
            self.rejected = view.play_at_rejected;
        } else if first_minute {
            self.rejected = view.play_at_rejected;
        }
        let Some(grew) = grew else {
            return;
        };
        let timing = stats.timing();
        let worst = WorstWords::of(split.worst_drain);
        // A pump that owns no channels (dstack #461) loses no audio: its
        // line says what was lost, 0 samples, never `missed` blocks.
        if !stats.owns_channels() {
            info!(
                device,
                rebootstraps = grew.rebootstraps,
                lost_samples = 0,
                overruns = grew.overruns,
                max_process_us = second_max_us,
                media = view.media,
                block = timing.block,
                margin = timing.margin,
                rx_margin = timing.rx_margin,
                playout = timing.playout,
                offset = timing.offset(),
                cause = %cause_word(&grew),
                behind_max_us,
                runq_wait_max_us = %cpu_word(runq_wait_us),
                oversleep_max_us = split.oversleep_us,
                drain_max_us = split.drain_us,
                drain_max_datagrams = split.drain_datagrams,
                max_process_cpu_us = %cpu_word(split.process_cpu_us),
                pass_max_us = split.pass_us,
                pass_max_cpu_us = %cpu_word(split.pass_cpu_us),
                worst_drain_us = %worst.us,
                worst_drain_datagrams = %worst.datagrams,
                worst_drain_slots = %worst.slots,
                worst_drain_slot_max = %worst.slot_max,
                worst_drain_capped = %worst.capped,
                worst_drain_gap_us = %worst.gap_us,
                worst_drain_read_max_us = %worst.read_max_us,
                worst_drain_slow_reads = %worst.slow_reads,
                "{PUMP_NO_LOSS}"
            );
            return;
        }
        warn!(
            device,
            rebootstraps = grew.rebootstraps,
            missed = grew.missed,
            overruns = grew.overruns,
            writes_after_send = grew.writes_after_send,
            max_process_us = second_max_us,
            media = view.media,
            block = timing.block,
            margin = timing.margin,
            rx_margin = timing.rx_margin,
            playout = timing.playout,
            offset = timing.offset(),
            cause = %cause_word(&grew),
            behind_max_us,
            runq_wait_max_us = %cpu_word(runq_wait_us),
            oversleep_max_us = split.oversleep_us,
            drain_max_us = split.drain_us,
            drain_max_datagrams = split.drain_datagrams,
            max_process_cpu_us = %cpu_word(split.process_cpu_us),
            pass_max_us = split.pass_us,
            pass_max_cpu_us = %cpu_word(split.pass_cpu_us),
            worst_drain_us = %worst.us,
            worst_drain_datagrams = %worst.datagrams,
            worst_drain_slots = %worst.slots,
            worst_drain_slot_max = %worst.slot_max,
            worst_drain_capped = %worst.capped,
            worst_drain_gap_us = %worst.gap_us,
            worst_drain_read_max_us = %worst.read_max_us,
            worst_drain_slow_reads = %worst.slow_reads,
            "{PUMP_WARNING}"
        );
    }
}

pub mod stall;

#[cfg(test)]
mod tests;
