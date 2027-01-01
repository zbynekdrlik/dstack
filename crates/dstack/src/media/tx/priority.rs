// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The media threads' scheduling: what each asks ([`take_priority`], by its
//! timing profile on this OS), what it got ([`priority_outcome`]), MMCSS on
//! Windows ([`join_mmcss`]), and a device's record of it ([`Scheduling`],
//! dstack #281): each engine thread's outcome and MMCSS task index, which
//! the status shows (`engine.threads[]`), so an app can tell a pump that
//! MMCSS dropped from one that was starved; and on Linux the pump's and
//! the TX thread's short EEVDF slice ([`slice`], dstack #302).

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU64, Ordering};

use tracing::{info, warn};

use super::TX_PRIORITY;
use crate::clock::{Os, ThreadPriority};

// Off Linux no thread asks a slice: the decision is built (and tested) on
// every OS, called only by the Linux glue.
mod lift;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod slice;
pub use lift::{LIFTED, lift_above_lent};
pub use slice::{SHORT_SLICE_NS, Slice, SliceRequest};

/// What a media thread got of the priority its profile asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// Real-time priority, as asked: `SCHED_FIFO` on Linux, the real-time
    /// profile's thread priority on Windows (also the main audio's where
    /// MMCSS is off, dstack #694).
    Granted,
    /// THREAD_PRIORITY_HIGHEST, as the normal profile asks on Windows
    /// (dstack #90), outside MMCSS (it refused, or raised nothing: dstack
    /// #461), read back as asked.
    Highest,
    /// The normal profile on Windows in MMCSS "Pro Audio" at
    /// AVRT_PRIORITY_HIGH (dstack #1), HIGHEST beneath it.
    Mmcss,
    /// In MMCSS "Pro Audio", but AVRT_PRIORITY_HIGH refused: the task's
    /// default priority (dstack #281).
    MmcssPriorityRefused,
    /// Normal priority, as the normal profile asks elsewhere (dlink on
    /// Linux).
    Normal,
    /// A raised priority asked and refused, or read back under the level
    /// asked (dstack #461: lost after a join MMCSS raised nothing for): the
    /// thread runs under it (its read-back in the record).
    Refused,
}

impl Priority {
    /// Every outcome, in the order of [`Priority::code`].
    const ALL: [Priority; 6] = [
        Priority::Granted,
        Priority::Highest,
        Priority::Mmcss,
        Priority::MmcssPriorityRefused,
        Priority::Normal,
        Priority::Refused,
    ];

    /// The outcome's code in a [`Scheduling`] slot, 1 to 6 (0: not
    /// started).
    fn code(self) -> u64 {
        match self {
            Priority::Granted => 1,
            Priority::Highest => 2,
            Priority::Mmcss => 3,
            Priority::MmcssPriorityRefused => 4,
            Priority::Normal => 5,
            Priority::Refused => 6,
        }
    }

    /// The outcome of `code` ([`Priority::code`]); `None` for 0 (not
    /// started) and anything else.
    fn of_code(code: u64) -> Option<Priority> {
        Priority::ALL.into_iter().find(|p| p.code() == code)
    }

    /// The status word on `os`: `sched_fifo` (a real-time grant on Linux;
    /// `realtime` on Windows, where it is a thread priority, not a
    /// scheduler), `highest`, `mmcss_high`, `mmcss_joined_priority_refused`,
    /// `normal`, `refused`.
    pub fn word(self, os: Os) -> &'static str {
        match (self, os) {
            (Priority::Granted, Os::Other) => "sched_fifo",
            (Priority::Granted, Os::Windows) => "realtime",
            (Priority::Highest, _) => "highest",
            (Priority::Mmcss, _) => "mmcss_high",
            (Priority::MmcssPriorityRefused, _) => "mmcss_joined_priority_refused",
            (Priority::Normal, _) => "normal",
            (Priority::Refused, _) => "refused",
        }
    }
}

/// What a thread's MMCSS join gave ([`mmcss_of`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mmcss {
    /// Not in MMCSS: not asked, the join refused, or MMCSS raised nothing
    /// (dstack #461, [`joined_task`]).
    Out,
    /// In "Pro Audio" at AVRT_PRIORITY_HIGH.
    High,
    /// In "Pro Audio", AVRT_PRIORITY_HIGH refused.
    PriorityRefused,
}

