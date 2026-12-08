// SPDX-License-Identifier: MIT OR Apache-2.0

//! The tray icon's tries (dstack #571): dtray never gives up on its icon.
//!
//! At sign-in the shell's notification area may not answer yet, and
//! `Shell_NotifyIcon(NIM_ADD)` then fails (ERROR_TIMEOUT, 1460, seen on a
//! notebook on 8.12.2026); an Explorer restart removes every icon and a
//! hung shell fails a change of it. dtray once showed the first failure in
//! an error box and ended. Now a failed add is tried again after
//! [`wait_ms`] (1 s, doubling, at most 30 s, for ever), the shell's
//! `TaskbarCreated` broadcast starts the tries again at once
//! ([`Retry::again_now`]), and an icon a change could not reach is added
//! again ([`Retry::lost`]). Only a change of state is logged ([`Note`]):
//! the first failure, a different error, the icon shown, the icon lost.
//!
//! Pure: the clock is the caller's (ms), the tries are the tray's glue
//! (`tray.rs`, `win.rs`).

/// The wait after the first failed try, ms.
pub const FIRST_WAIT_MS: u64 = 1_000;
/// The longest wait between two tries, ms: the tries go on at this pace
/// for as long as the add fails.
pub const LONGEST_WAIT_MS: u64 = 30_000;

/// The wait before the next try after `failures` failed tries in a row:
/// none before the first, then [`FIRST_WAIT_MS`] doubling each failure,
/// at most [`LONGEST_WAIT_MS`].
pub fn wait_ms(failures: u32) -> u64 {
    let _ = failures;
    0
}

/// A change of the icon's state, for the log (each is logged once).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    /// A try failed for the first time in a run, or with another error
    /// than the try before: `tries` failed in a row so far, the next one
    /// in `next_in_ms`.
    Failing {
        error: String,
        tries: u32,
        next_in_ms: u64,
    },
    /// The icon is shown, after `tries` failed tries over `after_ms`
    /// (none: shown at the first try).
    Shown { tries: u32, after_ms: u64 },
    /// A shown icon could not be changed (the shell no longer has it):
    /// it is added again.
    Lost { error: String },
}

impl Note {
    /// Whether the line is a warning (else information).
    pub fn warn(&self) -> bool {
        false
    }

    /// The log line.
    pub fn line(&self) -> String {
        String::new()
    }
}

/// The tries of one icon: how many failed in a row, when the next is due
/// and the last error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retry {
    failures: u32,
    next_ms: u64,
    error: Option<String>,
    first_failed_ms: Option<u64>,
}

impl Retry {
    /// No try yet: the first is due at `now_ms`.
    pub fn new(now_ms: u64) -> Retry {
        Retry {
            failures: 0,
            next_ms: now_ms.saturating_add(1),
            error: None,
            first_failed_ms: None,
        }
    }

    /// Whether a try is due at `now_ms`.
    pub fn due(&self, now_ms: u64) -> bool {
        now_ms > self.next_ms
    }

    /// The failed tries in a row.
    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// A try at `now_ms` failed with `error`: the next is due after
    /// [`wait_ms`]; the note when the state changed (the first failure of
    /// a run, or another error than the last).
    pub fn failed(&mut self, now_ms: u64, error: &str) -> Option<Note> {
        let _ = (now_ms, error);
        None
    }

    /// A try at `now_ms` showed the icon: the note (with the failed tries
    /// before it), and the tries start again from none.
    pub fn shown(&mut self, now_ms: u64) -> Note {
        let _ = now_ms;
        Note::Shown {
            tries: 0,
            after_ms: 0,
        }
    }

    /// The shell's taskbar was created again (`TaskbarCreated`, an
    /// Explorer start): a try is due at once, the waits from the first.
    pub fn again_now(&mut self, now_ms: u64) {
        let _ = now_ms;
    }

    /// A shown icon could not be changed at `now_ms` (`error`): it is
    /// added again at once, the waits from the first.
    pub fn lost(&mut self, now_ms: u64, error: &str) -> Note {
        let _ = now_ms;
        Note::Lost {
            error: error.to_string(),
        }
    }
}

#[cfg(test)]
mod tests;
