// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The test program's one lock (dstack #654). Cargo runs test programs one
//! after another, but one program's tests at once: with the old files as
//! modules of one program, the lock keeps what their own processes gave.
//! Held by each test that runs a device or binds a fixed port (the Dante
//! ports, 5353), judges real time, or loads a CPU for seconds, so no such
//! test meets another. Shared by path with the other crates' `tests/it`.

use std::sync::{Mutex, MutexGuard, PoisonError};

static ONE_DEVICE: Mutex<()> = Mutex::new(());

/// The lock, held until dropped. A type of its own: a test on its own
/// current-thread runtime may hold it across an await.
pub(crate) struct Held(#[expect(dead_code, reason = "held, never read")] MutexGuard<'static, ()>);

/// Waits for the lock and holds it: a test's first statement, before any
/// clock of its own runs. One a failed test poisoned is taken over, so its
/// failure does not fail the rest.
pub(crate) fn hold() -> Held {
    Held(ONE_DEVICE.lock().unwrap_or_else(PoisonError::into_inner))
}
