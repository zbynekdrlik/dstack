// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A device's addressing per interface (dstack #580, for dcontroller#224):
//! DHCP or static, the configuration its next reboot takes, the write that
//! sets it and the reboot that applies it, as Dante Controller's Network
//! Config tab does.
//!
//! The layout is netaudio-core's (`commands/network.rs`,
//! `responses/network.rs`, `commands/settings.rs`, chris-ritsen/
//! network-audio-controller at 3e802dc, Unlicense), checked against the
//! network info of six devices at the site (9.12.2026: a Yamaha AIC128-D
//! with a static secondary, a Sennheiser receiver, an Audinate AVIO, three
//! PCs):
//!
//! - interface `i`'s record starts at body offset `0x04 + 28 i`; its word at
//!   +4 (our `flags`) carries the mode in bit 1: static when set (seen: 1 a
//!   DHCP primary, 3 the AIC128-D's static secondary, 0x29 the
//!   Sennheiser's DHCP primary; netaudio also reads 0 / 2 on a secondary);
//! - after the `n` records, at body offset `0x04 + 28 n`, a descriptor: a `u16` size
//!   (24) and a `u16` pointer (the configured records start at the pointer
//!   minus 8 in the body, 8 past the descriptor); then a configured record
//!   per interface: a `u16` mode (0 none, 4 DHCP, 6 static), a `u16`, the
//!   address, netmask, DNS server and gateway;
//! - the write: `07 3a 00 13 .. 64`, its body `01 1c`, `0f 10` (static) or
//!   `00 10` (DHCP), a zero `u32`, the interface (0 primary, 1 secondary),
//!   `2` (static) or `0`, the address, netmask, DNS server and gateway
//!   (zeros for DHCP), then `00 02` and 6 zeros; the header names the
//!   device by its primary MAC (and two zeros);
//! - the reboot: `07 3e 00 90 .. 64`, body `00 01 00 00`: Dante
//!   Controller's frame (captured 10.12.2026, #588); netaudio's group byte
//!   `3a` there is ignored by Yamaha's AIC128-D and UltimoX cards.
//!
//! - the port mode (dstack #607, Dante Controller's Switch Configuration):
//!   a `u16` after the descriptor's size and pointer (body `0x08 + 28 n`):
//!   bit 0 set = redundant now, bit 1 set = redundant after the next
//!   reboot, clear = switched (netaudio's `redundancy_from_flags`); its
//!   write: `07 3a 00 13 .. 64`, body `00 00 00 00 00 01 00 0v`, v 1
//!   redundant, 0 switched (netaudio's `set_dante_redundancy`), the header
//!   naming the asker's MAC. The word reads only where bit 0 of the
//!   network info's `u16` at body 0x02 is set (the mode is reported): set
//!   on a TEAC ML-32D and a Sennheiser EW-DX EM 2, clear on an AIC128-D
//!   (whose mode word is 0 while Dante Controller shows it redundant), an
//!   ESI planet 22 and a TiGHT AV AU-X2O-DA (15.12.2026). Whether a device
//!   offers the choice at all is its board info's capability bit 0x2000
//!   ([`super::Capabilities::switch_redundancy`]), as Dante Controller
//!   decides it: of the five only the TEAC. dcontroller's write on the
//!   TEAC (15.12.2026) is the write's proof; no capture of it exists.
//!
//! No reply to either is known: a write is confirmed by reading the
//! network info back, a reboot by the device's return. The configured
//! record holds DNS before the gateway (netaudio's order, the only source
//! that writes one); the running record's two addresses keep this
//! client's older order (gateway, then DNS, as inferno reads it). No
//! device at the site has the two differ, so neither order is proven on
//! hardware; dcontroller#224 sets both to one address.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

use super::{
    Ask, InfoError, NetInterface, RESEND, ask, on_group, parse_network, send_from, u16_at, u32_at,
};
use crate::info::REQUEST_PORT;

