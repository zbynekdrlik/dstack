// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use super::*;
use crate::clock::ThreadPriority as Asked;

/// dlink (#68): under the normal profile a thread at normal priority is
/// what was asked; THREAD_PRIORITY_HIGHEST on Windows (dstack #90)
/// likewise; refused only when a raised priority was asked and refused.
#[test]
fn a_thread_s_priority_is_granted_highest_normal_by_profile_or_refused() {
    for mmcss in [Mmcss::Out, Mmcss::High, Mmcss::PriorityRefused] {
        assert_eq!(
            priority_outcome(Asked::Realtime, true, mmcss),
            Priority::Granted
        );
        assert_eq!(
            priority_outcome(Asked::Realtime, false, mmcss),
            Priority::Refused
        );
        for granted in [false, true] {
            assert_eq!(
                priority_outcome(Asked::Normal, granted, mmcss),
                Priority::Normal
            );
        }
    }
    assert_eq!(
        priority_outcome(Asked::Highest, true, Mmcss::Out),
        Priority::Highest
    );
    assert_eq!(
        priority_outcome(Asked::Highest, false, Mmcss::Out),
        Priority::Refused
    );
    // dstack #1: in MMCSS, whatever the level beneath it; dstack #281: a
    // join whose priority was refused is told apart.
    for granted in [false, true] {
        assert_eq!(
            priority_outcome(Asked::Highest, granted, Mmcss::High),
            Priority::Mmcss
        );
        assert_eq!(
            priority_outcome(Asked::Highest, granted, Mmcss::PriorityRefused),
            Priority::MmcssPriorityRefused
        );
    }
}

/// dstack #281: a failed join and a failed priority after the join are
/// different outcomes, and the task index survives the second.
#[test]
fn a_refused_join_and_a_refused_priority_are_told_apart() {
    assert_eq!(mmcss_of(&Ok(4), None), (Mmcss::High, Some(4)));
    let priority = MmcssError::Priority {
        index: 7,
        error: std::io::Error::other("access denied"),
    };
    assert_eq!(
        priority.to_string(),
        "joined MMCSS (task index 7), AVRT_PRIORITY_HIGH refused: access denied"
    );
    assert_eq!(
        mmcss_of(&Err(priority), None),
        (Mmcss::PriorityRefused, Some(7))
    );
    let join = MmcssError::Join(std::io::Error::other("the service is stopped"));
    assert_eq!(join.to_string(), "the service is stopped");
    assert_eq!(mmcss_of(&Err(join), None), (Mmcss::Out, None));
}

/// dstack #1 (songplayer #285): only the normal profile's Windows threads
/// join MMCSS; the real-time profile is above it, and the normal profile
/// elsewhere asks nothing.
#[test]
fn only_the_normal_profile_on_windows_joins_mmcss() {
    assert!(wants_mmcss(Asked::Highest));
    assert!(!wants_mmcss(Asked::Realtime));
    assert!(!wants_mmcss(Asked::Normal));
}

/// No MMCSS off Windows: a thread never claims to have joined it.
#[cfg(not(windows))]
#[test]
fn off_windows_no_thread_joins_mmcss() {
    let Err(MmcssError::Join(e)) = join_mmcss() else {
        panic!("joined MMCSS off Windows");
    };
    assert_eq!(e.kind(), std::io::ErrorKind::Unsupported);
    assert_eq!(e.to_string(), NO_MMCSS);
}

#[test]
fn each_outcome_has_its_status_word() {
    let words: Vec<_> = Priority::ALL
        .into_iter()
        .map(|p| (p.word(Os::Other), p.word(Os::Windows)))
        .collect();
    assert_eq!(
        words,
        [
            ("sched_fifo", "realtime"),
            ("highest", "highest"),
            ("mmcss_high", "mmcss_high"),
            (
                "mmcss_joined_priority_refused",
                "mmcss_joined_priority_refused"
            ),
            ("normal", "normal"),
            ("refused", "refused"),
        ]
    );
    let threads: Vec<_> = MediaThread::ALL
        .into_iter()
        .map(MediaThread::word)
        .collect();
    assert_eq!(threads, ["pump", "tx", "tx_relay", "rx"]);
    let names: Vec<_> = MediaThread::ALL
        .into_iter()
        .map(MediaThread::log_name)
        .collect();
    assert_eq!(
        names,
        ["engine pump", "TX thread", "TX relay thread", "RX thread"]
    );
}

