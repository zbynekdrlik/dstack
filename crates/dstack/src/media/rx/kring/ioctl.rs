// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The filter's control device as dasio defines it (`driver/filteruser.h`,
//! `scripts/rxprobe.ps1`): the device path, the IOCTL codes, the bytes of
//! `DASIO_RX_OPEN`, `DASIO_RX_OPENED` and `DASIO_RX_MATCH`, and what each
//! Windows error of the open means ([`fallback_of`]). Pure, so the
//! Windows glue (`kring/windows.rs`) only moves these bytes.

use std::net::SocketAddrV4;

use super::Fallback;

/// The filter's control device.
pub const DEVICE_PATH: &str = r"\\.\dasiopacer";

/// `CTL_CODE(FILE_DEVICE_PHYSICAL_NETCARD, function, METHOD_BUFFERED,
/// access)`.
pub const fn ctl_code(function: u32, access: u32) -> u32 {
    (0x17 << 16) + (access << 14) + (function << 2)
}

/// `FILE_WRITE_ACCESS`.
const WRITE: u32 = 2;
/// Opens the handle's ring (input [`open_input`], output 16 bytes).
pub const IOCTL_RX_OPEN: u32 = ctl_code(23, WRITE);
/// Replaces the ring's whole match table ([`MatchTable::input`]).
pub const IOCTL_RX_MATCH: u32 = ctl_code(24, WRITE);
/// Closes the ring (closing the handle does too).
pub const IOCTL_RX_CLOSE: u32 = ctl_code(25, WRITE);
/// Every open ring's counts (`FILE_ANY_ACCESS`).
pub const IOCTL_RX_STATUS: u32 = ctl_code(26, 0);

/// The most entries of one ring's match table.
pub const MAX_MATCHES: usize = 16;
/// `DASIO_RX_STEAL`: a matched frame is kept from tcpip.
pub const RX_STEAL: u32 = 1;
/// `DASIO_RX_OPENED`'s bytes: the mapping's address and length.
pub const OPENED_BYTES: usize = 16;

/// `DASIO_RX_OPEN`: the adapter's IfIndex, the slot count, the flags (copy
/// mode, or [`RX_STEAL`]), a reserved word and no wake event (the pump
/// reads per block and never waits on the ring).
pub fn open_input(if_index: u32, slots: u32, steal: bool) -> [u8; 24] {
    let mut b = [0u8; 24];
    b[0..4].copy_from_slice(&if_index.to_le_bytes());
    b[4..8].copy_from_slice(&slots.to_le_bytes());
    let flags = if steal { RX_STEAL } else { 0 };
    b[8..12].copy_from_slice(&flags.to_le_bytes());
    b
}

/// `DASIO_RX_OPENED` as the open returned `out`: the mapping's address and
/// bytes; `None` for any other length (an older filter answers the code
/// with success and no output).
pub fn opened(out: &[u8]) -> Option<(u64, u64)> {
    let out: &[u8; OPENED_BYTES] = out.try_into().ok()?;
    let word = |at: usize| {
        let mut w = [0u8; 8];
        w.copy_from_slice(&out[at..at + 8]);
        u64::from_le_bytes(w)
    };
    Some((word(0), word(8)))
}

/// One ring's match table: the pairs it holds and `DASIO_RX_MATCH`'s bytes.
#[derive(Debug, Clone, Copy)]
pub struct MatchTable {
    pairs: [SocketAddrV4; MAX_MATCHES],
    count: usize,
    /// The pairs past [`MAX_MATCHES`] (they read their sockets).
    pub left_out: usize,
}

impl MatchTable {
    /// The pairs the filter is given.
    pub fn pairs(&self) -> &[SocketAddrV4] {
        &self.pairs[..self.count]
    }

    /// `DASIO_RX_MATCH` for them: the count, a reserved word, then each
    /// entry (the address as on the wire, the port as a number, a reserved
    /// word); only the entries named.
    pub fn input(&self) -> ([u8; 8 + 8 * MAX_MATCHES], usize) {
        let mut b = [0u8; 8 + 8 * MAX_MATCHES];
        b[0..4].copy_from_slice(&(self.count as u32).to_le_bytes());
        for (i, pair) in self.pairs().iter().enumerate() {
            let at = 8 + 8 * i;
            b[at..at + 4].copy_from_slice(&pair.ip().octets());
            b[at + 4..at + 6].copy_from_slice(&pair.port().to_le_bytes());
        }
        (b, 8 + 8 * self.count)
    }
}

/// The match table of `pairs` (our flows' destinations, dstack #464's
/// [`super::super::RxDestinations`]) when the filter holds `held` now: the
/// held pairs still wanted keep their places first (a new flow never
/// evicts a running one), then the new ones, at most [`MAX_MATCHES`] with
/// a port (the filter refuses port 0), the rest counted as left out.
pub fn match_table(held: &[SocketAddrV4], pairs: &[SocketAddrV4]) -> MatchTable {
    let mut t = MatchTable {
        pairs: [SocketAddrV4::new(std::net::Ipv4Addr::UNSPECIFIED, 0); MAX_MATCHES],
        count: 0,
        left_out: 0,
    };
    let kept = held.iter().filter(|p| pairs.contains(p));
    let new = pairs.iter().filter(|p| !held.contains(p));
    for &pair in kept.chain(new).filter(|p| p.port() != 0) {
        match t.pairs.get_mut(t.count) {
            Some(cell) => {
                *cell = pair;
                t.count += 1;
            }
            None => t.left_out += 1,
        }
    }
    t
}

/// Which call of the open failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// `CreateFile` of [`DEVICE_PATH`].
    Device,
    /// [`IOCTL_RX_OPEN`].
    Open,
}

/// Windows errors the open's NTSTATUS values arrive as.
pub mod code {
    pub const INVALID_FUNCTION: i32 = 1;
    pub const FILE_NOT_FOUND: i32 = 2;
    pub const PATH_NOT_FOUND: i32 = 3;
    pub const ACCESS_DENIED: i32 = 5;
    /// STATUS_DEVICE_NOT_READY.
    pub const NOT_READY: i32 = 21;
    /// STATUS_NOT_SUPPORTED: `RxRingEnable` is 0 or missing.
    pub const NOT_SUPPORTED: i32 = 50;
    /// STATUS_NOT_FOUND: no adapter with that IfIndex under the filter.
    pub const NOT_FOUND: i32 = 1168;
    /// STATUS_INSUFFICIENT_RESOURCES.
    pub const NO_SYSTEM_RESOURCES: i32 = 1450;
}

/// Why the socket path stays, for a failed `step` with the Windows error
/// `code` (`None`: no code).
pub fn fallback_of(step: Step, code: Option<i32>) -> Fallback {
    match (step, code) {
        (Step::Device, Some(code::FILE_NOT_FOUND | code::PATH_NOT_FOUND)) => Fallback::NoDevice,
        (_, Some(code::ACCESS_DENIED)) => Fallback::NoAccess,
        (Step::Open, Some(code::NOT_SUPPORTED)) => Fallback::SwitchOff,
        (Step::Open, Some(code::NOT_FOUND)) => Fallback::NoAdapter,
        (Step::Open, Some(code::NOT_READY)) => Fallback::NotReady,
        (Step::Open, Some(code::NO_SYSTEM_RESOURCES)) => Fallback::NoRingFree,
        // A filter without kernel RX that refuses the code.
        (Step::Open, Some(code::INVALID_FUNCTION)) => Fallback::OlderFilter,
        (step, code) => Fallback::Failed {
            step,
            code: code.unwrap_or(0),
        },
    }
}