/// The interface word's static bit.
const STATIC_BIT: u16 = 0x02;
/// The configured records' size, as the descriptor states it.
const CONFIGURED_LEN: u16 = 24;
/// A configured record's mode: DHCP, static (netaudio's "reboot pending"
/// values; the AIC128-D's static secondary carries 6 while it runs it).
const CONFIGURED_DHCP: u16 = 0x0004;
const CONFIGURED_STATIC: u16 = 0x0006;
/// The configured records start this far past the descriptor.
const CONFIGURED_GAP: usize = 8;
/// The descriptor sits where the next record would start.
const RECORDS: usize = 0x04;
const RECORD_LEN: usize = 28;
/// The port-mode word's bits: redundant now, redundant after the reboot.
const MODE_CURRENT_REDUNDANT: u16 = 0x0001;
const MODE_CONFIGURED_REDUNDANT: u16 = 0x0002;
/// The port-mode word sits this far past the descriptor.
const MODE_GAP: usize = 4;
/// The word saying whether the mode word is reported: its place in the
/// network-info body and its bit.
const MODE_REPORTED_AT: usize = 0x02;
const MODE_REPORTED: u16 = 0x0001;
/// The port-mode write's body length.
pub(super) const MODE_WRITE_LEN: usize = 8;
/// The write's body length and the reboot's body.
pub(super) const WRITE_LEN: usize = 36;
pub(super) const REBOOT_BODY: [u8; 4] = [0x00, 0x01, 0x00, 0x00];

/// One of a device's network interfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetPort {
    Primary,
    Secondary,
}

impl NetPort {
    /// Its record's place in the network info, and its word in a write.
    pub fn index(self) -> usize {
        match self {
            NetPort::Primary => 0,
            NetPort::Secondary => 1,
        }
    }
}

/// How an interface takes its address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Addressing {
    /// From DHCP, link-local when no server answers (Dante Controller's
    /// "Dynamic").
    Dhcp,
    /// Fixed. A gateway or DNS server of 0.0.0.0 is none.
    Static {
        ip: Ipv4Addr,
        netmask: Ipv4Addr,
        gateway: Ipv4Addr,
        dns: Ipv4Addr,
    },
}

impl Addressing {
    /// Why no device can hold this, or `Ok`: a netmask that is not a
    /// subnet's, an address that is not a host's, a gateway outside the
    /// subnet. DHCP always passes: it is every device's default, and with
    /// no server answering the device falls back to a link-local address
    /// (as Dante Controller's "Dynamic" does). What this device and the
    /// asking PC need is [`set_addressing`]'s second check (`fits`).
    pub fn check(self) -> Result<(), &'static str> {
        let Addressing::Static {
            ip,
            netmask,
            gateway,
            dns,
        } = self
        else {
            return Ok(());
        };
        let mask = u32::from(netmask);
        if mask == 0
            || mask.leading_ones() + mask.trailing_zeros() != 32
            || mask.trailing_zeros() < 2
        {
            return Err("the netmask is not a subnet's (contiguous, /1 to /30)");
        }
        if !usable(ip) {
            return Err(
                "the address is not a device's (unspecified, loopback, link-local, multicast or broadcast)",
            );
        }
        let host = |a: Ipv4Addr| u32::from(a) & !mask;
        if host(ip) == 0 || host(ip) == !mask {
            return Err("the address is its subnet's network or broadcast address");
        }
        if !gateway.is_unspecified() {
            let same = u32::from(gateway) & mask == u32::from(ip) & mask;
            if !same
                || gateway == ip
                || !usable(gateway)
                || host(gateway) == 0
                || host(gateway) == !mask
            {
                return Err("the gateway is not another host in the address's subnet");
            }
        }
        if !dns.is_unspecified() && !usable(dns) {
            return Err("the DNS server is not a host's address");
        }
        Ok(())
    }
}

fn usable(a: Ipv4Addr) -> bool {
    !(a.is_unspecified()
        || a.is_loopback()
        || a.is_link_local()
        || a.is_multicast()
        || a.is_broadcast())
}

impl NetInterface {
    /// The interface runs a fixed address.
    pub fn is_static(&self) -> bool {
        self.flags & STATIC_BIT != 0
    }