#[test]
fn an_outcome_s_code_reads_back_and_nothing_else_does() {
    for p in Priority::ALL {
        assert_eq!(Priority::of_code(p.code()), Some(p), "{p:?}");
    }
    assert_eq!(Priority::of_code(0), None, "not started");
    assert_eq!(Priority::of_code(7), None);
}

#[test]
fn the_registry_keeps_each_thread_s_last_outcome_and_task_index() {
    let s = Scheduling::new();
    assert!(s.threads().is_empty(), "nothing started");
    s.record(MediaThread::Rx, Priority::Mmcss, Some(0), Some(19));
    s.record(
        MediaThread::Pump,
        Priority::MmcssPriorityRefused,
        Some(u32::MAX),
        Some(-15),
    );
    s.record(MediaThread::Tx, Priority::Granted, None, None);
    assert_eq!(
        s.threads(),
        [
            Scheduled {
                thread: MediaThread::Pump,
                outcome: Priority::MmcssPriorityRefused,
                mmcss_task: Some(u32::MAX),
                priority: Some(-15),
                slice: Slice::NotAsked,
                slice_ns: None,
            },
            Scheduled {
                thread: MediaThread::Tx,
                outcome: Priority::Granted,
                mmcss_task: None,
                priority: None,
                slice: Slice::NotAsked,
                slice_ns: None,
            },
            Scheduled {
                thread: MediaThread::Rx,
                outcome: Priority::Mmcss,
                mmcss_task: Some(0),
                priority: Some(19),
                slice: Slice::NotAsked,
                slice_ns: None,
            },
        ]
    );
    // A thread started again (a new TX thread): its last outcome.
    s.record(MediaThread::Tx, Priority::Refused, None, Some(0));
    s.record(
        MediaThread::TxRelay,
        Priority::Highest,
        Some(3),
        Some(i32::MIN),
    );
    assert_eq!(
        s.threads()[1..3],
        [
            Scheduled {
                thread: MediaThread::Tx,
                outcome: Priority::Refused,
                mmcss_task: None,
                priority: Some(0),
                slice: Slice::NotAsked,
                slice_ns: None,
            },
            Scheduled {
                thread: MediaThread::TxRelay,
                outcome: Priority::Highest,
                mmcss_task: Some(3),
                priority: Some(i32::MIN),
                slice: Slice::NotAsked,
                slice_ns: None,
            },
        ]
    );
    // dstack #461: a read-back, then none (not read at the next start).
    s.record(MediaThread::Rx, Priority::Mmcss, Some(0), None);
    assert_eq!(s.threads()[3].priority, None);
}

/// dstack #461: on FOH (mmcss.sys disabled) the join returns a handle with
/// task index `u32::MAX` and raises nothing: neither that index nor a
/// read-back at or under THREAD_PRIORITY_HIGHEST is a thread in MMCSS. A
/// real join reads above it (resolume-snv, 20.11.2026: 18 after the join,
/// 19 at AVRT_PRIORITY_HIGH, in a BelowNormal process).
#[test]
fn a_join_without_mmcss_is_no_thread_in_mmcss() {
    let refused = |index| MmcssError::Priority {
        index,
        error: std::io::Error::other("access denied"),
    };
    // FOH's join: the index alone tells, read or not.
    for read in [None, Some(0), Some(19)] {
        assert_eq!(joined_task(&Ok(NO_MMCSS_TASK), read), None, "{read:?}");
        assert_eq!(mmcss_of(&Ok(NO_MMCSS_TASK), read), (Mmcss::Out, None));
        assert_eq!(
            mmcss_of(&Err(refused(NO_MMCSS_TASK)), read),
            (Mmcss::Out, None)
        );
    }
    assert_eq!(
        joined_task(&Ok(NO_MMCSS_TASK - 1), None),
        Some(u32::MAX - 1)
    );
    // A real index read back above HIGHEST: in MMCSS.
    assert_eq!(mmcss_of(&Ok(135), Some(19)), (Mmcss::High, Some(135)));
    assert_eq!(
        mmcss_of(&Ok(135), Some(WINDOWS_HIGHEST + 1)),
        (Mmcss::High, Some(135))
    );
    assert_eq!(
        mmcss_of(&Err(refused(7)), Some(18)),
        (Mmcss::PriorityRefused, Some(7))
    );
    // Read back at or under HIGHEST: MMCSS raised nothing.
    for read in [WINDOWS_HIGHEST, 0, -15] {
        assert_eq!(joined_task(&Ok(135), Some(read)), None, "{read}");
        assert_eq!(mmcss_of(&Ok(135), Some(read)), (Mmcss::Out, None));
        assert_eq!(mmcss_of(&Err(refused(7)), Some(read)), (Mmcss::Out, None));
    }
    // A refused join stays out whatever reads back.
    let join = MmcssError::Join(std::io::Error::other("the service is stopped"));
    assert_eq!(joined_task(&Err(join), Some(19)), None);
}

