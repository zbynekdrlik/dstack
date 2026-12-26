// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The main audio's threads beside a starved program, on a real Windows
//! (dstack #696): a thread that finds no processor for 4 to 5 s gets level
//! 15 for one time slice, and TIME_CRITICAL (15) does not preempt it.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use dstack::media::tx::{WINDOWS_TIME_CRITICAL, lift_above_lent};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, GetCurrentThread, INFINITE,
    SetThreadAffinityMask, SetThreadPriority, SetWaitableTimer, THREAD_PRIORITY_ABOVE_NORMAL,
    THREAD_PRIORITY_IDLE, TIMER_ALL_ACCESS, WaitForSingleObject,
};

/// A run ends when Windows has lent the starved thread its second slice
/// (after about 5 s without a processor each), at the latest after this.
const LONGEST: Duration = Duration::from_secs(40);
/// Busy threads on the processor: one alone leaves gaps in which the
/// starved one runs at its own level, so that nothing is ever lent (GitHub's
/// machine, 26.12.2026: 14 such gaps in 20 s; none with four).
const BUSY: usize = 4;
/// What a sound thread above the lent level may wait for it. A lent slice
/// was 31 to 33 ms on GitHub's machine; a hypervisor's stall stops the
/// starved thread too and does not count.
const LIMIT_US: u64 = 5_000;

/// The calling thread on the test's one processor, at `level`.
fn settle(cpu: usize, level: i32) {
    // SAFETY: the calling thread's pseudo handle, both calls.
    unsafe {
        assert_ne!(SetThreadAffinityMask(GetCurrentThread(), 1 << cpu), 0);
        assert_ne!(SetThreadPriority(GetCurrentThread(), level), 0);
    }
}

/// A timer that ends within a millisecond (a plain sleep ends on the 15.6 ms
/// tick, and what runs until then holds nobody).
struct Timer(HANDLE);

impl Timer {
    fn new() -> Self {
        // SAFETY: no attributes, no name; the handle is checked and closed
        // in `drop`.
        let timer = unsafe {
            CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        assert!(!timer.is_null(), "{}", std::io::Error::last_os_error());
        Timer(timer)
    }

    fn wait(&self, us: i64) {
        let due = -us * 10;
        // SAFETY: the timer is open; `due` outlives the call; no callback.
        unsafe {
            assert_ne!(
                SetWaitableTimer(self.0, &raw const due, 0, None, std::ptr::null(), 0),
                0
            );
            assert_eq!(WaitForSingleObject(self.0, INFINITE), 0);
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        // SAFETY: opened in `new`, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// The longest time the starved thread ran on after a sound thread's sleep
/// was over, us, and how often the starved thread got the processor.
fn held_us(lift: bool) -> (u64, u64) {
    let cpu = std::thread::available_parallelism().unwrap().get().min(64) - 1;
    let start = Instant::now();
    let now_us = || start.elapsed().as_micros() as u64;
    let (stop, ran_at, turns) = (AtomicBool::new(false), AtomicU64::new(0), AtomicU64::new(0));
    let worst = std::thread::scope(|s| {
        for _ in 0..BUSY {
            s.spawn(|| {
                settle(cpu, THREAD_PRIORITY_ABOVE_NORMAL);
                while !stop.load(Relaxed) {
                    std::hint::spin_loop();
                }
            });
        }
        // The starved one: it says when it last ran.
        s.spawn(|| {
            settle(cpu, THREAD_PRIORITY_IDLE);
            let mut last = now_us();
            while !stop.load(Relaxed) {
                let now = now_us();
                if now - last > 1_000_000 {
                    turns.fetch_add(1, Relaxed);
                }
                last = now;
                ran_at.store(now, Relaxed);
            }
        });
        let sound = s.spawn(|| {
            settle(cpu, WINDOWS_TIME_CRITICAL);
            if lift {
                let level = lift_above_lent().expect("the CI account may raise priorities");
                assert!(level > WINDOWS_TIME_CRITICAL, "level {level}");
            }
            let timer = Timer::new();
            let mut worst = 0;
            while turns.load(Relaxed) < 2 && start.elapsed() < LONGEST {
                let due = now_us() + 2_000;
                timer.wait(2_000);
                worst = worst.max(ran_at.load(Relaxed).saturating_sub(due));
            }
            worst
        });
        let worst = sound.join();
        // Also after a panic: the scope waits for the others.
        stop.store(true, Relaxed);
        worst.unwrap()
    });
    (worst, turns.load(Relaxed))
}

#[test]
fn a_starved_program_does_not_hold_the_main_audio() {
    let _one = crate::one_device::hold();
    let (before, _) = held_us(false);
    let (held, turns) = held_us(true);
    println!("held by a starved thread: {before} us at 15, {held} us lifted, {turns} turns");
    assert!(
        turns == 2,
        "Windows lent the starved thread nothing: the run shows nothing"
    );
    // The control: at 15 the starved thread does hold the sound thread.
    assert!(
        before > LIMIT_US,
        "at level 15 held only {before} us: the run shows nothing"
    );
    assert!(held < LIMIT_US, "held {held} us (at level 15: {before} us)");
}