    /// The addressing it runs.
    pub fn running(&self) -> Addressing {
        if self.is_static() {
            Addressing::Static {
                ip: self.ip,
                netmask: self.netmask,
                gateway: self.gateway,
                dns: self.dns,
            }
        } else {
            Addressing::Dhcp
        }
    }

    /// It runs `a`: the same mode, and for a static one the same address
    /// and netmask, and the same gateway and DNS server where the record
    /// gives them (a secondary's static record carries zeros for both).
    pub fn runs(&self, a: Addressing) -> bool {
        match (self.running(), a) {
            (Addressing::Dhcp, Addressing::Dhcp) => true,
            (
                Addressing::Static {
                    ip,
                    netmask,
                    gateway,
                    dns,
                },
                Addressing::Static {
                    ip: want_ip,
                    netmask: want_mask,
                    gateway: want_gateway,
                    dns: want_dns,
                },
            ) => {
                let given = |run: Ipv4Addr, want: Ipv4Addr| run.is_unspecified() || run == want;
                ip == want_ip
                    && netmask == want_mask
                    && given(gateway, want_gateway)
                    && given(dns, want_dns)
            }
            _ => false,
        }
    }

    /// The configuration differs from what runs: it takes effect at the
    /// next reboot.
    pub fn reboot_needed(&self) -> bool {
        self.configured.is_some_and(|c| !self.runs(c))
    }

    /// It shows `a`: configured, or running with nothing configured.
    pub fn shows(&self, a: Addressing) -> bool {
        match self.configured {
            Some(c) => c == a,
            None => self.runs(a),
        }
    }
}

/// A device's port mode, Dante Controller's Switch Configuration (dstack
/// #607): the secondary port a redundant network of its own, or switched
/// (a second port of the primary's network).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortMode {
    Switched,
    Redundant,
}

/// The port mode that runs and the one the next reboot takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortModes {
    pub current: PortMode,
    pub configured: PortMode,
}

impl PortModes {
    /// Whether the configured mode waits for a reboot ([`reboot`]).
    pub fn reboot_needed(&self) -> bool {
        self.current != self.configured
    }
}

/// The port mode in a network-info body: the word after the descriptor
/// (the configured records' descriptor). `None` when the device does not
/// report it (bit 0 of the word at body 0x02 clear: Dante Controller then
/// ignores the word too), when the body has no descriptor that reads, or
/// when the word holds a bit not known (no write is ever based on it).
/// Whether the device offers the choice is its board info's
/// ([`super::Capabilities::switch_redundancy`], [`port_mode`]).
pub fn parse_port_mode(body: &[u8]) -> Option<PortModes> {
    if u16_at(body, MODE_REPORTED_AT)? & MODE_REPORTED == 0 {
        return None;
    }
    let n = usize::from(u16_at(body, 0)?);
    let descriptor = RECORDS + RECORD_LEN * n;
    let size = u16_at(body, descriptor)?;
    let pointer = u16_at(body, descriptor + 2)?;
    if size != CONFIGURED_LEN || usize::from(pointer) != descriptor + CONFIGURED_GAP + 8 {
        return None;
    }
    let word = u16_at(body, descriptor + MODE_GAP)?;
    if word & !(MODE_CURRENT_REDUNDANT + MODE_CONFIGURED_REDUNDANT) != 0 {
        return None;
    }
    let mode = |bit: u16| {
        if word & bit == 0 {
            PortMode::Switched
        } else {
            PortMode::Redundant
        }
    };
    Some(PortModes {
        current: mode(MODE_CURRENT_REDUNDANT),
        configured: mode(MODE_CONFIGURED_REDUNDANT),
    })
}

/// The port-mode write's body for `mode`.
pub(super) fn mode_body(mode: PortMode) -> [u8; MODE_WRITE_LEN] {
    let v = match mode {
        PortMode::Switched => 0,
        PortMode::Redundant => 1,
    };
    [0, 0, 0, 0, 0, 1, 0, v]
}

