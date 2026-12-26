// SPDX-License-Identifier: MIT OR Apache-2.0

//! The clocks an application's device can run on (dstack #701).

use dstack::host::ClockSource;

/// Where a link's media clock takes its time from. The dsync service alone
/// ([`ClockSource::Dsync`]) is no choice here: it gives no time while the
/// service has no date, so SongPlayer's device sent nothing for as long as
/// the PC that serves the date was off, with PTP locked (dstack #701).
///
/// ```compile_fail
/// let alone = dlink::Clock::Dsync;
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Clock {
    /// The device follows Dante PTP in its own process, and takes the PC's
    /// dsync service only while it is not locked itself.
    #[default]
    Linked,
    /// TEST ONLY: this machine's own clock, for a device with no PTP
    /// network (CI).
    System,
}

impl From<Clock> for ClockSource {
    fn from(clock: Clock) -> Self {
        match clock {
            Clock::Linked => ClockSource::Linked,
            Clock::System => ClockSource::System,
        }
    }
}
