// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The last step of the main audio's threads where MMCSS is off (dstack
//! #696). TIME_CRITICAL is 15, and 15 is also what Windows lends a thread
//! that waited 4 to 5 s for a processor: equal levels do not preempt each
//! other, so the sound waited for that thread's whole time slice.

/// The level asked: the bottom of what MMCSS gives "Pro Audio" (23 to 26),
/// above every ordinary and every lent level (at most 15), below the
/// threads of a program in the real-time class (dsync, dasio: 24 and up).
pub const LIFTED: i32 = 23;

/// The step over the system's calls: `read` the thread's level, `set` it to
/// [`LIFTED`], read it again. A thread already as high stays (TIME_CRITICAL
/// is 31 in a process of the real-time class); a level read back under the
/// one asked is an error, whatever `set` answered.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn go_above(
    mut read: impl FnMut() -> std::io::Result<i32>,
    set: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<i32> {
    let now = read()?;
    if now >= LIFTED {
        return Ok(now);
    }
    set()?;
    match read()? {
        got if got >= LIFTED => Ok(got),
        got => Err(std::io::Error::other(format!(
            "accepted, but the level reads {got}"
        ))),
    }
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::lift_above_lent;

/// On Windows: the calling thread at [`LIFTED`], for its life or until its
/// priority is set again; the level read back. A thread already higher
/// stays there. It needs the right "Increase
/// scheduling priority" (an elevated administrator has it); refused, the
/// thread keeps its priority. Elsewhere always `Unsupported`.
#[cfg(not(windows))]
pub fn lift_above_lent() -> std::io::Result<i32> {
    Err(std::io::ErrorKind::Unsupported.into())
}