/// The configured records after `n` interface records in a network-info
/// body: one per interface, each `None` when the body carries none (an
/// older body, a descriptor that does not read, a mode not known).
pub(super) fn configured(body: &[u8], n: usize) -> Vec<Option<Addressing>> {
    let none = vec![None; n];
    let descriptor = RECORDS + RECORD_LEN * n;
    let (Some(size), Some(pointer)) = (u16_at(body, descriptor), u16_at(body, descriptor + 2))
    else {
        return none;
    };
    let start = descriptor + CONFIGURED_GAP;
    if size != CONFIGURED_LEN || usize::from(pointer) != start + 8 {
        return none;
    }
    (0..n)
        .map(|i| configured_at(body, start + usize::from(CONFIGURED_LEN) * i))
        .collect()
}

fn configured_at(body: &[u8], at: usize) -> Option<Addressing> {
    let ip = |o: usize| u32_at(body, at + o).map(Ipv4Addr::from);
    match u16_at(body, at)? {
        CONFIGURED_DHCP => Some(Addressing::Dhcp),
        CONFIGURED_STATIC => Some(Addressing::Static {
            ip: ip(4)?,
            netmask: ip(8)?,
            dns: ip(12)?,
            gateway: ip(16)?,
        }),
        _ => None,
    }
}

/// The write's body for `port` and `a`.
pub(super) fn write_body(port: NetPort, a: Addressing) -> [u8; WRITE_LEN] {
    let mut b = [0u8; WRITE_LEN];
    b[0..2].copy_from_slice(&[0x01, 0x1c]);
    let (kind, words, addresses) = match a {
        Addressing::Dhcp => (0x0010u16, 0u16, [Ipv4Addr::UNSPECIFIED; 4]),
        Addressing::Static {
            ip,
            netmask,
            gateway,
            dns,
        } => (0x0f10, 2, [ip, netmask, dns, gateway]),
    };
    b[2..4].copy_from_slice(&kind.to_be_bytes());
    b[8..10].copy_from_slice(&(port.index() as u16).to_be_bytes());
    b[10..12].copy_from_slice(&words.to_be_bytes());
    for (i, a) in addresses.iter().enumerate() {
        b[12 + 4 * i..16 + 4 * i].copy_from_slice(&a.octets());
    }
    b[28..30].copy_from_slice(&[0x00, 0x02]);
    b
}

/// `mac` can be a device's: not all zeros, not a group address (bit 0 of
/// its first byte).
pub(super) fn device_mac(mac: [u8; 6], ask: Ask) -> Result<(), InfoError> {
    if mac == [0; 6] || mac[0] & 1 == 1 {
        return Err(InfoError::Invalid {
            ask,
            why: "the MAC is not a device's (all zeros or a group address)",
        });
    }
    Ok(())
}

/// The PC that asks: its interface's address and MAC. A write's and a
/// reboot's header carry the asker's MAC (#588), as netaudio's
/// (`command_host_mac` of the sending interface) and Dante Controller's do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Asker {
    pub ip: Ipv4Addr,
    pub mac: [u8; 6],
}

/// The asker at our interface `iface`: its MAC read from the host, or
/// [`InfoError::Invalid`] for `ask` (nothing sent) when no interface of
/// this host has the address or its MAC cannot be read.
pub(super) fn asker_of(iface: Ipv4Addr, ask: Ask) -> Result<Asker, InfoError> {
    let unknown = || InfoError::Invalid {
        ask,
        why: "the asking interface's MAC is not known (no interface of this host has the address)",
    };
    let ifa = crate::host::interfaces()
        .ok()
        .and_then(|list| list.into_iter().find(|i| i.ip == iface))
        .ok_or_else(unknown)?;
    let mac = crate::host::interface_info(&ifa)
        .map_err(|_| unknown())?
        .mac;
    Ok(Asker { ip: iface, mac })
}

/// A header's 8-byte id: a MAC and two zeros.
pub(super) fn id_of(mac: [u8; 6]) -> [u8; 8] {
    let mut id = [0u8; 8];
    id[..6].copy_from_slice(&mac);
    id
}