/// The task index MMCSS answers when it is absent (dstack #461: FOH with
/// `mmcss.sys` disabled): `AvSetMmThreadCharacteristicsW` still returns a
/// handle, with this index, and raises nothing.
pub const NO_MMCSS_TASK: u32 = u32::MAX;

/// MMCSS's task index of a thread whose join answered `joined` and whose
/// priority read back `read` right after it ([`thread_priority`]), when
/// the thread is in MMCSS; `None` when it is not (dstack #461): the join
/// refused, the index is [`NO_MMCSS_TASK`], or the read-back is not above
/// THREAD_PRIORITY_HIGHEST (a joined thread reads its MMCSS level, 18 to
/// 19 in a BelowNormal process on resolume-snv, 20.11.2026). With no
/// read-back (off Windows, or the read failed) the index alone decides.
pub fn joined_task(joined: &Result<u32, MmcssError>, read: Option<i32>) -> Option<u32> {
    match joined {
        Ok(index) | Err(MmcssError::Priority { index, .. })
            if *index != NO_MMCSS_TASK && read.is_none_or(|level| level > WINDOWS_HIGHEST) =>
        {
            Some(*index)
        }
        _ => None,
    }
}

/// What [`join_mmcss`]'s answer `joined` and the priority read back after
/// it (`read`, [`joined_task`]) mean for the thread, and MMCSS's task
/// index when it is in MMCSS.
pub(crate) fn mmcss_of(
    joined: &Result<u32, MmcssError>,
    read: Option<i32>,
) -> (Mmcss, Option<u32>) {
    match (joined_task(joined, read), joined) {
        (None, _) => (Mmcss::Out, None),
        (Some(index), Ok(_)) => (Mmcss::High, Some(index)),
        (Some(index), Err(_)) => (Mmcss::PriorityRefused, Some(index)),
    }
}

/// Whether a thread whose ask answered `granted` holds Windows' level
/// `wanted` by its read-back `read` (dstack #461): the read-back at least
/// the level asked; with nothing wanted or nothing read, the ask's answer.
pub(crate) fn held(granted: bool, wanted: Option<i32>, read: Option<i32>) -> bool {
    granted && !matches!((wanted, read), (Some(w), Some(r)) if r < w)
}

/// The outcome for a thread that asked `asked`, whose ask succeeded
/// (`granted`) and whose MMCSS join gave `mmcss` (asked only with
/// [`ThreadPriority::Highest`], [`wants_mmcss`]).
pub(crate) fn priority_outcome(asked: ThreadPriority, granted: bool, mmcss: Mmcss) -> Priority {
    match (asked, granted, mmcss) {
        (ThreadPriority::Normal, _, _) => Priority::Normal,
        (ThreadPriority::Realtime, true, _) => Priority::Granted,
        (ThreadPriority::Highest, _, Mmcss::High) => Priority::Mmcss,
        (ThreadPriority::Highest, _, Mmcss::PriorityRefused) => Priority::MmcssPriorityRefused,
        (ThreadPriority::Highest, true, Mmcss::Out) => Priority::Highest,
        (_, false, _) => Priority::Refused,
    }
}

/// Whether a media thread that asks `asked` also joins MMCSS "Pro Audio"
/// (dstack #1, songplayer #285): the normal profile on Windows
/// ([`ThreadPriority::Highest`]). Its THREAD_PRIORITY_HIGHEST is base 10 in
/// the app's normal class, under an app's own MMCSS audio threads (the
/// realtime band), which left SongPlayer's pump off the CPU for 22 to 41 ms
/// under load (pump misses: silence in the in-ears). MMCSS asks no
/// privilege and keeps its share of the CPU for the rest of the system.
/// The real-time profile (dasio, iemmixer) is above MMCSS already.
pub(crate) fn wants_mmcss(asked: ThreadPriority) -> bool {
    asked == ThreadPriority::Highest
}

/// A device's media threads whose scheduling [`Scheduling`] keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaThread {
    /// The engine's pump (`crate::stream`).
    Pump,
    /// The TX thread.
    Tx,
    /// The TX thread's relay (the bounded escape, dstack #141).
    TxRelay,
    /// The RX thread.
    Rx,
}

impl MediaThread {
    /// Every thread, in the status's order.
    pub const ALL: [MediaThread; 4] = [
        MediaThread::Pump,
        MediaThread::Tx,
        MediaThread::TxRelay,
        MediaThread::Rx,
    ];

