// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A device's "preferred leader" setting (dstack #668, for dcontroller):
//! a device that has it set leads the Dante clock before one that has not.
//!
//! The clock status ([`super::parse_clock`]) carries it at 0x06, 0 or 1,
//! and its capabilities say with [`NO_PREFERRED_LEADER`] that a device does
//! not have it. Read beside Dante Controller's Clock Status page and with a
//! write on three devices, 23.12.2026: a Yamaha AIC128-D (capabilities
//! 0x02b4, ticked), a TEAC ML-32D (0x02b4), an ESI planet 22 and a TiGHT AV
//! AU-X2O-DA (0x0294), a Sennheiser EW-DX EM 2 (0x03b4: N/A, the write
//! ignored). The TEAC and the TiGHT took the write within 0.4 s. (netaudio
//! 0.4.2 refuses the TEAC by 0x0020, which Dante Controller does not.)
//!
//! The write is the clock request's opcode in the system-config group
//! (`07 3a 00 21 00 00 00 64`) and the same 60 bytes: a mask of what to set
//! at 0x00 (0x0002, this setting), its value at 0x04. No reply to it is
//! known: the status is read back.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

use super::netconfig::{asker_of, device_mac, id_of};
use super::{
    Ask, CLOCK_REQUEST_BODY, ClockStatus, InfoError, RESEND, ask, on_group, parse_clock, send_from,
};
use crate::info::REQUEST_PORT;

/// The clock capabilities' bit of a device without the setting.
pub const NO_PREFERRED_LEADER: u16 = 0x0100;

/// The setting from the clock status's byte and its capabilities.
pub(super) fn preferred(byte: u8, capabilities: u16) -> Option<bool> {
    match byte {
        _ if capabilities & NO_PREFERRED_LEADER != 0 => None,
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

/// The write's body.
pub(super) fn write_body(on: bool) -> [u8; CLOCK_REQUEST_BODY] {
    let mut b = [0u8; CLOCK_REQUEST_BODY];
    b[0x01] = 0x02;
    b[0x04] = u8::from(on);
    b
}

/// Sets or clears the preferred leader setting of the device at `device`
/// whose clock id is `clock` ([`ClockStatus::device`]), asked from our
/// interface at `iface` (its MAC in the header). Reads the device's clock
/// status first and refuses, unsent ([`InfoError::Invalid`]), another
/// device at the address and one without the setting
/// ([`ClockStatus::preferred_leader`] `None`); a device already set as
/// asked gets no write. Then sends the write once and reads the status
/// every [`RESEND`] until it shows: that status, or
/// [`InfoError::NotConfirmed`] once `wait` has passed.
///
/// The network may take another leader at once, with a time base of its
/// own: every receiver is then silent for seconds. One call, one write: the
/// caller (dcontroller) logs it.
pub fn set_preferred_leader(
    iface: Ipv4Addr,
    device: Ipv4Addr,
    clock: [u8; 6],
    on: bool,
    wait: Duration,
) -> Result<ClockStatus, InfoError> {
    let write = Ask::SetPreferredLeader(on);
    device_mac(clock, write)?;
    let me = asker_of(iface, write)?;
    let sock = on_group(iface, write)?;
    let at = SocketAddrV4::new(device, REQUEST_PORT);
    write_and_confirm(&sock, at, me.mac, clock, on, wait)
}

/// The clock status at `at`: `clock`'s, and with the setting, or an error
/// for `write`.
fn status_of(
    sock: &UdpSocket,
    at: SocketAddrV4,
    clock: [u8; 6],
    write: Ask,
    wait: Duration,
) -> Result<ClockStatus, InfoError> {
    let body = ask(sock, at, None, Ask::Clock, wait)?;
    let status = parse_clock(&body).ok_or(InfoError::Malformed { ask: Ask::Clock })?;
    let refuse = |why| Err(InfoError::Invalid { ask: write, why });
    if status.device != clock {
        return refuse("another device answers at the address (its clock id is not the one given)");
    }
    if status.preferred_leader.is_none() {
        return refuse("the device does not have the preferred leader setting");
    }
    Ok(status)
}

/// [`set_preferred_leader`] on `sock`, the header naming `from` (the
/// asker's MAC). After the write is sent every failed read counts as "not
/// shown yet", as with the port mode (#608).
fn write_and_confirm(
    sock: &UdpSocket,
    at: SocketAddrV4,
    from: [u8; 6],
    clock: [u8; 6],
    on: bool,
    wait: Duration,
) -> Result<ClockStatus, InfoError> {
    let write = Ask::SetPreferredLeader(on);
    let deadline = Instant::now() + wait;
    let before = status_of(sock, at, clock, write, wait)?;
    if before.preferred_leader == Some(on) {
        return Ok(before);
    }
    if Instant::now() + RESEND >= deadline {
        // No time left to read it back: not sent.
        return Err(InfoError::Timeout { ask: Ask::Clock });
    }
    send_from(sock, at, id_of(from), write)?;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(InfoError::NotConfirmed { ask: write });
        }
        match status_of(sock, at, clock, write, left) {
            Ok(s) if s.preferred_leader == Some(on) => return Ok(s),
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(device = %at, error = %e, "the preferred-leader write is sent; the read-back did not confirm it, still trying");
            }
        }
        std::thread::sleep(RESEND.min(left));
    }
}

#[cfg(test)]
mod tests;