/// dstack #461: a raised priority holds only when its read-back reaches
/// the level asked; unread or nothing wanted, the ask's own answer.
#[test]
fn a_priority_holds_when_its_read_back_reaches_the_asked_one() {
    let highest = Some(WINDOWS_HIGHEST);
    assert!(held(true, highest, Some(WINDOWS_HIGHEST)));
    assert!(held(true, highest, Some(WINDOWS_HIGHEST + 1)));
    assert!(!held(true, highest, Some(WINDOWS_HIGHEST - 1)));
    assert!(!held(true, highest, Some(0)));
    assert!(!held(false, highest, Some(WINDOWS_HIGHEST)));
    assert!(held(true, highest, None));
    assert!(!held(false, highest, None));
    assert!(held(true, None, Some(0)));
    assert!(!held(false, None, Some(0)));
}

/// No priority is read back off Windows.
#[cfg(not(windows))]
#[test]
fn off_windows_no_priority_is_read_back() {
    assert_eq!(thread_priority(), None);
}

/// dstack #737: a callback thread that cpal made ends at HIGHEST at least
/// (Windows CI, whatever MMCSS is there; MMCSS off is
/// `any_other_app_asks_its_level_again_where_mmcss_is_off`).
#[cfg(windows)]
#[test]
fn a_callback_thread_reads_back_highest_at_least() {
    std::thread::spawn(|| {
        let (_, read) = take_priority_for_callback();
        assert!(read.is_some_and(|r| r >= WINDOWS_HIGHEST), "{read:?}");
    })
    .join()
    .unwrap();
}

/// Off Windows the raise does nothing and says why.
#[cfg(not(windows))]
#[test]
fn off_windows_a_callback_thread_is_not_raised() {
    let (joined, read) = take_priority_for_callback();
    assert!(matches!(joined, Err(MmcssError::Join(e)) if e.to_string() == NO_MMCSS));
    assert_eq!(read, None);
}

/// A thread's set level reads back as it was set (Windows CI).
#[cfg(windows)]
#[test]
fn a_set_priority_reads_back() {
    std::thread::spawn(|| {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
        // SAFETY: the calling thread's pseudo handle.
        assert_ne!(unsafe { SetThreadPriority(GetCurrentThread(), 1) }, 0);
        assert_eq!(thread_priority(), Some(1));
        // SAFETY: as above.
        assert_ne!(
            unsafe { SetThreadPriority(GetCurrentThread(), WINDOWS_HIGHEST) },
            0
        );
        assert_eq!(thread_priority(), Some(WINDOWS_HIGHEST));
    })
    .join()
    .unwrap();
}

/// dstack #302: each thread's slice request and read-back, kept beside its
/// outcome; a thread recorded again keeps its last.
#[test]
fn the_registry_keeps_each_thread_s_slice_and_its_read_back() {
    let s = Scheduling::new();
    let short = SliceRequest {
        slice: Slice::Short,
        read_ns: Some(SHORT_SLICE_NS),
        error: None,
    };
    s.record_slice(MediaThread::Pump, &short);
    assert!(s.threads().is_empty(), "visible only with the outcome");
    s.record(MediaThread::Pump, Priority::Normal, None, None);
    s.record_slice(MediaThread::Tx, &SliceRequest::NOT);
    s.record(MediaThread::Tx, Priority::Normal, None, None);
    s.record(MediaThread::Rx, Priority::Normal, None, None);
    let got: Vec<_> = s.threads().iter().map(|t| (t.slice, t.slice_ns)).collect();
    assert_eq!(
        got,
        [
            (Slice::Short, Some(SHORT_SLICE_NS)),
            (Slice::NotAsked, None),
            (Slice::NotAsked, None),
        ]
    );
    // Read back 0 (a kernel before 6.12) is a read, not none; the largest
    // read saturates.
    s.record_slice(
        MediaThread::Pump,
        &SliceRequest {
            slice: Slice::Ignored,
            read_ns: Some(0),
            error: None,
        },
    );
    s.record_slice(
        MediaThread::Tx,
        &SliceRequest {
            slice: Slice::Refused,
            read_ns: Some(u64::MAX),
            error: Some(1),
        },
    );
    let got: Vec<_> = s.threads().iter().map(|t| (t.slice, t.slice_ns)).collect();
    assert_eq!(
        got[..2],
        [
            (Slice::Ignored, Some(0)),
            (Slice::Refused, Some(u64::MAX - 1)),
        ]
    );
}

