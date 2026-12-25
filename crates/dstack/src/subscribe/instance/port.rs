// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Where a device's lookups leave from (dstack #612): the PC's mDNS hub
//! when a device of this process on the address chose it and the hub
//! relays lookups (its link runs, welcomed in protocol 2: `mdns_via`
//! `service` or `service_down`), else a socket of our own bound to the
//! address, as before. The direct instance queries ([`super::Instances`])
//! and discovery's sweeps ([`crate::discover`]) use it; `dstack-far`'s
//! name check goes through [`super::Instances`].
//!
//! Through the hub, a lookup to mDNS's group leaves from the hub's query
//! socket ([`crate::announce::link::relay`]); the process opens no socket
//! for it. A lookup to anything else (a test's responder), every lookup of
//! a process with no link on the address, and every lookup of a process
//! whose `dmdns` is older (protocol 1: it takes the records only) keep
//! their own socket, byte for byte as before. While the link is down (the
//! hub restarting) or its hub stopped relaying, a lookup is sent from a
//! socket of our own opened then and kept (the lookups survive a hub
//! outage, as before #612; once the Dante-leg group's 5353 rule ships, the
//! firewall refuses those sends and they count as failed). The hub's
//! refusals of this asker's queries come back with its tag
//! ([`Port::take_refusals`]): the asker counts them as failed sends.
//!
//! A port opened on a socket of its own takes the hub at its next lookup
//! once this process's device moved to it (a device that
//! started before `dmdns`): on a leg with the 5353 rule its own socket's
//! lookups never leave.

use std::cell::{Cell, OnceCell};
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

use super::MDNS;
use crate::announce::link::{Link, client::Querier};
use crate::membership::send_on;

/// How often a hub port with a socket of its own looks at each while it
/// waits for an answer.
const BOTH_LOOK: Duration = Duration::from_millis(5);
/// How long after its last lookup a hub port's own socket is still read:
/// an answer comes within a second, and a port that looked at both for good
/// would wake 200 times a second for nothing.
const OWN_READ: Duration = Duration::from_secs(3);

/// The way out of a device's lookups (see the module).
pub struct Port {
    ip: Ipv4Addr,
    to: SocketAddrV4,
    /// The PC's hub, through this process's link on the address, once it
    /// is taken.
    hub: OnceCell<Querier>,
    /// A socket of our own, bound to the address: from the start without a
    /// hub, else once a lookup went out while the link was down.
    own: OnceCell<UdpSocket>,
    /// When a lookup last left from our own socket.
    own_sent: Cell<Option<Instant>>,
}

/// A socket of our own bound to `<ip>:0` (named as its multicast send
/// interface for a group, dstack #409).
fn own_socket(ip: Ipv4Addr, to: SocketAddrV4) -> io::Result<UdpSocket> {
    let sock = UdpSocket::bind(SocketAddrV4::new(ip, 0))?;
    if to.ip().is_multicast() {
        send_on(&sock, ip)?;
    }
    Ok(sock)
}

impl Port {
    /// The way out for lookups from `ip` to `to`: the hub when `to` is
    /// mDNS's group and this process runs a link on `ip` whose hub relays
    /// lookups, else a socket bound to `<ip>:0`.
    pub fn open(ip: Ipv4Addr, to: SocketAddrV4) -> io::Result<Port> {
        let port = Port {
            ip,
            to,
            hub: OnceCell::new(),
            own: OnceCell::new(),
            own_sent: Cell::new(None),
        };
        if port.querier().is_none() {
            port.own_socket()?;
        }
        Ok(port)
    }

    /// The hub's way, when these lookups go to mDNS's group and this
    /// process runs a link on the address whose hub relays them: taken the
    /// first time one does, then kept.
    fn querier(&self) -> Option<&Querier> {
        if self.hub.get().is_none()
            && self.to == MDNS
            && let Some(link) = Link::running(self.ip).filter(|l| l.relays())
        {
            return Some(self.hub.get_or_init(|| link.querier()));
        }
        self.hub.get()
    }

    /// Our own socket, opened now when there is none yet.
    fn own_socket(&self) -> io::Result<&UdpSocket> {
        if let Some(s) = self.own.get() {
            return Ok(s);
        }
        let opened = own_socket(self.ip, self.to)?;
        Ok(self.own.get_or_init(|| opened))
    }

    /// Its own socket, when it has one (a hub port: once a lookup went
    /// out while the link was down, or from before it took the hub).
    pub fn socket(&self) -> Option<&UdpSocket> {
        self.own.get()
    }

    /// Whether the lookups go through the PC's hub.
    pub fn via_hub(&self) -> bool {
        self.hub.get().is_some()
    }

    /// `bytes` sent to `to` (through the hub: to mDNS's group, the hub's
    /// choice; while the link is down or the hub relays no query, from a
    /// socket of our own).
    pub fn send_to(&self, bytes: &[u8], to: SocketAddrV4) -> io::Result<()> {
        if self.querier().is_some_and(|q| q.send(bytes).is_ok()) {
            return Ok(());
        }
        let sock = self.own_socket()?;
        self.own_sent.set(Some(Instant::now()));
        sock.send_to(bytes, to).map(|_| ())
    }

    /// Our own socket while a hub port still reads it ([`OWN_READ`]).
    fn own_read(&self) -> Option<&UdpSocket> {
        let sent = self.own_sent.get()?;
        let _still = OWN_READ.checked_sub(sent.elapsed())?;
        self.own.get()
    }

    /// The hub's refusals of this port's queries since the last take (how
    /// many, the last reason); none for a socket.
    pub fn take_refusals(&self) -> Option<(u64, String)> {
        self.hub.get()?.take_refusals()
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

/// An answer the hub handed back, into `buf`.
fn copied(buf: &mut [u8], d: crate::announce::mdns::Datagram) -> (usize, SocketAddr) {
    let n = d.bytes.len().min(buf.len());
    buf[..n].copy_from_slice(&d.bytes[..n]);
    (n, SocketAddr::V4(d.from))
}

impl Recv for Port {
    /// A hub port whose own socket sent a lookup lately reads both, each
    /// looked at every 5 ms until `wait` ends.
    fn recv_within(
        &self,
        buf: &mut [u8],
        wait: Duration,
    ) -> io::Result<Option<(usize, SocketAddr)>> {
        let Some(querier) = self.hub.get() else {
            return self.own_socket()?.recv_within(buf, wait);
        };
        let Some(sock) = self.own_read() else {
            return Ok(querier.recv_within(wait).map(|d| copied(buf, d)));
        };
        let until = Instant::now() + wait;
        loop {
            if let Some(d) = querier.recv_within(Duration::ZERO) {
                return Ok(Some(copied(buf, d)));
            }
            let left = until.saturating_duration_since(Instant::now());
            if let Some(got) = sock.recv_within(buf, left.min(BOTH_LOOK))? {
                return Ok(Some(got));
            }
            if until.saturating_duration_since(Instant::now()).is_zero() {
                return Ok(None);
            }
        }
    }
}