    /// Its status word: `pump`, `tx`, `tx_relay`, `rx`.
    pub fn word(self) -> &'static str {
        match self {
            MediaThread::Pump => "pump",
            MediaThread::Tx => "tx",
            MediaThread::TxRelay => "tx_relay",
            MediaThread::Rx => "rx",
        }
    }

    /// Its name in the log lines.
    fn log_name(self) -> &'static str {
        match self {
            MediaThread::Pump => "engine pump",
            MediaThread::Tx => "TX thread",
            MediaThread::TxRelay => "TX relay thread",
            MediaThread::Rx => "RX thread",
        }
    }

    /// Its slot in a [`Scheduling`].
    fn slot(self) -> usize {
        match self {
            MediaThread::Pump => 0,
            MediaThread::Tx => 1,
            MediaThread::TxRelay => 2,
            MediaThread::Rx => 3,
        }
    }
}

/// One thread's scheduling as a [`Scheduling`] keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scheduled {
    pub thread: MediaThread,
    pub outcome: Priority,
    /// MMCSS's task index, when the thread joined MMCSS.
    pub mmcss_task: Option<u32>,
    /// The thread's priority as Windows read it back (`GetThreadPriority`,
    /// dstack #461): the level within its process's class, or its MMCSS
    /// level in MMCSS; `None` where it was not read (off Windows).
    pub priority: Option<i32>,
    /// What its short-slice request gave (dstack #302, Linux).
    pub slice: Slice,
    /// Its slice as Linux read it back after the request
    /// (`sched_runtime`, ns); `None` where it was not read.
    pub slice_ns: Option<u64>,
}

/// A device's record of its media threads' scheduling (dstack #281): each
/// thread's last `take_priority` outcome and MMCSS task index, one atomic
/// word each (the outcome's code in the low 8 bits, the task index + 1
/// above them, 0 for none; a word of 0: not started), and its read-back
/// priority (dstack #461), and its slice request (dstack #302).
#[derive(Debug, Default)]
pub struct Scheduling {
    slots: [AtomicU64; 4],
    /// Each thread's read-back priority (dstack #461), [`UNREAD`] for none;
    /// written before its slot's word, read only for a started thread.
    levels: [AtomicI64; 4],
    /// Each thread's [`Slice`] code (dstack #302), written before its
    /// slot's word.
    slices: [AtomicU8; 4],
    /// Each thread's read-back slice + 1, ns (dstack #302), 0 for none;
    /// written before its slot's word.
    slice_reads: [AtomicU64; 4],
    /// A slice request was ignored or refused and warned (dstack #302).
    slice_warned: AtomicBool,
    /// The app is its computer's main audio (dstack #692,
    /// [`crate::device::DeviceConfig::main_audio`]).
    main_audio: bool,
    /// A media thread of the main audio had to ask TIME_CRITICAL (dstack
    /// #694, [`raise`]).
    above: AtomicBool,
}

/// A [`Scheduling`] level with no read-back: outside `i32`'s range.
const UNREAD: i64 = i64::MIN;

impl Scheduling {
    pub fn new() -> Self {
        Scheduling::default()
    }

    /// The record of a device whose app is its computer's main audio, or
    /// not (`main_audio`, dstack #692).
    pub fn of(main_audio: bool) -> Self {
        Scheduling {
            main_audio,
            ..Scheduling::default()
        }
    }

    /// Whether the app is its computer's main audio (dstack #692).
    pub fn is_main_audio(&self) -> bool {
        self.main_audio
    }

    /// Whether a media thread had to ask above HIGHEST, as the main audio of
    /// a computer with MMCSS off does (dstack #694): the device's resend
    /// thread then asks the same.
    pub fn asked_above(&self) -> bool {
        self.above.load(Ordering::Acquire)
    }

    /// A media thread asked above HIGHEST (`asked`), or did not.
    pub(crate) fn note_asked_above(&self, asked: bool) {
        self.above.fetch_or(asked, Ordering::AcqRel);
    }

    /// `thread` got `outcome` (and MMCSS's task index `task`), and its
    /// priority read back `read` (dstack #461).
    pub fn record(
        &self,
        thread: MediaThread,
        outcome: Priority,
        task: Option<u32>,
        read: Option<i32>,
    ) {
        // The read-back first: a reader that sees the word sees it too.
        let level = read.map_or(UNREAD, i64::from);
        self.levels[thread.slot()].store(level, Ordering::Release);
        let task = task.map_or(0, |t| u64::from(t) + 1);
        // Disjoint halves: a sum, never an `|` (its `^` mutant is the same).
        let word = (task << 8) + outcome.code();
        self.slots[thread.slot()].store(word, Ordering::Release);
    }