/// dstack #302: a device warns of its first refused slice only; a short
/// one and an ignored one (a kernel before 6.12) never warn.
#[test]
fn an_ignored_or_refused_slice_warns_once_a_device() {
    let s = Scheduling::new();
    assert!(s.first_slice_warning());
    assert!(!s.first_slice_warning());
    assert!(!s.first_slice_warning());
    let refused = SliceRequest {
        slice: Slice::Refused,
        read_ns: None,
        error: Some(22),
    };
    let ignored = SliceRequest {
        slice: Slice::Ignored,
        read_ns: Some(0),
        error: None,
    };
    let short = SliceRequest {
        slice: Slice::Short,
        read_ns: Some(SHORT_SLICE_NS),
        error: None,
    };
    let s = Scheduling::new();
    let warned = crate::test_log::capture_warnings(|| {
        log_slice("engine pump", &short, &s);
        log_slice("engine pump", &SliceRequest::NOT, &s);
        log_slice("TX thread", &ignored, &s);
        log_slice("engine pump", &refused, &s);
        log_slice("TX thread", &refused, &s);
        log_slice("TX thread", &refused, &s);
    });
    assert_eq!(warned.matches("EEVDF").count(), 1, "{warned}");
    assert!(warned.contains("engine pump asked a 200 us"), "{warned}");
    assert!(warned.contains("refused it (errno 22)"), "{warned}");
    // Every line at info or above: short, ignored x3, refused x2 (one
    // warning).
    let s = Scheduling::new();
    let all = crate::test_log::capture_at(tracing::Level::INFO, || {
        log_slice("engine pump", &short, &s);
        log_slice("engine pump", &SliceRequest::NOT, &s);
        log_slice("TX thread", &ignored, &s);
        log_slice("TX thread", &ignored, &s);
        log_slice("TX thread", &ignored, &s);
        log_slice("TX thread", &refused, &s);
        log_slice("TX thread", &refused, &s);
    });
    assert_eq!(all.matches("EEVDF").count(), 6, "{all}");
    assert_eq!(all.matches("WARN").count(), 1, "{all}");
}

/// dstack #676: a raised priority the box refuses falls to the TX thread's
/// own, never to none; a refusal at or under that is not asked twice.
#[test]
fn a_refused_raised_priority_is_asked_again_at_the_tx_thread_s_own() {
    let with_limit = |limit: i32, priority: i32| {
        let mut asked = Vec::new();
        let got = granted_at(priority, |p| {
            asked.push(p);
            p <= limit
        });
        (got, asked)
    };
    assert_eq!(with_limit(98, 61), ((true, 61), vec![61]));
    assert_eq!(with_limit(49, 61), ((true, 47), vec![61, 47]));
    assert_eq!(with_limit(0, 61), ((false, 47), vec![61, 47]));
    assert_eq!(with_limit(0, 47), ((false, 47), vec![47]));
    assert_eq!(with_limit(0, 44), ((false, 44), vec![44]));
}

/// A Windows thread as MMCSS leaves it: its level, and how often it was
/// asked one.
struct FakeThread {
    level: std::cell::Cell<i32>,
    asks: std::cell::Cell<u32>,
}

/// [`raise`] on a [`FakeThread`] whose join answers `joined` and leaves the
/// thread at `after_join`; what it got, and how often it asked.
fn raised(
    asked: Asked,
    main_audio: bool,
    ask_ok: bool,
    joined: Result<u32, MmcssError>,
    after_join: i32,
) -> (Raised, u32) {
    let refused = || Err(std::io::Error::other("not asked in this test"));
    raised_lifting(asked, main_audio, ask_ok, joined, after_join, refused)
}

