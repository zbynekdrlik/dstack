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
                cpu: None,
            },
            Scheduled {
                thread: MediaThread::Tx,
                outcome: Priority::Granted,
                mmcss_task: None,
                priority: None,
                slice: Slice::NotAsked,
                slice_ns: None,
                cpu: None,
            },
            Scheduled {
                thread: MediaThread::Rx,
                outcome: Priority::Mmcss,
                mmcss_task: Some(0),
                priority: Some(19),
                slice: Slice::NotAsked,
                slice_ns: None,
                cpu: None,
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
                cpu: None,
            },
            Scheduled {
                thread: MediaThread::TxRelay,
                outcome: Priority::Highest,
                mmcss_task: Some(3),
                priority: Some(i32::MIN),
                slice: Slice::NotAsked,
                slice_ns: None,
                cpu: None,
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
    let thread = FakeThread {
        level: std::cell::Cell::new(0),
        asks: std::cell::Cell::new(0),
    };
    let wanted = windows_priority_for(asked, 40);
    let raised = raise(
        asked,
        wanted,
        main_audio,
        || {
            thread.asks.set(thread.asks.get() + 1);
            if ask_ok {
                thread.level.set(wanted.unwrap_or(0));
            }
            ask_ok
        },
        || {
            thread.level.set(after_join);
            joined
        },
        || Some(thread.level.get()),
    );
    (raised, thread.asks.get())
}

/// dstack #692: MMCSS switched off answers the join with
/// [`NO_MMCSS_TASK`] and takes HIGHEST back. The threads of an app that is
/// its computer's main audio ask it once more and keep it.
#[test]
fn the_main_audio_keeps_its_priority_where_mmcss_is_off() {
    let (got, asks) = raised(Asked::Highest, true, true, Ok(NO_MMCSS_TASK), 0);
    assert_eq!(asks, 2);
    assert_eq!(got.outcome, Priority::Highest);
    assert_eq!(got.read, Some(WINDOWS_HIGHEST));
    assert_eq!(got.task, None);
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

/// The owner's ruling on #461 (dsend and dlisten on FOH): an app that does
/// not say it is the main audio asks once, and stays where the join left
/// it.
#[test]
fn any_other_app_takes_no_priority_back_where_mmcss_is_off() {
    let (got, asks) = raised(Asked::Highest, false, true, Ok(NO_MMCSS_TASK), 0);
    assert_eq!(asks, 1);
    assert_eq!(got.outcome, Priority::Refused);
    assert_eq!(got.read, Some(0));
}

/// The main audio asks once where nothing was taken back: in MMCSS (a
/// second ask would end its raise), at HIGHEST after a refused join, and
/// where the profile joins no MMCSS.
#[test]
fn the_main_audio_asks_once_where_the_join_took_nothing() {
    let (got, asks) = raised(Asked::Highest, true, true, Ok(135), 19);
    assert_eq!((asks, got.outcome), (1, Priority::Mmcss));
    assert_eq!((got.task, got.read), (Some(135), Some(19)));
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

/// dstack #694: each thread's CPU stands in its own record: none before a
/// pin, none after a refused one, and a re-pin moves it only when it was
/// refused or had to put it back.
#[test]
fn the_record_keeps_each_thread_s_cpu() {
    let s = Scheduling::new();
    for thread in MediaThread::ALL {
        s.record(thread, Priority::Normal, None, None);
    }
    let cpus = || s.threads().iter().map(|t| t.cpu).collect::<Vec<_>>();
    assert_eq!(cpus(), [None; 4]);
    s.record_cpu(MediaThread::Pump, Some(0));
    s.record_cpu(MediaThread::Rx, Some(7));
    assert_eq!(cpus(), [Some(0), None, None, Some(7)]);
    s.repinned(MediaThread::Rx, Some(7), None);
    s.repinned(MediaThread::Rx, Some(7), Some(PinOutcome::Kept));
    assert_eq!(cpus(), [Some(0), None, None, Some(7)]);
    s.repinned(MediaThread::Rx, Some(7), Some(PinOutcome::Refused));
    assert_eq!(cpus(), [Some(0), None, None, None]);
    s.repinned(MediaThread::Rx, Some(7), Some(PinOutcome::Kept));
    assert_eq!(cpus(), [Some(0), None, None, None], "still where it was");
    s.repinned(MediaThread::Rx, Some(7), Some(PinOutcome::Reset));
    assert_eq!(cpus(), [Some(0), None, None, Some(7)]);
}

/// dstack #694: a media thread is on the CPU its record names, and on none
/// of its own when the OS refuses it or the config names none.
#[test]
fn a_media_thread_s_pin_is_recorded_as_the_os_gave_it() {
    std::thread::spawn(|| {
        let s = Scheduling::new();
        s.record(MediaThread::Tx, Priority::Normal, None, None);
        place_media(MediaThread::Tx, Some(0), &s);
        assert_eq!(s.threads()[0].cpu, Some(0));
        // SAFETY: no argument.
        #[cfg(target_os = "linux")]
        assert_eq!(unsafe { libc::sched_getcpu() }, 0);
        place_media(MediaThread::Tx, Some(crate::device::MAX_CPU), &s);
        assert_eq!(s.threads()[0].cpu, None, "refused");
        place_media(MediaThread::Tx, None, &s);
        assert_eq!(s.threads()[0].cpu, None);
    })
    .join()
    .unwrap();
}