    /// `thread`'s slice request gave `asked` (dstack #302); recorded
    /// before [`Scheduling::record`], which makes it visible.
    pub(crate) fn record_slice(&self, thread: MediaThread, asked: &SliceRequest) {
        let read = asked.read_ns.map_or(0, |ns| ns.saturating_add(1));
        self.slice_reads[thread.slot()].store(read, Ordering::Release);
        self.slices[thread.slot()].store(asked.slice.code(), Ordering::Release);
    }

    /// Whether this is the first refused slice request of the device
    /// (dstack #302): it warns once, later ones are info.
    pub(crate) fn first_slice_warning(&self) -> bool {
        !self.slice_warned.swap(true, Ordering::AcqRel)
    }

    /// The threads that took their priority, in [`MediaThread::ALL`]'s
    /// order. A thread recorded again meanwhile (a new TX thread) can show
    /// its new read-back beside its old outcome for one read: status only.
    pub fn threads(&self) -> Vec<Scheduled> {
        MediaThread::ALL
            .into_iter()
            .filter_map(|thread| {
                let word = self.slots[thread.slot()].load(Ordering::Acquire);
                let outcome = Priority::of_code(word & 0xff)?;
                let task = word >> 8;
                Some(Scheduled {
                    thread,
                    outcome,
                    mmcss_task: task.checked_sub(1).map(|t| t as u32),
                    priority: i32::try_from(self.levels[thread.slot()].load(Ordering::Acquire))
                        .ok(),
                    slice: Slice::of_code(self.slices[thread.slot()].load(Ordering::Acquire)),
                    slice_ns: self.slice_reads[thread.slot()]
                        .load(Ordering::Acquire)
                        .checked_sub(1),
                })
            })
            .collect()
    }
}

/// Asks the priority for the calling media `thread` (its profile's on
/// this OS, [`crate::clock::thread_priority_for`], through
/// [`ask_priority`]), records what it got in `scheduling` and logs it:
/// info when it is what was asked, a warning when a raised priority or
/// MMCSS's was refused (the thread runs on). The thread's priority is read
/// back after the join ([`thread_priority`], dstack #461): a join MMCSS
/// raised nothing for is no join ([`mmcss_of`]), and the outcome follows
/// the read-back ([`held`]). A priority found under the one asked is asked
/// once more where MMCSS is off (dstack #737; #675 has the owner's word of
/// 24.12.2026 that replaced #461's "not set again"), at the same level; the
/// app that says it is the PC's main audio ([`Scheduling::of`], dstack #692)
/// then asks a higher one ([`raise`]). On
/// Linux the pump and the TX thread then ask a short EEVDF slice when they run `SCHED_OTHER` ([`slice`], dstack
/// #302), recorded and logged with it.
pub(crate) fn take_priority(thread: MediaThread, priority: i32, scheduling: &Scheduling) {
    let asked =
        crate::clock::thread_priority_for(crate::clock::profile(), crate::clock::Os::current());
    take_priority_asked(thread, priority, scheduling, asked);
}

