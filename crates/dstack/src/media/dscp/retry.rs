// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Opening a handle again until it works (dstack #643). A Dante device in
//! a service started at boot came before Windows' qWave service: the QoS
//! handle was refused once, and its audio left without a priority for the
//! whole run. The calls run on a thread of their own, since one can make
//! Windows start a service and wait for it.

use std::io;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

/// The wait before the first new try.
pub const FIRST_WAIT: Duration = Duration::from_secs(2);

/// The longest wait between two tries: a service switched off for good
/// costs one call a minute.
pub const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// The wait after `wait`: twice as long, at most [`LONGEST_WAIT`].
pub fn next_wait(wait: Duration) -> Duration {
    (wait * 2).min(LONGEST_WAIT)
}

/// A handle being opened again. Dropping it ends the tries.
#[derive(Debug)]
pub struct Retry<H> {
    opened: Receiver<(H, u32)>,
    /// Never sent on: its end tells the thread to stop.
    _running: Sender<()>,
}

impl<H: Send + 'static> Retry<H> {
    /// Asks `open` again on a thread of its own, first after `wait`, until
    /// it gives a handle or this is dropped.
    pub fn start(
        wait: Duration,
        mut open: impl FnMut() -> Result<H, u32> + Send + 'static,
    ) -> io::Result<Self> {
        let (give, opened) = channel();
        let (running, stopped) = channel::<()>();
        std::thread::Builder::new()
            .name("dstack-qos".into())
            .spawn(move || {
                let mut wait = wait;
                for tries in 1.. {
                    if stopped.recv_timeout(wait) != Err(RecvTimeoutError::Timeout) {
                        return;
                    }
                    if let Ok(handle) = open() {
                        // Nobody takes it any more: the handle closes here.
                        let _ = give.send((handle, tries));
                        return;
                    }
                    wait = next_wait(wait);
                }
            })?;
        Ok(Retry {
            opened,
            _running: running,
        })
    }

    /// The handle and the number of new tries it took, once it opened.
    pub fn take(&self) -> Option<(H, u32)> {
        self.opened.try_recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Instant;

    const MS: Duration = Duration::from_millis(1);

    fn soon<T>(mut look: impl FnMut() -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(v) = look() {
                return v;
            }
            assert!(Instant::now() < end, "nothing in 20 s");
            std::thread::sleep(MS);
        }
    }

    #[test]
    fn the_wait_doubles_up_to_the_longest() {
        assert_eq!(next_wait(FIRST_WAIT), Duration::from_secs(4));
        assert_eq!(next_wait(Duration::from_secs(32)), LONGEST_WAIT);
        assert_eq!(next_wait(LONGEST_WAIT), LONGEST_WAIT);
    }

    #[test]
    fn it_asks_until_the_handle_opens_then_no_more() {
        let asked = Arc::new(AtomicU32::new(0));
        let count = Arc::clone(&asked);
        let retry = Retry::start(MS, move || match count.fetch_add(1, Ordering::Relaxed) {
            0 | 1 => Err(21),
            _ => Ok("handle"),
        })
        .unwrap();
        assert_eq!(soon(|| retry.take()), ("handle", 3));
        assert_eq!(retry.take(), None);
        assert_eq!(asked.load(Ordering::Relaxed), 3);
    }

    /// The closure is dropped when the thread ends: its counter tells.
    #[test]
    fn dropping_it_ends_the_tries() {
        let alive = Arc::new(());
        let held = Arc::clone(&alive);
        let retry = Retry::<()>::start(Duration::from_secs(3600), move || {
            let _ = &held;
            Err(21)
        })
        .unwrap();
        assert_eq!(Arc::strong_count(&alive), 2);
        drop(retry);
        soon(|| (Arc::strong_count(&alive) == 1).then_some(()));
    }
}