/// Why `a` on `port` would cut the device off, given its interfaces `list`
/// and the asking PC's address `asker`, or `Ok`: a static address that is
/// the other interface's, or in its subnet (Dante's two networks must
/// differ), and a static primary whose subnet leaves the asker out (it
/// would not reach the device after the reboot) or takes its address.
fn fits(
    list: &[NetInterface],
    port: NetPort,
    a: Addressing,
    asker: Ipv4Addr,
) -> Result<(), &'static str> {
    let Addressing::Static { ip, netmask, .. } = a else {
        return Ok(());
    };
    let net = |a: Ipv4Addr, m: u32| u32::from(a) & m;
    for (i, other) in list.iter().enumerate() {
        if i == port.index() || other.ip.is_unspecified() {
            continue;
        }
        if other.ip == ip {
            return Err("the address is the device's other interface's");
        }
        let wider = u32::from(netmask) & u32::from(other.netmask);
        if net(ip, wider) == net(other.ip, wider) {
            return Err("the address's subnet is the device's other interface's");
        }
    }
    if port == NetPort::Primary {
        if asker == ip {
            return Err("the address is the asking PC's");
        }
        if net(asker, u32::from(netmask)) != net(ip, u32::from(netmask)) {
            return Err(
                "the asking PC is outside the new subnet: it would not reach the device after the reboot",
            );
        }
    }
    Ok(())
}

/// The network info at `at` when its primary interface is `mac`'s and it
/// has `port`: so a write or a reboot never reaches another device that
/// took the address.
fn the_device(
    sock: &UdpSocket,
    at: SocketAddrV4,
    mac: [u8; 6],
    port: NetPort,
    ask_for: Ask,
    wait: Duration,
) -> Result<Vec<NetInterface>, InfoError> {
    let body = ask(sock, at, None, Ask::Network, wait)?;
    let list = parse_network(&body).ok_or(InfoError::Malformed { ask: Ask::Network })?;
    match list.first() {
        Some(p) if p.mac == mac => {}
        _ => {
            return Err(InfoError::Invalid {
                ask: ask_for,
                why: "another device answers at the address (its primary MAC is not the one given)",
            });
        }
    }
    if list.len() <= port.index() {
        return Err(InfoError::Invalid {
            ask: ask_for,
            why: "the device has no such interface",
        });
    }
    Ok(list)
}

/// Sets the addressing of interface `port` of the device at `device`, whose
/// primary MAC is `mac` (its network info's first interface), asked from
/// our interface at `iface`. Checks `a` ([`Addressing::check`]), that the
/// device at the address is `mac`'s and has `port`, and that `a` fits it
/// (not the other interface's address or subnet; a static primary keeps
/// `iface` in its subnet) first, then sends the write once and reads the network info
/// every [`RESEND`] until the interface shows `a` (configured, or running);
/// [`InfoError::NotConfirmed`] once `wait` has passed. A new configuration
/// takes effect at the device's next reboot ([`reboot`]); the interface's
/// [`NetInterface::reboot_needed`] says so. One call, one write: the caller
/// (dcontroller) logs it.
pub fn set_addressing(
    iface: Ipv4Addr,
    device: Ipv4Addr,
    mac: [u8; 6],
    port: NetPort,
    a: Addressing,
    wait: Duration,
) -> Result<NetInterface, InfoError> {
    let write = Ask::SetAddressing {
        port,
        addressing: a,
    };
    a.check()
        .map_err(|why| InfoError::Invalid { ask: write, why })?;
    device_mac(mac, write)?;
    let me = asker_of(iface, write)?;
    let sock = on_group(iface, write)?;
    let at = SocketAddrV4::new(device, REQUEST_PORT);
    checked_write(&sock, at, me, mac, port, a, wait)
}

/// [`set_addressing`] on `sock` after its local checks: a static write
/// first asks whether the device takes one ([`takes_static`]), then
/// [`write_and_confirm`] in what is left of the one `wait`.
pub(super) fn checked_write(
    sock: &UdpSocket,
    at: SocketAddrV4,
    asker: Asker,
    mac: [u8; 6],
    port: NetPort,
    a: Addressing,
    wait: Duration,
) -> Result<NetInterface, InfoError> {
    let deadline = Instant::now() + wait;
    if matches!(a, Addressing::Static { .. }) {
        let write = Ask::SetAddressing {
            port,
            addressing: a,
        };
        takes_static(sock, at, write, wait)?;
    }
    let left = deadline.saturating_duration_since(Instant::now());
    write_and_confirm(sock, at, asker, mac, port, a, left)
}