/// [`take_priority`] asking `asked` (the profile's, there).
pub(crate) fn take_priority_asked(
    thread: MediaThread,
    priority: i32,
    scheduling: &Scheduling,
    asked: ThreadPriority,
) {
    let first = priority;
    let mut priority = priority;
    let ask = |asked, at| {
        let granted;
        (granted, priority) = match (asked, Os::current()) {
            (ThreadPriority::Realtime, Os::Other) => granted_at(at, |p| ask_priority(asked, p)),
            // Windows gives 47 and above one level: nothing lower to ask
            // there.
            _ => (ask_priority(asked, at), at),
        };
        granted
    };
    let Raised {
        outcome,
        task,
        read,
        joined,
        asked_above,
        lifted,
    } = raise(
        asked,
        first,
        scheduling.main_audio,
        ask,
        join_mmcss,
        thread_priority,
        lift_above_lent,
    );
    scheduling.note_asked_above(asked_above);
    // After the priority: a SCHED_FIFO grant is never asked a slice.
    #[cfg(target_os = "linux")]
    let sliced = slice::ask(thread);
    #[cfg(not(target_os = "linux"))]
    let sliced = SliceRequest::NOT;
    scheduling.record_slice(thread, &sliced);
    scheduling.record(thread, outcome, task, read);
    let thread = thread.log_name();
    log_slice(thread, &sliced, scheduling);
    if let Some(Err(error)) = &lifted {
        warn_not_lifted(thread, error);
    }
    match outcome {
        // Windows' real-time grant is a thread priority, not a scheduler.
        Priority::Granted => match Os::current() {
            Os::Other => info!(thread, priority, "runs SCHED_FIFO"),
            Os::Windows => info!(
                thread,
                priority,
                read = ?read,
                "runs at the real-time thread priority"
            ),
        },
        Priority::Mmcss => info!(
            thread,
            mmcss_task = ?task,
            read = ?read,
            "runs in MMCSS Pro Audio at AVRT_PRIORITY_HIGH (the normal timing profile on Windows)"
        ),
        Priority::MmcssPriorityRefused => warn!(
            thread,
            mmcss_task = ?task,
            read = ?read,
            joined = ?joined,
            "runs in MMCSS Pro Audio, but AVRT_PRIORITY_HIGH was refused (the normal timing profile on Windows)"
        ),
        Priority::Highest => warn!(
            thread,
            joined = ?joined,
            read = ?read,
            "not in MMCSS (refused, or it raised nothing: MMCSS is off on this PC): runs at THREAD_PRIORITY_HIGHEST (the normal timing profile on Windows)"
        ),
        Priority::Normal => info!(
            thread,
            "runs at normal priority (the normal timing profile)"
        ),
        Priority::Refused => warn!(
            thread,
            asked = ?asked,
            priority,
            joined = ?joined,
            read = ?read,
            "the asked priority was refused, or read back under it after the MMCSS join: runs at the priority read"
        ),
    }
}

/// The calling thread, a sound card driver's callback thread that cpal made
/// (dstack #737), at what the media threads of the normal profile get: out
/// of power throttling, THREAD_PRIORITY_HIGHEST, in MMCSS "Pro Audio" where
/// that is on. MMCSS's answer and the level read back. Call it once, on the
/// stream's first callback. Elsewhere than on Windows it does nothing and
/// answers [`NO_MMCSS`].
pub fn take_priority_for_callback() -> (Result<u32, MmcssError>, Option<i32>) {
    let raised = raise(
        ThreadPriority::Highest,
        0,
        false,
        ask_priority,
        join_mmcss,
        thread_priority,
        lift_above_lent,
    );
    let joined = raised.joined.unwrap_or_else(|| {
        Err(MmcssError::Join(std::io::Error::other(
            "the join was not asked",
        )))
    });
    (joined, raised.read)
}

/// The main audio's `thread` stays at 15 (dstack #696).
pub(crate) fn warn_not_lifted(thread: &str, error: &std::io::Error) {
    warn!(
        thread,
        %error,
        "stays at level 15, which Windows also lends a program that waited 4 to 5 s for a processor: such a program may hold this thread for a time slice. MMCSS on, or an app that runs elevated (the right 'Increase scheduling priority'), lifts it to {LIFTED}"
    );
}

/// What [`raise`] got for a thread.
struct Raised {
    outcome: Priority,
    /// MMCSS's task index, when the thread is in MMCSS.
    task: Option<u32>,
    /// The thread's priority read back last.
    read: Option<i32>,
    /// The join's answer, when one was asked.
    joined: Option<Result<u32, MmcssError>>,
    /// The main audio's second ask was needed (dstack #694).
    asked_above: bool,
    /// What the step above the lent level gave (dstack #696): the level, or
    /// why the thread stays at TIME_CRITICAL; `None` when it was not asked.
    lifted: Option<std::io::Result<i32>>,
}