/// [`raised`], the last step answered by `lift` (dstack #696).
fn raised_lifting(
    asked: Asked,
    main_audio: bool,
    ask_ok: bool,
    joined: Result<u32, MmcssError>,
    after_join: i32,
    lift: impl FnOnce() -> std::io::Result<i32>,
) -> (Raised, u32) {
    let thread = FakeThread {
        level: std::cell::Cell::new(0),
        asks: std::cell::Cell::new(0),
    };
    let raised = raise(
        asked,
        40,
        main_audio,
        |asked, priority| {
            thread.asks.set(thread.asks.get() + 1);
            if ask_ok {
                let level = windows_priority_for(asked, priority);
                thread.level.set(level.unwrap_or(0));
            }
            ask_ok
        },
        || {
            thread.level.set(after_join);
            joined
        },
        || Some(thread.level.get()),
        lift,
    );
    (raised, thread.asks.get())
}

/// dstack #696: 15 is also the level Windows lends a thread that waited 4
/// to 5 s for a processor, and equal levels do not preempt each other
/// (dasio's kernel trace: 9.4 ms). The main audio's threads go above it.
#[test]
fn the_main_audio_stands_above_the_level_windows_lends() {
    let lift = || Ok(LIFTED);
    let (got, _) = raised_lifting(Asked::Highest, true, true, Ok(NO_MMCSS_TASK), 0, lift);
    assert_eq!(got.outcome, Priority::Granted);
    assert_eq!(got.read, Some(LIFTED));
    assert!(matches!(got.lifted, Some(Ok(LIFTED))));
    const { assert!(LIFTED > WINDOWS_TIME_CRITICAL) };
}

/// Without the right to it the thread keeps TIME_CRITICAL, and the refusal
/// is kept for the log.
#[test]
fn a_refused_lift_leaves_the_main_audio_at_time_critical() {
    let no = || Err(std::io::Error::other("0xC0000061"));
    let (got, _) = raised_lifting(Asked::Highest, true, true, Ok(NO_MMCSS_TASK), 0, no);
    assert_eq!(got.outcome, Priority::Granted);
    assert_eq!(got.read, Some(WINDOWS_TIME_CRITICAL));
    assert!(matches!(got.lifted, Some(Err(_))));
}

/// The step over the system's calls: a thread already as high (a process
/// in the real-time class has 31 there) is not taken down, and a level read
/// back under the one asked is a refusal, for every caller.
#[test]
fn a_lift_never_takes_a_thread_down_and_believes_only_the_level_read() {
    let run = |before: i32, after: i32| {
        let level = std::cell::Cell::new(before);
        let mut asked = false;
        let got = lift::go_above(
            || Ok(level.get()),
            || {
                asked = true;
                level.set(after);
                Ok(())
            },
        );
        (got.ok(), asked)
    };
    assert_eq!(run(15, LIFTED), (Some(LIFTED), true));
    assert_eq!(run(31, LIFTED), (Some(31), false));
    assert_eq!(run(LIFTED, 0), (Some(LIFTED), false));
    assert_eq!(run(15, 15), (None, true));
    assert_eq!(run(15, LIFTED - 1), (None, true));
    let refused = lift::go_above(|| Ok(15), || Err(std::io::Error::other("no right")));
    assert_eq!(refused.unwrap_err().to_string(), "no right");
}

/// Nobody else is lifted: another app (#737: HIGHEST at most), a thread in
/// MMCSS, and one Windows refused TIME_CRITICAL.
#[test]
fn only_the_main_audio_out_of_mmcss_is_lifted() {
    for (main, ask_ok, joined, after) in [
        (false, true, NO_MMCSS_TASK, 0),
        (true, true, 135, 19),
        (true, false, NO_MMCSS_TASK, 0),
    ] {
        let lift = || panic!("lifted: main {main}, ask {ask_ok}, task {joined}");
        let (got, _) = raised_lifting(Asked::Highest, main, ask_ok, Ok(joined), after, lift);
        assert!(got.lifted.is_none());
    }
}

/// Off Windows there is nothing to lift.
#[cfg(not(windows))]
#[test]
fn no_lift_off_windows() {
    let refused = lift_above_lent().unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::Unsupported);
}

