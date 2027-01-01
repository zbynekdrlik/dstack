// SPDX-License-Identifier: MIT OR Apache-2.0

//! The priority of a sound card's callback thread (dstack #737). cpal makes
//! that thread and leaves it at its process's level, so on a PC whose
//! programs share two processors it waited past WASAPI's buffer and the card
//! played 8 ms of silence, up to five times a minute. Each program's data
//! callback therefore raises its own thread on its first call
//! ([`RaiseOnce`]), by the steps of the dlink device's media threads
//! ([`dstack::media::tx::take_priority_for_callback`]): dlisten's output and
//! dsend's loopback capture (dstack #198) alike.

/// The raise itself, for [`RaiseOnce::on_call`].
pub use dstack::media::tx::take_priority_for_callback as take_priority;
use dstack::media::tx::{MmcssError, joined_task};

/// What the raise got: MMCSS's answer, and the thread's level read back last.
pub type Got = (Result<u32, MmcssError>, Option<i32>);

/// A callback thread's one-time raise: each stream (one opened again too)
/// has its own thread and its own `RaiseOnce`.
#[derive(Debug)]
pub struct RaiseOnce {
    /// The thread's name in the log line.
    what: &'static str,
    raised: bool,
}

impl RaiseOnce {
    /// For the thread the log calls `what`.
    pub fn of(what: &'static str) -> Self {
        RaiseOnce {
            what,
            raised: false,
        }
    }

    /// On every callback: runs `raise` on the first call only, and returns
    /// its log line then ([`line()`]); `None` on the calls after.
    pub fn on_call(&mut self, raise: impl FnOnce() -> Got) -> Option<(bool, String)> {
        if std::mem::replace(&mut self.raised, true) {
            return None;
        }
        let (joined, read) = raise();
        Some(line(self.what, &joined, read))
    }
}

/// The log line of a raise: whether it is the info line (in MMCSS) rather
/// than a warning, and the text, with MMCSS's task index and the level read
/// back (`-` where not read). Out of MMCSS (it refused, or is off on the PC:
/// dstack #461, task index 4294967295) the thread runs at the level read
/// within its process's class; in it with AVRT_PRIORITY_HIGH refused
/// (dstack #281), at the task's default priority.
pub fn line(what: &str, joined: &Result<u32, MmcssError>, read: Option<i32>) -> (bool, String) {
    let level = read.map_or_else(|| "-".to_string(), |r| r.to_string());
    let in_mmcss = joined_task(joined, read).is_some();
    match joined {
        Err(MmcssError::Join(e)) => (
            false,
            format!(
                "MMCSS refused the {what} ({e}): \
                 it runs at priority {level} of its process's class"
            ),
        ),
        Ok(index) | Err(MmcssError::Priority { index, .. }) if !in_mmcss => (
            false,
            format!(
                "MMCSS raised nothing for the {what} (task index {index}): \
                 it runs at priority {level} of its process's class"
            ),
        ),
        Ok(index) => (
            true,
            format!("the {what} runs in MMCSS Pro Audio (task index {index}, priority {level})"),
        ),
        Err(MmcssError::Priority { index, error }) => (
            false,
            format!(
                "the {what} runs in MMCSS Pro Audio (task index {index}, priority {level}), \
                 but AVRT_PRIORITY_HIGH was refused ({error}): \
                 it runs at the task's default priority"
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// dstack #198, #737: the thread is raised on the stream's first
    /// callback and never again; another stream's thread is raised again.
    #[test]
    fn a_callback_thread_is_raised_once_on_its_first_call() {
        let mut once = RaiseOnce::of("output thread");
        let mut calls = 0;
        let mut lines = Vec::new();
        for _ in 0..3 {
            lines.push(once.on_call(|| {
                calls += 1;
                (Ok(7), Some(19))
            }));
        }
        assert_eq!(calls, 1);
        assert_eq!(
            lines,
            [Some(line("output thread", &Ok(7), Some(19))), None, None]
        );
        let mut other = RaiseOnce::of("output thread");
        assert!(other.on_call(|| (Ok(3), None)).is_some());
    }

    #[test]
    fn the_line_names_the_thread_its_task_and_its_level() {
        let warned = |text: &str| (false, text.to_string());
        assert_eq!(
            line("output thread", &Ok(2), Some(19)),
            (
                true,
                "the output thread runs in MMCSS Pro Audio (task index 2, priority 19)".to_string()
            )
        );
        assert_eq!(
            line("output thread", &Ok(2), None),
            (
                true,
                "the output thread runs in MMCSS Pro Audio (task index 2, priority -)".to_string()
            )
        );
        let refused = std::io::Error::other("the service is stopped");
        assert_eq!(
            line(
                "loopback capture thread",
                &Err(MmcssError::Join(refused)),
                Some(2)
            ),
            warned(
                "MMCSS refused the loopback capture thread (the service is stopped): \
                 it runs at priority 2 of its process's class"
            )
        );
        let priority = |index| MmcssError::Priority {
            index,
            error: std::io::Error::other("access denied"),
        };
        assert_eq!(
            line("output thread", &Err(priority(5)), Some(18)),
            warned(
                "the output thread runs in MMCSS Pro Audio (task index 5, priority 18), \
                 but AVRT_PRIORITY_HIGH was refused (access denied): \
                 it runs at the task's default priority"
            )
        );
        // dstack #461: with MMCSS off the join gives task index u32::MAX
        // and raises nothing; a read-back not above HIGHEST is no join.
        let nothing = |index: u32, level: &str| {
            (
                false,
                format!(
                    "MMCSS raised nothing for the output thread (task index {index}): \
                     it runs at priority {level} of its process's class"
                ),
            )
        };
        assert_eq!(
            line("output thread", &Ok(u32::MAX), None),
            nothing(u32::MAX, "-")
        );
        assert_eq!(line("output thread", &Ok(2), Some(2)), nothing(2, "2"));
        assert_eq!(
            line("output thread", &Err(priority(u32::MAX)), Some(18)),
            nothing(u32::MAX, "18")
        );
    }
}