/// The steps of a thread that asks `asked` at `priority`, over the
/// system's calls: `ask` it, `join` MMCSS ([`wants_mmcss`]), `read`
/// the priority back. A join that raised nothing also takes the asked
/// level back (dstack #461). The computer's main audio (`main_audio`,
/// dstack #692) then asks [`WINDOWS_TIME_CRITICAL`], any other app the
/// level it asked before (dstack #737). HIGHEST is not enough for it (dstack #694): in the class "high",
/// where such an app's sound comes before the rest of the computer, it is
/// 15 beside the app's other threads at 13 to 15 with Windows' boost, and
/// smixer's waited up to 24.5 ms for them. TIME_CRITICAL is 15 in every
/// class below real time, so the app may stay in a lower class. 15 is also
/// what Windows lends a starved thread, so it then asks `lift` for
/// [`LIFTED`] and keeps 15 when that is refused (dstack #696). Pure, so
/// MMCSS being off is tested on every OS.
fn raise(
    asked: ThreadPriority,
    priority: i32,
    main_audio: bool,
    mut ask: impl FnMut(ThreadPriority, i32) -> bool,
    join: impl FnOnce() -> Result<u32, MmcssError>,
    mut read: impl FnMut() -> Option<i32>,
    lift: impl FnOnce() -> std::io::Result<i32>,
) -> Raised {
    let wanted = windows_priority_for(asked, priority);
    let mut granted = ask(asked, priority);
    let joined = wants_mmcss(asked).then(join);
    let mut level = read();
    let (mmcss, task) = joined
        .as_ref()
        .map_or((Mmcss::Out, None), |j| mmcss_of(j, level));
    // Never in MMCSS: a priority set there ends its raise.
    let taken_back = joined.is_some() && mmcss == Mmcss::Out && !held(granted, wanted, level);
    let above = main_audio && taken_back;
    let (mut asked, mut wanted) = (asked, wanted);
    if above {
        asked = ThreadPriority::Realtime;
        wanted = windows_priority_for(asked, TX_PRIORITY);
        granted = ask(asked, TX_PRIORITY);
        level = read();
    } else if taken_back {
        granted = ask(asked, priority);
        level = read();
    }
    let held = held(granted, wanted, level);
    let lifted = (above && held).then(lift);
    if let Some(Ok(got)) = lifted {
        level = Some(got);
    }
    Raised {
        outcome: priority_outcome(asked, held, mmcss),
        task,
        read: level,
        joined,
        asked_above: above,
        lifted,
    }
}

/// Asks a real-time `priority` through `ask`: whether it was granted, and
/// the priority asked last. One raised above [`TX_PRIORITY`] and refused (the
/// process's `RLIMIT_RTPRIO` is lower) is asked again at [`TX_PRIORITY`]: a
/// thread left at normal priority would be worse off than without the key
/// (dstack #676).
fn granted_at(priority: i32, mut ask: impl FnMut(i32) -> bool) -> (bool, i32) {
    if ask(priority) {
        return (true, priority);
    }
    if priority <= TX_PRIORITY {
        return (false, priority);
    }
    warn!(
        asked = priority,
        instead = TX_PRIORITY,
        "tx_priority was refused (the process's RLIMIT_RTPRIO, LimitRTPRIO in its unit, must allow it)"
    );
    (ask(TX_PRIORITY), TX_PRIORITY)
}

/// Logs `thread`'s slice request `asked` (dstack #302): info when short or
/// ignored (a kernel before 6.12 has no requested slices: expected there),
/// a warning for the device's first refused one
/// ([`Scheduling::first_slice_warning`]), info after.
fn log_slice(thread: &str, asked: &SliceRequest, scheduling: &Scheduling) {
    let Some(line) = slice::slice_line(thread, asked) else {
        return;
    };
    if asked.slice == Slice::Refused && scheduling.first_slice_warning() {
        warn!("{line}");
    } else {
        info!("{line}");
    }
}

/// Why [`join_mmcss`] failed: the join itself, or the priority after it.
#[derive(Debug)]
pub enum MmcssError {
    /// `AvSetMmThreadCharacteristicsW` refused (its service stopped, or no
    /// MMCSS on this OS, [`NO_MMCSS`]): the thread is not in MMCSS.
    Join(std::io::Error),
    /// The thread joined (MMCSS's task `index`), but
    /// `AvSetMmThreadPriority(AVRT_PRIORITY_HIGH)` refused: it is in MMCSS
    /// at the task's default priority (dstack #281).
    Priority { index: u32, error: std::io::Error },
}

impl std::fmt::Display for MmcssError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MmcssError::Join(e) => write!(f, "{e}"),
            MmcssError::Priority { index, error } => write!(
                f,
                "joined MMCSS (task index {index}), AVRT_PRIORITY_HIGH refused: {error}"
            ),
        }
    }
}

impl std::error::Error for MmcssError {}