/// Reads the device's board info before a static `write` and refuses it,
/// unsent ([`InfoError::Invalid`]), when the device does not take a static
/// address: Dante Controller greys the option out from the same bit, and a
/// Sennheiser EW-DX EM 2 took such a write and ignored it (dcontroller#224,
/// dstack #588). A device that does not answer the read is the read's
/// error: nothing is sent either.
pub(super) fn takes_static(
    sock: &UdpSocket,
    at: SocketAddrV4,
    write: Ask,
    wait: Duration,
) -> Result<(), InfoError> {
    if capabilities_at(sock, at, wait)?.static_ipv4() {
        return Ok(());
    }
    Err(InfoError::Invalid {
        ask: write,
        why: "this device does not support static addressing (its board info's capabilities lack 0x4000, as Dante Controller shows it): set its address with its maker's tool or a DHCP reservation",
    })
}

/// [`set_addressing`] on `sock`, asked by `asker` (its MAC in the write's
/// header). After the write is sent, only a socket error ends the wait
/// early: a reply that does not read or names another device counts as
/// not showing it yet.
pub(super) fn write_and_confirm(
    sock: &UdpSocket,
    at: SocketAddrV4,
    asker: Asker,
    mac: [u8; 6],
    port: NetPort,
    a: Addressing,
    wait: Duration,
) -> Result<NetInterface, InfoError> {
    let write = Ask::SetAddressing {
        port,
        addressing: a,
    };
    let deadline = Instant::now() + wait;
    let list = the_device(sock, at, mac, port, write, wait)?;
    fits(&list, port, a, asker.ip).map_err(|why| InfoError::Invalid { ask: write, why })?;
    if Instant::now() + RESEND >= deadline {
        // No time left to read it back: not sent.
        return Err(InfoError::Timeout { ask: Ask::Network });
    }
    send_from(sock, at, id_of(asker.mac), write)?;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(InfoError::NotConfirmed { ask: write });
        }
        match the_device(sock, at, mac, port, write, left) {
            Ok(list) if list[port.index()].shows(a) => return Ok(list[port.index()]),
            Err(e @ InfoError::Io { .. }) => return Err(e),
            Ok(_) | Err(_) => std::thread::sleep(RESEND.min(left)),
        }
    }
}

/// The port mode of the device at `device`, asked from our interface at
/// `iface`, as Dante Controller shows it (dstack #607): `Ok(None)` when the
/// device does not offer the choice (its board info lacks
/// [`super::Capabilities::switch_redundancy`]: Dante Controller's "This
/// feature cannot be configured"), `Ok(Some(..))` when it does (the mode
/// running and the one the next reboot takes, [`parse_port_mode`]), an
/// error when it does not read: no answer within `wait` (one wait for both
/// reads), or `Malformed` when a device that offers the choice does not
/// report its mode.
pub fn port_mode(
    iface: Ipv4Addr,
    device: Ipv4Addr,
    wait: Duration,
) -> Result<Option<PortModes>, InfoError> {
    // The first read is the board info's.
    let sock = on_group(iface, Ask::Board)?;
    port_mode_on(&sock, SocketAddrV4::new(device, REQUEST_PORT), wait)
}

/// [`port_mode`] on `sock`, the device at `at`: the board info first, the
/// network info only for a device that offers the choice.
pub(super) fn port_mode_on(
    sock: &UdpSocket,
    at: SocketAddrV4,
    wait: Duration,
) -> Result<Option<PortModes>, InfoError> {
    let deadline = Instant::now() + wait;
    if !capabilities_at(sock, at, wait)?.switch_redundancy() {
        return Ok(None);
    }
    let left = deadline.saturating_duration_since(Instant::now());
    let body = ask(sock, at, None, Ask::Network, left)?;
    parse_port_mode(&body)
        .map(Some)
        .ok_or(InfoError::Malformed { ask: Ask::Network })
}

