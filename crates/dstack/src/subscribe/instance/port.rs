// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Where a device's lookups leave from (dstack #612): the PC's mDNS hub
//! when a device of this process on the address chose it (its link runs:
//! `mdns_via` `service` or `service_down`), else a socket of our own bound
//! to the address, as before. The direct instance queries
//! ([`super::Instances`]) and discovery's sweeps ([`crate::discover`]) use
//! it; `dstack-far`'s name check goes through [`super::Instances`].
//!
//! Through the hub, a lookup to mDNS's group leaves from the hub's query
//! socket ([`crate::announce::link::relay`]); the process opens no socket
//! for it. A lookup to anything else (a test's responder) and every lookup
//! of a process with no link on the address keep their own socket, byte
//! for byte as before. A linked process never falls back to a socket of
//! its own while its link is down (the Dante-leg group's 5353 rule refuses
//! it, and it would answer from the app again): the send fails at once and
//! is counted, and the asker asks again on its own schedule.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::Duration;

use super::MDNS;
use crate::announce::link::{Link, client::Querier};
use crate::membership::send_on;

/// The way out of a device's lookups (see the module).
pub enum Port {
    /// A socket of our own, bound to the address.
    Socket(UdpSocket),
    /// The PC's hub, through this process's link on the address.
    Hub(Querier),
}

impl Port {
    /// The way out for lookups from `ip` to `to`: the hub when `to` is
    /// mDNS's group and this process runs a link on `ip`, else a socket
    /// bound to `<ip>:0` (named as its multicast send interface for a
    /// group, dstack #409).
    pub fn open(ip: Ipv4Addr, to: SocketAddrV4) -> io::Result<Port> {
        if to == MDNS
            && let Some(link) = Link::running(ip)
        {
            return Ok(Port::Hub(link.querier()));
        }
        let sock = UdpSocket::bind(SocketAddrV4::new(ip, 0))?;
        if to.ip().is_multicast() {
            send_on(&sock, ip)?;
        }
        Ok(Port::Socket(sock))
    }

    /// Its own socket, when it has one.
    pub fn socket(&self) -> Option<&UdpSocket> {
        match self {
            Port::Socket(s) => Some(s),
            Port::Hub(_) => None,
        }
    }

    /// Whether the lookups go through the PC's hub.
    pub fn via_hub(&self) -> bool {
        matches!(self, Port::Hub(_))
    }

    /// `bytes` sent to `to` (through the hub: to mDNS's group, the hub's
    /// choice).
    pub fn send_to(&self, bytes: &[u8], to: SocketAddrV4) -> io::Result<()> {
        match self {
            Port::Socket(s) => s.send_to(bytes, to).map(|_| ()),
            Port::Hub(q) => q.send(bytes),
        }
    }
}

/// A source of answers read with a bounded wait: a socket
/// ([`crate::recv::recv_from_within`]) or a [`Port`].
pub trait Recv {
    /// The next datagram into `buf` (its length and source), waiting at
    /// most `wait`; `Ok(None)` when none came.
    fn recv_within(
        &self,
        buf: &mut [u8],
        wait: Duration,
    ) -> io::Result<Option<(usize, SocketAddr)>>;
}

impl Recv for UdpSocket {
    fn recv_within(
        &self,
        buf: &mut [u8],
        wait: Duration,
    ) -> io::Result<Option<(usize, SocketAddr)>> {
        crate::recv::recv_from_within(self, buf, wait)
    }
}

impl Recv for Port {
    fn recv_within(
        &self,
        buf: &mut [u8],
        wait: Duration,
    ) -> io::Result<Option<(usize, SocketAddr)>> {
        match self {
            Port::Socket(s) => s.recv_within(buf, wait),
            Port::Hub(q) => Ok(q.recv_within(wait).map(|d| {
                let n = d.bytes.len().min(buf.len());
                buf[..n].copy_from_slice(&d.bytes[..n]);
                (n, SocketAddr::V4(d.from))
            })),
        }
    }
}