/// On Windows: the calling thread joins MMCSS's "Pro Audio" task at
/// AVRT_PRIORITY_HIGH, for the thread's life, and gets MMCSS's task index;
/// [`MmcssError::Join`] when MMCSS refuses the thread (its service
/// stopped: the thread keeps its priority), [`MmcssError::Priority`] when
/// it joined but the priority was refused. The media threads of the normal
/// timing profile join it at their start (dstack #1); dsend's loopback
/// capture thread (cpal's) joins it from its first callback (dstack #198).
/// It allocates nothing.
#[cfg(windows)]
pub fn join_mmcss() -> Result<u32, MmcssError> {
    use windows_sys::Win32::System::Threading::{
        AVRT_PRIORITY_HIGH, AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority,
    };
    let mut index = 0u32;
    // SAFETY: `MMCSS_TASK` is a NUL-terminated UTF-16 string; `index` is a
    // valid u32 the call writes.
    let handle = unsafe { AvSetMmThreadCharacteristicsW(MMCSS_TASK.as_ptr(), &raw mut index) };
    if handle.is_null() {
        return Err(MmcssError::Join(std::io::Error::last_os_error()));
    }
    // SAFETY: the handle MMCSS just gave this thread.
    if unsafe { AvSetMmThreadPriority(handle, AVRT_PRIORITY_HIGH) } == 0 {
        return Err(MmcssError::Priority {
            index,
            error: std::io::Error::last_os_error(),
        });
    }
    Ok(index)
}

/// MMCSS's task "Pro Audio", NUL-terminated UTF-16 (no allocation: a
/// media thread joins at its start).
#[cfg(windows)]
const MMCSS_TASK: [u16; 10] = [
    0x50, 0x72, 0x6f, 0x20, 0x41, 0x75, 0x64, 0x69, 0x6f, 0, // "Pro Audio\0"
];

/// Elsewhere there is no MMCSS: always [`MmcssError::Join`] with
/// [`NO_MMCSS`].
#[cfg(not(windows))]
pub fn join_mmcss() -> Result<u32, MmcssError> {
    Err(MmcssError::Join(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        NO_MMCSS,
    )))
}

/// [`join_mmcss`]'s error off Windows.
pub const NO_MMCSS: &str = "no MMCSS on this OS";

/// The calling thread's priority as Windows reads it back
/// (`GetThreadPriority`, dstack #461): its level within its process's
/// class, or its MMCSS level while MMCSS raises it; `None` when the read
/// fails. Its body is [`thread_priority_of_windows`] (excluded from the
/// mutation gate by that name).
#[cfg(windows)]
pub use self::thread_priority_of_windows as thread_priority;

/// [`thread_priority`] on Windows.
#[cfg(windows)]
pub fn thread_priority_of_windows() -> Option<i32> {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
    // SAFETY: the calling thread's pseudo handle.
    let level = unsafe { GetThreadPriority(GetCurrentThread()) };
    // THREAD_PRIORITY_ERROR_RETURN (MAXLONG): the read failed.
    (level != i32::MAX).then_some(level)
}

/// Elsewhere no priority is read back: always `None`.
#[cfg(not(windows))]
pub fn thread_priority() -> Option<i32> {
    None
}

/// On Linux: when `asked` is real-time, `SCHED_FIFO` at `priority` for
/// the calling thread (reset in any child it forks); `false` when the
/// kernel refuses it or nothing raised was asked. The RX thread and the
/// pump ask too ([`take_priority`]).
#[cfg(target_os = "linux")]
pub(super) fn ask_priority(asked: ThreadPriority, priority: i32) -> bool {
    if asked != ThreadPriority::Realtime {
        return false;
    }
    let param = libc::sched_param {
        sched_priority: priority,
    };
    // SAFETY: `param` is a valid sched_param the call only reads; pid 0 is
    // the calling thread.
    unsafe {
        libc::sched_setscheduler(0, libc::SCHED_FIFO | libc::SCHED_RESET_ON_FORK, &param) == 0
    }
}

/// Windows' thread priority for a media thread asking `priority` (the
/// Linux `SCHED_FIFO` number): THREAD_PRIORITY_TIME_CRITICAL (15; 31 in a
/// REALTIME_PRIORITY_CLASS process) for the TX thread ([`TX_PRIORITY`] and
/// above), THREAD_PRIORITY_HIGHEST (2; 26 there) for the RX thread and the
/// engine's pump, so TX goes first as on Linux (TX 47 > RX 44 > pump 40;
/// dasio, the owner's gen3 list for Windows, 1.11.2026). Both stay above
/// MMCSS's audio threads, which left the pump short of time on the FOH PC
/// (missed blocks and TX holes at W 0.33 ms).
pub fn windows_thread_priority(priority: i32) -> i32 {
    if priority >= TX_PRIORITY {
        WINDOWS_TIME_CRITICAL
    } else {
        WINDOWS_HIGHEST
    }
}

