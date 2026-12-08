// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

const BUSY: &str = "This operation returned because the timeout period expired. (os error 1460)";
const OTHER: &str = "Access is denied. (os error 5)";

/// The wait the tries scheduled after a failure at `at`.
fn next_wait(r: &Retry, at: u64) -> u64 {
    (at..at + 2 * LONGEST_WAIT_MS)
        .find(|&t| r.due(t))
        .expect("a try is due within twice the longest wait")
        - at
}

#[test]
fn the_waits_double_from_one_second_to_thirty_and_stay_there() {
    assert_eq!(wait_ms(0), 0);
    assert_eq!(wait_ms(1), 1_000);
    assert_eq!(wait_ms(2), 2_000);
    assert_eq!(wait_ms(3), 4_000);
    assert_eq!(wait_ms(4), 8_000);
    assert_eq!(wait_ms(5), 16_000);
    assert_eq!(wait_ms(6), 30_000);
    assert_eq!(wait_ms(7), 30_000);
    assert_eq!(wait_ms(64), 30_000);
    assert_eq!(wait_ms(u32::MAX), 30_000);
}

#[test]
fn the_first_try_is_due_at_once() {
    let r = Retry::new(5_000);
    assert!(r.due(5_000));
    assert!(!r.due(4_999));
    assert_eq!(r.failures(), 0);
}

#[test]
fn a_failed_add_is_tried_again_after_the_wait() {
    // The owner's sign-in (8.12.2026): the first add timed out (1460).
    let mut r = Retry::new(0);
    r.failed(0, BUSY);
    assert!(!r.due(999));
    assert!(r.due(1_000));
    r.failed(1_000, BUSY);
    assert_eq!(next_wait(&r, 1_000), 2_000);
    r.failed(3_000, BUSY);
    assert_eq!(next_wait(&r, 3_000), 4_000);
    assert_eq!(r.failures(), 3);
}

#[test]
fn the_tries_never_stop() {
    let mut r = Retry::new(0);
    let mut now = 0;
    for _ in 0..1_000 {
        assert!(r.due(now));
        r.failed(now, BUSY);
        now += next_wait(&r, now);
    }
    assert_eq!(r.failures(), 1_000);
    assert_eq!(next_wait(&r, now - LONGEST_WAIT_MS), LONGEST_WAIT_MS);
}

#[test]
fn only_a_change_of_state_is_logged() {
    let mut r = Retry::new(0);
    assert_eq!(
        r.failed(0, BUSY),
        Some(Note::Failing {
            error: BUSY.to_string(),
            tries: 1,
            next_in_ms: 1_000,
        })
    );
    // The same error again: the state did not change.
    assert_eq!(r.failed(1_000, BUSY), None);
    assert_eq!(r.failed(3_000, BUSY), None);
    // Another error is a new state, with the tries so far.
    assert_eq!(
        r.failed(7_000, OTHER),
        Some(Note::Failing {
            error: OTHER.to_string(),
            tries: 4,
            next_in_ms: 8_000,
        })
    );
    assert_eq!(r.failed(15_000, OTHER), None);
    // Back to the first error: a change too.
    assert_eq!(
        r.failed(31_000, BUSY),
        Some(Note::Failing {
            error: BUSY.to_string(),
            tries: 6,
            next_in_ms: 30_000,
        })
    );
}

#[test]
fn the_icon_shown_after_failures_says_how_many_and_how_long() {
    let mut r = Retry::new(10_000);
    r.failed(10_000, BUSY);
    r.failed(11_000, BUSY);
    r.failed(13_000, BUSY);
    assert_eq!(
        r.shown(17_500),
        Note::Shown {
            tries: 3,
            after_ms: 7_500,
        }
    );
    assert_eq!(r.failures(), 0);
}

#[test]
fn the_icon_shown_at_the_first_try_has_no_failures() {
    let mut r = Retry::new(10_000);
    assert_eq!(
        r.shown(10_200),
        Note::Shown {
            tries: 0,
            after_ms: 0,
        }
    );
}

#[test]
fn after_the_icon_was_shown_a_new_failure_starts_from_the_first_wait() {
    let mut r = Retry::new(0);
    for t in [0, 1_000, 3_000, 7_000, 15_000, 31_000, 61_000] {
        r.failed(t, BUSY);
    }
    r.shown(91_000);
    // The same error as before the icon was shown is a change again.
    assert_eq!(
        r.failed(200_000, BUSY),
        Some(Note::Failing {
            error: BUSY.to_string(),
            tries: 1,
            next_in_ms: 1_000,
        })
    );
    assert_eq!(next_wait(&r, 200_000), 1_000);
    assert_eq!(
        r.shown(201_000),
        Note::Shown {
            tries: 1,
            after_ms: 1_000,
        }
    );
}

#[test]
fn a_taskbar_created_tries_at_once_and_the_waits_start_again() {
    let mut r = Retry::new(0);
    for t in [0, 1_000, 3_000, 7_000, 15_000, 31_000] {
        r.failed(t, BUSY);
    }
    // The next try would be 30 s away: Explorer starting says go now.
    assert!(!r.due(31_001));
    r.again_now(31_001);
    assert!(r.due(31_001));
    assert_eq!(r.failures(), 0);
    // A failure right after it is a new run: logged, the first wait.
    assert_eq!(
        r.failed(31_001, BUSY),
        Some(Note::Failing {
            error: BUSY.to_string(),
            tries: 1,
            next_in_ms: 1_000,
        })
    );
}

