// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! How much audio the dstack devices at an address lost since their start
//! (dstack #673), then one line per RX flow (dstack #710).
//! `cargo run --release --example loss_figures -- <our Dante address> <device address>...`
//!
//! Several devices on one PC share its address: each answers, and one ask
//! takes the first answer. Name a device by its id (16 hex digits) after
//! its address: `<address>/<id>`.

use std::net::Ipv4Addr;
use std::time::Duration;

use dstack::info::client;

fn id_of(hex: &str) -> Option<[u8; 8]> {
    let v = u64::from_str_radix(hex, 16).ok()?;
    (hex.len() == 16).then(|| v.to_be_bytes())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let ours: Ipv4Addr = args.next().ok_or("our Dante address first")?.parse()?;
    let sock = client::unicast_socket(ours)?;
    for arg in args {
        let (address, id) = match arg.split_once('/') {
            Some((a, hex)) => (a, Some(id_of(hex).ok_or("an id has 16 hex digits")?)),
            None => (arg.as_str(), None),
        };
        match client::loss_figures(&sock, address.parse()?, id, Duration::from_secs(3)) {
            Ok(f) => println!("{arg}: {f:?}"),
            Err(e) => println!("{arg}: {e}"),
        }
        match client::flow_losses(&sock, address.parse()?, id, Duration::from_secs(3)) {
            Ok(f) => f.flows.iter().for_each(|f| println!("{arg}:   {f:?}")),
            Err(e) => println!("{arg}: {e}"),
        }
    }
    Ok(())
}