/// THREAD_PRIORITY_TIME_CRITICAL.
pub const WINDOWS_TIME_CRITICAL: i32 = 15;
/// THREAD_PRIORITY_HIGHEST.
pub const WINDOWS_HIGHEST: i32 = 2;

/// Windows' thread priority for a media thread that asks `asked` at
/// `priority` (the Linux `SCHED_FIFO` number): [`windows_thread_priority`]
/// for real-time, THREAD_PRIORITY_HIGHEST within the process's normal
/// class for the normal profile (dstack #90: no privilege, nothing
/// process-wide, no setup asked of the app; the thread then also joins
/// MMCSS 'Pro Audio' on Windows), none at normal.
pub fn windows_priority_for(asked: ThreadPriority, priority: i32) -> Option<i32> {
    match asked {
        ThreadPriority::Realtime => Some(windows_thread_priority(priority)),
        ThreadPriority::Highest => Some(WINDOWS_HIGHEST),
        ThreadPriority::Normal => None,
    }
}

/// On Windows: the thread at [`windows_priority_for`]`(asked, priority)`;
/// `false` when Windows refuses it or nothing raised was asked.
/// Under the normal profile (dlink, #68) the thread also opts out of
/// Windows' power throttling (EcoQoS), which would end its timer waits on
/// the coarse system tick (SongPlayer 31.10: peaks of two 15.6 ms ticks).
/// Our thread only, nothing process-wide.
#[cfg(windows)]
pub(super) fn ask_priority(asked: ThreadPriority, priority: i32) -> bool {
    if asked != ThreadPriority::Realtime && !unthrottle() {
        warn!(
            error = %std::io::Error::last_os_error(),
            "a media thread could not opt out of power throttling: its waits may end late"
        );
    }
    let Some(level) = windows_priority_for(asked, priority) else {
        return false;
    };
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
    // SAFETY: the calling thread's pseudo handle.
    unsafe { SetThreadPriority(GetCurrentThread(), level) != 0 }
}

/// Takes the calling thread out of Windows' execution-speed throttling;
/// `false` when Windows refuses (before Windows 10 1709).
#[cfg(windows)]
fn unthrottle() -> bool {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadInformation, THREAD_POWER_THROTTLING_CURRENT_VERSION,
        THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE,
        ThreadPowerThrottling,
    };
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    // SAFETY: the calling thread's pseudo handle; `state` is a valid
    // THREAD_POWER_THROTTLING_STATE of the size given, only read.
    unsafe {
        SetThreadInformation(
            GetCurrentThread(),
            ThreadPowerThrottling,
            (&raw const state).cast(),
            std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
        ) != 0
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
pub(super) fn ask_priority(_asked: ThreadPriority, _priority: i32) -> bool {
    false
}

/// Pins the calling thread, named `thread` in the log, to `cpu` when the
/// device config names one (#72 phase F: the pump and the RX/TX threads on
/// isolated cores); a refusal (no such CPU) leaves it where it was.
pub(crate) fn place(thread: &str, cpu: Option<usize>) {
    let Some(cpu) = cpu else {
        return;
    };
    if pin_to_cpu(cpu) {
        info!(thread, cpu, "pinned to its CPU");
    } else {
        let error = std::io::Error::last_os_error();
        warn!(thread, cpu, %error, "not pinned: the kernel refused that CPU");
    }
}

/// Pins the calling thread to `cpu` alone; `false` when the kernel refuses
/// it (no such CPU, or outside the thread's cpuset).
#[cfg(target_os = "linux")]
pub(super) fn pin_to_cpu(cpu: usize) -> bool {
    if cpu >= crate::device::MAX_CPU {
        return false;
    }
    // SAFETY: an all-zero cpu_set_t is a valid empty set; CPU_SET writes
    // inside it (cpu is below CPU_SETSIZE); pid 0 is the calling thread and
    // the call only reads the set.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(cpu, &mut set);
        libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) == 0
    }
}

/// On Windows: the thread's affinity to `cpu` alone (the first processor
/// group, 64 CPUs).
#[cfg(windows)]
pub(super) fn pin_to_cpu(cpu: usize) -> bool {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadAffinityMask};
    if cpu >= 64 {
        return false;
    }
    // SAFETY: the pseudo handle of the calling thread and a one-CPU mask.
    unsafe { SetThreadAffinityMask(GetCurrentThread(), 1usize << cpu) != 0 }
}

#[cfg(not(any(target_os = "linux", windows)))]
pub(super) fn pin_to_cpu(_cpu: usize) -> bool {
    false
}

#[cfg(test)]
mod tests;