#[test]
fn a_lost_icon_is_added_again_at_once() {
    let mut r = Retry::new(0);
    r.shown(0);
    assert_eq!(
        r.lost(60_000, OTHER),
        Note::Lost {
            error: OTHER.to_string(),
        }
    );
    assert!(r.due(60_000));
    assert_eq!(
        r.failed(60_000, BUSY),
        Some(Note::Failing {
            error: BUSY.to_string(),
            tries: 1,
            next_in_ms: 1_000,
        })
    );
    assert_eq!(
        r.shown(61_000),
        Note::Shown {
            tries: 1,
            after_ms: 1_000,
        }
    );
}

#[test]
fn an_icon_lost_again_soon_waits_before_it_is_added_again() {
    // A shell that takes the add and refuses every change: each change
    // (up to one a second) would add it again at once, for ever.
    let mut r = Retry::new(0);
    r.shown(0);
    r.lost(1_000, OTHER);
    assert!(r.due(1_000));
    r.shown(1_000);
    r.lost(2_000, OTHER);
    assert!(!r.due(2_999));
    assert!(r.due(3_000));
    r.shown(3_000);
    r.lost(4_000, OTHER);
    assert_eq!(next_wait(&r, 4_000), 2_000);
    r.shown(6_000);
    r.lost(7_000, OTHER);
    assert_eq!(next_wait(&r, 7_000), 4_000);
    // A failure of the add after a loss is a run of its own.
    assert_eq!(
        r.failed(11_000, BUSY),
        Some(Note::Failing {
            error: BUSY.to_string(),
            tries: 1,
            next_in_ms: 1_000,
        })
    );
}

#[test]
fn an_icon_that_lasted_is_added_again_at_once_when_lost() {
    let mut r = Retry::new(0);
    r.shown(0);
    r.lost(1_000, OTHER);
    r.shown(1_000);
    r.lost(2_000, OTHER);
    r.shown(3_000);
    // Shown for the longest wait exactly: it lasted, the losses start again.
    r.lost(3_000 + LONGEST_WAIT_MS, OTHER);
    assert!(r.due(3_000 + LONGEST_WAIT_MS));
    r.shown(3_000 + LONGEST_WAIT_MS);
    // One ms short of it: lost again soon, the first wait.
    r.lost(3_000 + 2 * LONGEST_WAIT_MS - 1, OTHER);
    assert_eq!(next_wait(&r, 3_000 + 2 * LONGEST_WAIT_MS - 1), 1_000);
}

#[test]
fn a_taskbar_created_forgets_the_losses() {
    let mut r = Retry::new(0);
    r.shown(0);
    r.lost(1_000, OTHER);
    r.shown(1_000);
    r.lost(2_000, OTHER);
    r.again_now(2_500);
    assert!(r.due(2_500));
    r.shown(2_500);
    r.lost(3_000, OTHER);
    assert!(r.due(3_000));
}

#[test]
fn a_clock_past_the_end_still_tries() {
    let mut r = Retry::new(u64::MAX - 10);
    r.failed(u64::MAX - 10, BUSY);
    assert!(r.due(u64::MAX));
    assert_eq!(
        r.shown(u64::MAX),
        Note::Shown {
            tries: 1,
            after_ms: 10,
        }
    );
}

#[test]
fn the_lines_say_what_happened_and_what_comes() {
    let failing = Note::Failing {
        error: BUSY.to_string(),
        tries: 2,
        next_in_ms: 2_000,
    };
    assert!(failing.warn());
    assert_eq!(
        failing.line(),
        format!(
            "dtray: the tray icon could not be added ({BUSY}); 2 tries failed, the next in 2 s, and so on until it is shown"
        )
    );
    let first = Note::Failing {
        error: BUSY.to_string(),
        tries: 1,
        next_in_ms: 1_000,
    };
    assert_eq!(
        first.line(),
        format!(
            "dtray: the tray icon could not be added ({BUSY}); 1 try failed, the next in 1 s, and so on until it is shown"
        )
    );
    let lost = Note::Lost {
        error: OTHER.to_string(),
    };
    assert!(lost.warn());
    assert_eq!(
        lost.line(),
        format!("dtray: the tray icon is gone ({OTHER}); it is added again")
    );
    let at_once = Note::Shown {
        tries: 0,
        after_ms: 0,
    };
    assert!(!at_once.warn());
    assert_eq!(at_once.line(), "dtray: the tray icon is shown");
    let later = Note::Shown {
        tries: 5,
        after_ms: 31_250,
    };
    assert!(!later.warn());
    assert_eq!(
        later.line(),
        "dtray: the tray icon is shown, after 5 failed tries over 31.2 s"
    );
    let one = Note::Shown {
        tries: 1,
        after_ms: 1_000,
    };
    assert_eq!(
        one.line(),
        "dtray: the tray icon is shown, after 1 failed try over 1.0 s"
    );
}
