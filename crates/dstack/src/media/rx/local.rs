// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! This PC's own addresses, for the kernel RX ring (dstack #464, mbc
//! 16.12.2026: MBC-SNV-dlisten went silent under v0.6.303). A flow whose
//! transmitter is on this PC (another app's device on the same address, or
//! on another of the PC's addresses) is local traffic: it goes from the
//! sending socket to ours inside the stack and never passes dasio's NDIS
//! filter, so the ring gets nothing of it. Such a flow's pair never goes
//! into the filter's match table, and its slot reads its socket in every
//! profile (`RxShared::ring_destination`).
//!
//! The addresses are read once at the device's start (every IPv4 address
//! of every interface, loopback's too, and the device's own): a lock-free
//! table the pump, the RX thread and the publish read. An address the PC
//! gains later is not in it; a device's own address always is.

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicU32, Ordering};

/// The most addresses kept; past it the rest are not known as local (the
/// device's own is first).
pub(super) const LOCAL_MAX: usize = 64;

/// This PC's IPv4 addresses (0: none).
#[derive(Debug)]
pub(super) struct Local {
    addrs: [AtomicU32; LOCAL_MAX],
}

impl Local {
    /// The table of `addrs` (the first [`LOCAL_MAX`]).
    pub(super) fn new(addrs: &[Ipv4Addr]) -> Local {
        let local = Local {
            addrs: std::array::from_fn(|_| AtomicU32::new(0)),
        };
        local.set(addrs);
        local
    }

    /// The table becomes `addrs` (the first [`LOCAL_MAX`]).
    pub(super) fn set(&self, addrs: &[Ipv4Addr]) {
        for (i, cell) in self.addrs.iter().enumerate() {
            let word = addrs.get(i).map_or(0, |a| a.to_bits());
            cell.store(word, Ordering::Relaxed);
        }
    }

    /// Whether `ip` is one of this PC's addresses (0.0.0.0 never is).
    pub(super) fn holds(&self, ip: Ipv4Addr) -> bool {
        let word = ip.to_bits();
        word != 0 && self.addrs.iter().any(|a| a.load(Ordering::Relaxed) == word)
    }
}

/// This PC's addresses for a device at `own`: `own` first, then `found`
/// (the interfaces' IPv4 addresses), each once.
pub(super) fn this_pc(own: Ipv4Addr, found: impl IntoIterator<Item = Ipv4Addr>) -> Vec<Ipv4Addr> {
    let mut out = vec![own];
    for a in found {
        if !out.contains(&a) {
            out.push(a);
        }
    }
    out
}

/// The interfaces' IPv4 addresses now (none when they cannot be read: then
/// only the device's own address is known as local).
pub(super) fn interface_addrs() -> Vec<Ipv4Addr> {
    if_addrs::get_if_addrs()
        .map(|all| {
            all.into_iter()
                .filter_map(|i| match i.ip() {
                    std::net::IpAddr::V4(a) => Some(a),
                    std::net::IpAddr::V6(_) => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_holds_the_addresses_given_and_nothing_else() {
        let a = Ipv4Addr::new(10, 0, 0, 5);
        let b = Ipv4Addr::new(192, 168, 70, 5);
        let local = Local::new(&[a, b]);
        assert!(local.holds(a) && local.holds(b));
        assert!(!local.holds(Ipv4Addr::new(10, 0, 0, 6)));
        assert!(
            !local.holds(Ipv4Addr::UNSPECIFIED),
            "an empty cell is no address"
        );
        local.set(&[b]);
        assert!(!local.holds(a), "a set replaces the table");
        assert!(local.holds(b));
        // Past the table: not known.
        let many: Vec<_> = (0..=LOCAL_MAX as u32)
            .map(|i| Ipv4Addr::from_bits(0x0a00_0001 + i))
            .collect();
        let local = Local::new(&many);
        assert!(local.holds(many[LOCAL_MAX - 1]));
        assert!(!local.holds(many[LOCAL_MAX]));
    }

    #[test]
    fn this_pc_is_the_device_s_own_address_first_then_the_interfaces_once() {
        let own = Ipv4Addr::new(192, 168, 70, 5);
        let lo = Ipv4Addr::LOCALHOST;
        assert_eq!(this_pc(own, [lo, own, lo]), vec![own, lo]);
        assert_eq!(this_pc(own, []), vec![own]);
    }

    #[test]
    fn the_interfaces_include_loopback() {
        assert!(interface_addrs().contains(&Ipv4Addr::LOCALHOST));
    }
}
