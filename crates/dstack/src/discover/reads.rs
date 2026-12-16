// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The discovery thread's reads and its time: a socket or the daemon's tap
//! drained with each datagram's source (dstack #206, #442, #527).

use std::net::Ipv4Addr;
use std::time::{Duration, Instant, SystemTime};

use super::READ_WAIT;
use super::answers;
use crate::announce::mdns::Listener;
use crate::subscribe::instance::port::Recv;

/// The discovery thread's time: ns since `origin`, whose wall clock was
/// `wall`.
#[derive(Debug, Clone, Copy)]
pub(super) struct Clock {
    pub(super) origin: Instant,
    wall: SystemTime,
}

impl Clock {
    pub(super) fn now() -> Self {
        Clock {
            origin: Instant::now(),
            wall: SystemTime::now(),
        }
    }

    pub(super) fn ns(&self) -> u64 {
        now_ns(self.origin)
    }

    pub(super) fn wall(&self, ns: u64) -> SystemTime {
        answers::wall_at(self.wall, ns)
    }
}

/// ns since `origin`.
pub(super) fn now_ns(origin: Instant) -> u64 {
    u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// Reads `sock` (a socket, or a sweeper's [`crate::subscribe::instance::port::Port`])
/// while it has datagrams and `until` has not passed, handing
/// each to `take`. A read that waits [`READ_WAIT`] with nothing (dstack
/// #454: [`crate::recv`], no read timeout on Windows) or fails ends it. A busy group is read as fast
/// as it comes (dstack #206: one datagram a pass read about 20 a second
/// against dev1's 30, and the kernel dropped the rest, goodbyes among
/// them).
pub(super) fn drain(
    sock: &impl Recv,
    buf: &mut [u8],
    until: Instant,
    mut take: impl FnMut(&[u8], Option<Ipv4Addr>),
) {
    while !until.saturating_duration_since(Instant::now()).is_zero() {
        let Ok(Some((n, from))) = sock.recv_within(buf, READ_WAIT) else {
            break;
        };
        take(&buf[..n], v4(from));
    }
}

/// The IPv4 address of a datagram's source.
fn v4(from: std::net::SocketAddr) -> Option<Ipv4Addr> {
    match from {
        std::net::SocketAddr::V4(at) => Some(*at.ip()),
        std::net::SocketAddr::V6(_) => None,
    }
}

/// Reads the daemon's tap `heard` while it hands datagrams on and `until`
/// has not passed, each to `take`, as [`drain`] reads a socket: a wait of
/// at most `wait` ([`READ_WAIT`] in a round; never past `until`) with
/// nothing ends it.
pub(super) fn drain_tap(
    heard: &Listener,
    until: Instant,
    wait: Duration,
    mut take: impl FnMut(&[u8], Option<Ipv4Addr>),
) {
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let Ok(d) = heard.recv_timeout(left.min(wait)) else {
            break;
        };
        take(&d.bytes, Some(*d.from.ip()));
    }
}
