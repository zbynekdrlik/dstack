// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Reads a Dante device's network info (dstack #580) from a PC on its
//! network: `netconfig <our address> <device address>...`. Prints each
//! interface (DHCP or static, what is configured for the next reboot), the
//! port mode (offered, and the mode where the device reports it, #607) and
//! the reply's body in hex (a fixture for the parser). Read only: the
//! write is [`dstack::info::client::set_addressing`], dcontroller's.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::process::ExitCode;
use std::time::Duration;

use dstack::info::REQUEST_PORT;
use dstack::info::client::{
    Ask, ask, group_socket, parse_capabilities, parse_network, parse_port_mode,
};

fn main() -> ExitCode {
    let args: Vec<Ipv4Addr> = match std::env::args().skip(1).map(|a| a.parse()).collect() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("netconfig: {e}; usage: netconfig <our address> <device address>...");
            return ExitCode::from(2);
        }
    };
    let Some((&iface, devices)) = args.split_first() else {
        eprintln!("usage: netconfig <our address> <device address>...");
        return ExitCode::from(2);
    };
    let sock = match group_socket(iface) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("netconfig: the info group on {iface}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut failed = false;
    for &device in devices {
        let at = SocketAddrV4::new(device, REQUEST_PORT);
        match ask(&sock, at, None, Ask::Network, Duration::from_secs(3)) {
            Ok(body) => {
                println!("{device}: body {}", hex(&body));
                for (i, n) in parse_network(&body).unwrap_or_default().iter().enumerate() {
                    let mac: Vec<String> = n.mac.iter().map(|b| format!("{b:02x}")).collect();
                    println!(
                        "{device}: interface {i} {}: {} {}/{} gateway {} dns {}, link {} Mbit/s, \
                         configured {:?}, reboot needed {}",
                        mac.join(":"),
                        if n.is_static() { "static" } else { "dhcp" },
                        n.ip,
                        n.netmask,
                        n.gateway,
                        n.dns,
                        n.link_mbit,
                        n.configured,
                        n.reboot_needed()
                    );
                }
                // The port mode (dstack #607): Dante Controller's "Dante
                // Redundancy". Offered = the board info's capability 0x2000;
                // the mode reads where the network info reports it.
                let offered = match ask(&sock, at, None, Ask::Board, Duration::from_secs(3)) {
                    Ok(board) => match parse_capabilities(&board) {
                        Some(c) => format!("{}", c.switch_redundancy()),
                        None => "board info not read".to_owned(),
                    },
                    Err(e) => format!("board info: {e}"),
                };
                match parse_port_mode(&body) {
                    Some(m) => println!(
                        "{device}: port mode offered {offered}, {:?}, after the next reboot {:?}",
                        m.current, m.configured
                    ),
                    None => println!("{device}: port mode offered {offered}, mode not reported"),
                }
            }
            Err(e) => {
                eprintln!("{device}: {e}");
                failed = true;
            }
        }
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