/// The capabilities in the board info of the device at `at`
/// ([`super::parse_capabilities`]): what Dante Controller greys out from
/// (static addressing, the port mode). A board info that does not read is
/// `Malformed`.
pub(super) fn capabilities_at(
    sock: &UdpSocket,
    at: SocketAddrV4,
    wait: Duration,
) -> Result<super::Capabilities, InfoError> {
    let body = ask(sock, at, None, Ask::Board, wait)?;
    super::parse_capabilities(&body).ok_or(InfoError::Malformed { ask: Ask::Board })
}

/// Sets the port mode of the device at `device`, whose primary MAC is
/// `mac`, asked from our interface at `iface` (its MAC in the header).
/// Reads the device's board info first and refuses, unsent
/// ([`InfoError::Invalid`]), a device that does not offer the choice
/// ([`port_mode`]'s `Ok(None)`); then reads its network info and refuses,
/// unsent, another device at the address or a mode word not known (or not
/// reported); a device already configured as asked gets no write. Then
/// sends the write once
/// and reads the network info every [`RESEND`] until the configured mode
/// is `mode`; [`InfoError::NotConfirmed`] once `wait` has passed. The new
/// mode runs after the device's [`reboot`] ([`PortModes::reboot_needed`]).
/// One call, one write: the caller (dcontroller) logs it.
pub fn set_port_mode(
    iface: Ipv4Addr,
    device: Ipv4Addr,
    mac: [u8; 6],
    mode: PortMode,
    wait: Duration,
) -> Result<PortModes, InfoError> {
    let write = Ask::SetPortMode(mode);
    device_mac(mac, write)?;
    let me = asker_of(iface, write)?;
    let sock = on_group(iface, write)?;
    checked_mode_write(
        &sock,
        SocketAddrV4::new(device, REQUEST_PORT),
        me.mac,
        mac,
        mode,
        wait,
    )
}

/// [`set_port_mode`] on `sock` after its local checks: the board info
/// first ([`capabilities_at`]; a device that does not offer the choice is
/// refused unsent, as [`takes_static`] refuses a static address), then
/// [`mode_write_and_confirm`] in what is left of the one `wait`.
pub(super) fn checked_mode_write(
    sock: &UdpSocket,
    at: SocketAddrV4,
    from: [u8; 6],
    mac: [u8; 6],
    mode: PortMode,
    wait: Duration,
) -> Result<PortModes, InfoError> {
    let deadline = Instant::now() + wait;
    if !capabilities_at(sock, at, wait)?.switch_redundancy() {
        return Err(InfoError::Invalid {
            ask: Ask::SetPortMode(mode),
            why: "the device at this address does not offer the port mode (its board info's capabilities lack 0x2000; Dante Controller: \"This feature cannot be configured\"); its MAC is not checked before this refusal",
        });
    }
    let left = deadline.saturating_duration_since(Instant::now());
    mode_write_and_confirm(sock, at, from, mac, mode, left)
}

/// The device's port mode read at `at` for `write`: its primary MAC must
/// be `mac`, its word known.
fn modes_of(
    sock: &UdpSocket,
    at: SocketAddrV4,
    mac: [u8; 6],
    write: Ask,
    wait: Duration,
) -> Result<PortModes, InfoError> {
    let body = ask(sock, at, None, Ask::Network, wait)?;
    let list = parse_network(&body).ok_or(InfoError::Malformed { ask: Ask::Network })?;
    if list.first().map(|p| p.mac) != Some(mac) {
        return Err(InfoError::Invalid {
            ask: write,
            why: "another device answers at the address (its primary MAC is not the one given)",
        });
    }
    parse_port_mode(&body).ok_or(InfoError::Invalid {
        ask: write,
        why: "the device's port mode does not read (not reported, no descriptor, or a bit not known): no write is based on it",
    })
}

