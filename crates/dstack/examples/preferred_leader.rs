// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Reads a Dante device's preferred leader setting (dstack #668), and sets
//! or clears it: `preferred_leader <our address> <device address> [on|off]`.
//! A write goes to the device that answers at the address, whichever it is.

use std::error::Error;
use std::net::Ipv4Addr;
use std::time::Duration;

use dstack::info::client::{clock_status, set_preferred_leader};

const WAIT: Duration = Duration::from_secs(5);

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (iface, device, on) = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [i, d] => (i, d, None),
        [i, d, "on"] => (i, d, Some(true)),
        [i, d, "off"] => (i, d, Some(false)),
        _ => return Err("usage: preferred_leader <our address> <device address> [on|off]".into()),
    };
    let (iface, device): (Ipv4Addr, Ipv4Addr) = (iface.parse()?, device.parse()?);
    let mut status = clock_status(iface, device, None, WAIT)?;
    if let Some(on) = on {
        status = set_preferred_leader(iface, device, status.device, on, WAIT)?;
    }
    println!(
        "{device}: preferred leader {}, leads now {}, stratum {}, capabilities {:#06x}",
        match status.preferred_leader {
            Some(true) => "on",
            Some(false) => "off",
            None => "not available",
        },
        status.is_leader(),
        status.stratum,
        status.capabilities
    );
    Ok(())
}
