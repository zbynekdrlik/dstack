use super::*;

#[test]
fn the_wait_is_the_line_s_second_number() {
    assert_eq!(waited("3960328 2124576 34421512\n"), Some(2_124_576));
    assert_eq!(waited("3960328 0 1"), Some(0));
    assert_eq!(waited("3960328"), None);
    assert_eq!(waited("3960328 5"), None);
    assert_eq!(waited("3960328 x 1"), None);
    assert_eq!(waited("0 0 0"), None, "a kernel that does not count");
    assert_eq!(waited(""), None);
}

#[test]
fn the_largest_growth_between_two_reads_is_taken_once() {
    let mut w = RunWait::new();
    assert_eq!(w.take(), None, "nothing read");
    w.read(0, Some(5_000_000));
    assert_eq!(w.take(), None, "a first read has no growth");
    w.read(0, Some(5_010_000));
    w.read(0, Some(49_010_999));
    w.read(0, Some(49_020_999));
    assert_eq!(w.take(), Some(44_000));
    assert_eq!(w.take(), None, "taken");
    w.read(0, Some(49_023_999));
    assert_eq!(w.take(), Some(3), "from the read before the take");
    w.read(0, Some(1_000));
    assert_eq!(w.take(), Some(0), "a count that went back is no growth");
}

#[test]
fn a_read_after_an_unread_one_is_a_first() {
    let mut w = RunWait::new();
    w.read(0, Some(1_000_000));
    w.read(0, None);
    w.read(0, Some(90_000_000));
    assert_eq!(w.take(), None);
    w.read(0, Some(91_000_000));
    assert_eq!(w.take(), Some(1_000));
}

/// dstack #686: on strih-snv the daemon's loop stood for over three
/// minutes, and the next read showed all the short waits of that time as
/// one of 1.2 s.
#[test]
fn a_growth_over_a_late_tick_is_not_told() {
    let mut w = RunWait::new();
    w.read(1_000_000_000, Some(1_000_000));
    w.read(2_000_000_000, Some(3_000_000));
    assert_eq!(w.take(), Some(2_000), "reads a second apart count");
    w.read(3_000_000_001, Some(90_000_000));
    assert_eq!(w.take(), None, "further apart: a first read again");
    w.read(3_250_000_001, Some(91_000_000));
    assert_eq!(w.take(), Some(1_000));
}

#[test]
fn a_thread_that_is_no_thread_of_ours_has_no_wait() {
    assert_eq!(wait_ns(0), None);
}

/// The count is the kernel's wait for a CPU: two busy threads on one CPU
/// each wait while the other runs.
#[cfg(target_os = "linux")]
#[test]
fn a_thread_kept_off_its_cpu_counts_the_wait() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// This thread on the first CPU it may use; whether it is.
    fn on_one_cpu() -> bool {
        // SAFETY: `set` is a valid, writable cpu_set_t of the size given;
        // pid 0 is the calling thread.
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            let size = std::mem::size_of::<libc::cpu_set_t>();
            if libc::sched_getaffinity(0, size, &mut set) != 0 {
                return false;
            }
            let Some(first) = (0..1024).find(|&cpu| libc::CPU_ISSET(cpu, &set)) else {
                return false;
            };
            libc::CPU_ZERO(&mut set);
            libc::CPU_SET(first, &mut set);
            libc::sched_setaffinity(0, size, &set) == 0
        }
    }

    fn spin(time: Duration) {
        let start = Instant::now();
        while start.elapsed() < time {
            std::hint::spin_loop();
        }
    }

    // Nothing in the scope panics: a panic there would leave the busy
    // thread running and the scope waiting for it.
    let stop = AtomicBool::new(false);
    let (pinned, reads) = std::thread::scope(|scope| {
        let busy = scope.spawn(|| {
            let pinned = on_one_cpu();
            while !stop.load(Ordering::Relaxed) {
                spin(Duration::from_millis(1));
            }
            pinned
        });
        let starved = scope.spawn(|| {
            let pinned = on_one_cpu();
            let before = wait_ns(thread());
            spin(Duration::from_millis(400));
            let after = wait_ns(thread());
            stop.store(true, Ordering::Relaxed);
            (pinned, before, after)
        });
        let (pinned, before, after) = starved.join().unwrap_or_default();
        (busy.join().unwrap_or(false) && pinned, (before, after))
    });
    assert!(pinned, "both threads on one CPU");
    let (Some(before), Some(after)) = reads else {
        panic!("read on Linux: {reads:?}");
    };
    let grew = after - before;
    assert!(grew > 40_000_000, "waited {grew} ns of 400 ms");
}
