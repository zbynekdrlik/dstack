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
    match failures.checked_sub(1) {
        None => 0,
        // 2^5 s is past the longest wait already: a larger shift only
        // overflows.
        Some(doublings) => (FIRST_WAIT_MS << doublings.min(5)).min(LONGEST_WAIT_MS),
    }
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
        !matches!(self, Note::Shown { .. })
    }

    /// The log line.
    pub fn line(&self) -> String {
        match self {
            Note::Failing {
                error,
                tries,
                next_in_ms,
            } => format!(
                "dtray: the tray icon could not be added ({error}); {tries} {} failed, the next in {} s, and so on until it is shown",
                if *tries == 1 { "try" } else { "tries" },
                next_in_ms / 1_000
            ),
            Note::Shown { tries: 0, .. } => "dtray: the tray icon is shown".to_string(),
            Note::Shown { tries, after_ms } => format!(
                "dtray: the tray icon is shown, after {tries} failed {} over {}.{} s",
                if *tries == 1 { "try" } else { "tries" },
                after_ms / 1_000,
                after_ms % 1_000 / 100
            ),
            Note::Lost { error } => {
                format!("dtray: the tray icon is gone ({error}); it is added again")
            }
        }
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
    /// Icons lost in a row: each shown for less than [`LONGEST_WAIT_MS`]
    /// before it was lost ([`Retry::lost`]).
    losses: u32,
    /// When the icon was last shown.
    shown_ms: Option<u64>,
}

impl Retry {
    /// No try yet: the first is due at `now_ms`.
    pub fn new(now_ms: u64) -> Retry {
        Retry {
            failures: 0,
            next_ms: now_ms,
            error: None,
            first_failed_ms: None,
            losses: 0,
            shown_ms: None,
        }
    }

    /// Whether a try is due at `now_ms`.
    pub fn due(&self, now_ms: u64) -> bool {
        now_ms >= self.next_ms
    }

    /// The failed tries in a row.
    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// A try at `now_ms` failed with `error`: the next is due after
    /// [`wait_ms`]; the note when the state changed (the first failure of
    /// a run, or another error than the last).
    pub fn failed(&mut self, now_ms: u64, error: &str) -> Option<Note> {
        self.failures = self.failures.saturating_add(1);
        let next_in_ms = wait_ms(self.failures);
        self.next_ms = now_ms.saturating_add(next_in_ms);
        self.first_failed_ms.get_or_insert(now_ms);
        if self.error.as_deref() == Some(error) {
            return None;
        }
        self.error = Some(error.to_string());
        Some(Note::Failing {
            error: error.to_string(),
            tries: self.failures,
            next_in_ms,
        })
    }

    /// A try at `now_ms` showed the icon: the note (with the failed tries
    /// before it), and the tries start again from none (the losses in a
    /// row are kept: [`Retry::lost`]).
    pub fn shown(&mut self, now_ms: u64) -> Note {
        let note = Note::Shown {
            tries: self.failures,
            after_ms: self
                .first_failed_ms
                .map_or(0, |first| now_ms.saturating_sub(first)),
        };
        *self = Retry {
            losses: self.losses,
            shown_ms: Some(now_ms),
            ..Retry::new(now_ms)
        };
        note
    }

    /// The shell's taskbar was created again (`TaskbarCreated`, an
    /// Explorer start): a try is due at once, the waits from the first.
    pub fn again_now(&mut self, now_ms: u64) {
        *self = Retry::new(now_ms);
    }

    /// A shown icon could not be changed at `now_ms` (`error`): it is
    /// added again, the failed tries from none. At once when it had been
    /// shown for [`LONGEST_WAIT_MS`] or more; an icon lost again sooner
    /// (a shell that takes the add but refuses each change) waits
    /// [`wait_ms`] of its losses in a row before it, so a change a second
    /// cannot make an add and two log lines a second.
    pub fn lost(&mut self, now_ms: u64, error: &str) -> Note {
        let lasted = self
            .shown_ms
            .is_none_or(|at| now_ms.saturating_sub(at) >= LONGEST_WAIT_MS);
        let earlier = if lasted { 0 } else { self.losses };
        *self = Retry {
            losses: earlier.saturating_add(1),
            next_ms: now_ms.saturating_add(wait_ms(earlier)),
            ..Retry::new(now_ms)
        };
        Note::Lost {
            error: error.to_string(),
        }
    }
}

#[cfg(test)]
mod tests;