/// dstack #692: MMCSS switched off answers the join with
/// [`NO_MMCSS_TASK`] and takes HIGHEST back. The threads of an app that is
/// its computer's main audio then ask TIME_CRITICAL (dstack #694), which is
/// 15 in every class: HIGHEST in the class "high" is level with the app's
/// other threads.
#[test]
fn the_main_audio_stands_above_its_app_where_mmcss_is_off() {
    let (got, asks) = raised(Asked::Highest, true, true, Ok(NO_MMCSS_TASK), 0);
    assert_eq!(asks, 2);
    assert_eq!(got.outcome, Priority::Granted);
    assert_eq!(got.read, Some(WINDOWS_TIME_CRITICAL));
    assert_eq!(got.task, None);
    assert!(got.asked_above);
}

/// dstack #692: when Windows refuses it the second time too, the thread's
/// outcome says so, at the level read last.
#[test]
fn the_main_audio_s_refused_second_ask_is_told() {
    let (got, asks) = raised(Asked::Highest, true, false, Ok(NO_MMCSS_TASK), 0);
    assert_eq!(asks, 2);
    assert_eq!(got.outcome, Priority::Refused);
    assert_eq!(got.read, Some(0));
}

/// dstack #737: with MMCSS off a thread of any app may read back under the
/// level it asked (#675: 0 in three of four starts on one PC), and its
/// sound then waits behind other programs. It asks that level once more,
/// never a higher one: only the main audio goes above HIGHEST. (#461 had
/// every other app stay where it was left; the owner left it to dstack on
/// 24.12.2026, #675.)
#[test]
fn any_other_app_asks_its_level_again_where_mmcss_is_off() {
    let (got, asks) = raised(Asked::Highest, false, true, Ok(NO_MMCSS_TASK), 0);
    assert_eq!(asks, 2);
    assert!(!got.asked_above);
    assert_eq!(got.outcome, Priority::Highest);
    assert_eq!(got.read, Some(WINDOWS_HIGHEST));
    // Left at its level, or in MMCSS: one ask.
    let (got, asks) = raised(
        Asked::Highest,
        false,
        true,
        Ok(NO_MMCSS_TASK),
        WINDOWS_HIGHEST,
    );
    assert_eq!((asks, got.outcome), (1, Priority::Highest));
    let (got, asks) = raised(Asked::Highest, false, true, Ok(135), 19);
    assert_eq!((asks, got.outcome), (1, Priority::Mmcss));
}

/// The main audio asks once where nothing was taken back: in MMCSS (a
/// second ask would end its raise), at HIGHEST after a refused join, and
/// where the profile joins no MMCSS.
#[test]
fn the_main_audio_asks_once_where_the_join_took_nothing() {
    let (got, asks) = raised(Asked::Highest, true, true, Ok(135), 19);
    assert_eq!((asks, got.outcome), (1, Priority::Mmcss));
    assert_eq!((got.task, got.read), (Some(135), Some(19)));
    assert!(!got.asked_above);
    // MMCSS holds a thread whose own ask was refused.
    let (got, asks) = raised(Asked::Highest, true, false, Ok(135), 19);
    assert_eq!((asks, got.outcome), (1, Priority::Mmcss));
    let refused = MmcssError::Join(std::io::Error::other("the service is stopped"));
    let (got, asks) = raised(Asked::Highest, true, true, Err(refused), WINDOWS_HIGHEST);
    assert_eq!((asks, got.outcome), (1, Priority::Highest));
    let (got, asks) = raised(Asked::Realtime, true, false, Ok(135), 19);
    assert_eq!((asks, got.outcome), (1, Priority::Refused));
    assert!(got.joined.is_none());
    let (got, asks) = raised(Asked::Normal, true, false, Ok(135), 19);
    assert_eq!((asks, got.outcome), (1, Priority::Normal));
}

/// The device's config says it to its media threads' record.
#[test]
fn a_record_keeps_the_main_audio_word() {
    assert!(Scheduling::of(true).is_main_audio());
    assert!(!Scheduling::of(false).is_main_audio());
    assert!(!Scheduling::new().is_main_audio());
}

/// dstack #694: the resend thread reads in the record whether the media
/// threads had to ask above HIGHEST; nothing takes it back.
#[test]
fn a_record_keeps_that_its_threads_asked_above() {
    let s = Scheduling::of(true);
    assert!(!s.asked_above());
    s.note_asked_above(false);
    assert!(!s.asked_above());
    s.note_asked_above(true);
    s.note_asked_above(false);
    assert!(s.asked_above());
}
