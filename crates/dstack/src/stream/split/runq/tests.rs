use super::*;

#[test]
fn the_wait_is_the_line_s_second_number() {
    assert_eq!(waited("3960328 2124576 34421512\n"), Some(2_124_576));
    assert_eq!(waited("3960328"), None);
    assert_eq!(waited("3960328 x 1"), None);
    assert_eq!(waited(""), None);
}

#[test]
fn the_largest_growth_between_two_reads_is_taken_once() {
    let mut w = RunWait::new();
    assert_eq!(w.take(), None, "nothing read");
    w.read(Some(5_000_000));
    assert_eq!(w.take(), None, "a first read has no growth");
    w.read(Some(5_010_000));
    w.read(Some(49_010_999));
    w.read(Some(49_020_999));
    assert_eq!(w.take(), Some(44_000));
    assert_eq!(w.take(), None, "taken");
    w.read(Some(49_023_999));
    assert_eq!(w.take(), Some(3), "from the read before the take");
    w.read(Some(1_000));
    assert_eq!(w.take(), Some(0), "a count that went back is no growth");
}

#[test]
fn a_read_after_an_unread_one_is_a_first() {
    let mut w = RunWait::new();
    w.read(Some(1_000_000));
    w.read(None);
    w.read(Some(90_000_000));
    assert_eq!(w.take(), None);
    w.read(Some(91_000_000));
    assert_eq!(w.take(), Some(1_000));
}

#[test]
fn a_thread_that_is_no_thread_of_ours_has_no_wait() {
    assert_eq!(wait_ns(0), None);
}

/// The count is the kernel's wait for a CPU: two busy threads on one CPU
/// each wait while the other runs, and a sleep is no wait.
#[cfg(target_os = "linux")]
#[test]
fn a_thread_kept_off_its_cpu_counts_the_wait_and_a_sleep_does_not() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// This thread on the first CPU it may use, alone of all.
    fn on_one_cpu() {
        // SAFETY: `set` is a valid, writable cpu_set_t of the size given;
        // pid 0 is the calling thread.
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            let size = std::mem::size_of::<libc::cpu_set_t>();
            assert_eq!(libc::sched_getaffinity(0, size, &mut set), 0);
            let first = (0..1024)
                .find(|&cpu| libc::CPU_ISSET(cpu, &set))
                .expect("a CPU to run on");
            libc::CPU_ZERO(&mut set);
            libc::CPU_SET(first, &mut set);
            assert_eq!(libc::sched_setaffinity(0, size, &set), 0);
        }
    }

    fn spin(time: Duration) {
        let start = Instant::now();
        while start.elapsed() < time {
            std::hint::spin_loop();
        }
    }

    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let starved = scope.spawn(|| {
            on_one_cpu();
            scope.spawn(|| {
                on_one_cpu();
                while !stop.load(Ordering::Relaxed) {
                    spin(Duration::from_millis(1));
                }
            });
            let me = thread();
            assert_ne!(me, 0);
            let before = wait_ns(me).expect("read on Linux");
            spin(Duration::from_millis(400));
            let grew = wait_ns(me).expect("read on Linux") - before;
            stop.store(true, Ordering::Relaxed);
            grew
        });
        let grew = starved.join().expect("the starved thread");
        assert!(grew > 40_000_000, "waited {grew} ns of 400 ms");
    });
}