/// [`set_port_mode`] on `sock`, the header naming `from` (the asker's
/// MAC). After the write is sent every failed read counts as "not shown
/// yet": the call then ends `Ok` or [`InfoError::NotConfirmed`], never an
/// error a caller could take for "not sent" and send a second write on
/// (the review of #608).
pub(super) fn mode_write_and_confirm(
    sock: &UdpSocket,
    at: SocketAddrV4,
    from: [u8; 6],
    mac: [u8; 6],
    mode: PortMode,
    wait: Duration,
) -> Result<PortModes, InfoError> {
    let write = Ask::SetPortMode(mode);
    let deadline = Instant::now() + wait;
    let before = modes_of(sock, at, mac, write, wait)?;
    if before.configured == mode {
        return Ok(before);
    }
    if Instant::now() + RESEND >= deadline {
        // No time left to read it back: not sent.
        return Err(InfoError::Timeout { ask: Ask::Network });
    }
    send_from(sock, at, id_of(from), write)?;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(InfoError::NotConfirmed { ask: write });
        }
        match modes_of(sock, at, mac, write, left) {
            Ok(m) if m.configured == mode => return Ok(m),
            Ok(_) => std::thread::sleep(RESEND.min(left)),
            Err(e) => {
                // The write is out: an error reading it back (a local one
                // too) is logged, never returned as one a caller could take
                // for "not sent".
                tracing::warn!(device = %at, error = %e, "the port-mode write is sent; the read-back did not confirm it, still trying");
                std::thread::sleep(RESEND.min(left));
            }
        }
    }
}

/// Reboots the device at `device`, whose primary MAC is `mac`, asked from
/// our interface at `iface` (its MAC in the header, #588): checks that the
/// device at the address is `mac`'s, sends the reboot once, then reads the
/// network info until the device stops answering (two reads in a row, a
/// [`RESEND`] apart, unanswered): `Ok` means it went down, so the reboot
/// was taken. All within `wait`: [`InfoError::NotConfirmed`] when it still
/// answers then (the reboot is never sent again), a `Timeout` and nothing
/// sent when too little of `wait` is left after the check to see it go
/// down. A Yamaha UltimoX card goes down ~10 s after the request
/// (repraciky-zbor, 10.12.2026): give `wait` 20 s or more, or a reboot it
/// takes still reads `NotConfirmed`. Its audio stops until it is back; confirm its return by
/// discovery, then [`super::network_info`] at the address it runs after
/// the reboot.
pub fn reboot(
    iface: Ipv4Addr,
    device: Ipv4Addr,
    mac: [u8; 6],
    wait: Duration,
) -> Result<(), InfoError> {
    device_mac(mac, Ask::Reboot)?;
    let me = asker_of(iface, Ask::Reboot)?;
    let sock = on_group(iface, Ask::Reboot)?;
    reboot_from(
        &sock,
        SocketAddrV4::new(device, REQUEST_PORT),
        mac,
        me.mac,
        wait,
    )
}

/// [`reboot`] on `sock`, the header naming `from` (the asker's MAC).
pub(super) fn reboot_from(
    sock: &UdpSocket,
    at: SocketAddrV4,
    mac: [u8; 6],
    from: [u8; 6],
    wait: Duration,
) -> Result<(), InfoError> {
    // Down: two reads a RESEND apart unanswered (one lost reply is not).
    let look = 2 * RESEND;
    let deadline = Instant::now() + wait;
    the_device(sock, at, mac, NetPort::Primary, Ask::Reboot, wait)?;
    if deadline
        .checked_duration_since(Instant::now() + look)
        .is_none()
    {
        // No time left to see it go down: not sent.
        return Err(InfoError::Timeout { ask: Ask::Network });
    }
    send_from(sock, at, id_of(from), Ask::Reboot)?;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(InfoError::NotConfirmed { ask: Ask::Reboot });
        }
        let w = look.min(left);
        match ask(sock, at, None, Ask::Network, w) {
            Err(InfoError::Timeout { .. }) if w == look => return Ok(()),
            Err(e @ InfoError::Io { .. }) => return Err(e),
            Ok(_) | Err(_) => std::thread::sleep(RESEND.min(left)),
        }
    }
}

#[cfg(test)]
mod tests;
