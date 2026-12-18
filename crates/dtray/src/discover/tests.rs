// SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddrV4};

use dstack::announce::STATUS_PORT_KEY;
use dstack::daemon::IfAddr;
use dstack::discover::Device;

use super::{
    Local, RETIRE_MAX_NS, Remote, Steps, hub_wanted, local_devices, own_addresses, plan, read,
    remote, retire, steps, to_hub,
};
use crate::probe;

// Documentation addresses (RFC 5737) only.
const OWN: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 10);
const OWN2: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 7);
const OTHER: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 99);

fn device(name: &str, ip: Ipv4Addr, ctl: Option<&str>) -> Device {
    let mut txt = BTreeMap::new();
    txt.insert("model".to_string(), "x".to_string());
    if let Some(v) = ctl {
        txt.insert(STATUS_PORT_KEY.to_string(), v.to_string());
    }
    Device {
        name: name.to_string(),
        arc: SocketAddrV4::new(ip, 4440),
        dbc: None,
        cmc: None,
        device_id: None,
        txt,
    }
}

fn local(name: &str, port: u16, ip: Ipv4Addr) -> Local {
    Local {
        name: name.to_string(),
        port,
        arc: SocketAddrV4::new(ip, 4440),
    }
}

fn ifa(name: &str, ip: Ipv4Addr) -> IfAddr {
    IfAddr {
        name: name.to_string(),
        ip,
        netmask: Ipv4Addr::new(255, 255, 255, 0),
    }
}

#[test]
fn own_addresses_leave_out_loopback_and_repeats() {
    let ifs = [
        ifa("lo", Ipv4Addr::LOCALHOST),
        ifa("b", OWN2),
        ifa("a", OWN),
        ifa("a2", OWN),
        ifa("lo2", Ipv4Addr::new(127, 0, 1, 1)),
    ];
    assert_eq!(own_addresses(&ifs), vec![OWN, OWN2]);
    assert!(own_addresses(&[]).is_empty());
}

#[test]
fn local_devices_are_ours_on_this_pc() {
    let found = [
        device("zeta", OWN, Some("5002")),
        // A foreign Dante device on this PC (no status port).
        device("foreign", OWN, None),
        // Ours on another PC.
        device("elsewhere", OTHER, Some("5003")),
        device("alpha", OWN2, Some("5001")),
        // The same device listed by a second discovery.
        device("zeta", OWN, Some("5002")),
    ];
    assert_eq!(
        local_devices(&found, &[OWN, OWN2]),
        vec![local("alpha", 5001, OWN2), local("zeta", 5002, OWN)]
    );
    assert_eq!(
        local_devices(&found, &[OWN2]),
        vec![local("alpha", 5001, OWN2)]
    );
    assert!(local_devices(&found, &[]).is_empty());
}

#[test]
fn the_plan_starts_new_addresses_and_stops_gone_ones() {
    let (start, stop) = plan(&[OWN, OTHER], &[OWN, OWN2]);
    assert_eq!(start, vec![OWN2]);
    assert_eq!(stop, vec![OTHER]);
    let (start, stop) = plan(&[], &[OWN]);
    assert_eq!((start, stop), (vec![OWN], vec![]));
    let (start, stop) = plan(&[OWN], &[OWN]);
    assert!(start.is_empty() && stop.is_empty());
}

#[test]
fn read_gives_each_device_s_status_by_name_in_order() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().expect("a connection");
        // dstack #321: the whole request line, which names this client.
        let mut line = Vec::new();
        let mut b = [0u8; 1];
        while s.read(&mut b).expect("the request") == 1 && b[0] != b'\n' {
            line.push(b[0]);
        }
        s.write_all(b"{\"clock\":{}}\n").expect("the answer");
        String::from_utf8(line).expect("text")
    });
    // A port nothing listens on: a listener bound and dropped.
    let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    let got = read(&[local("up", port, OWN), local("down", closed, OWN)]);
    // The program's client name: dtray's default, or the name another test
    // of this binary sets (`the_client_name_is_the_one_set_first`).
    let request = server.join().expect("the server");
    assert!(
        ["dtray", "dtray-test"]
            .iter()
            .any(|c| request == probe::client_request(c).trim_end()),
        "{request:?}"
    );
    assert_eq!(got.len(), 2);
    assert_eq!(got[0], ("up".to_string(), Ok("{\"clock\":{}}".to_string())));
    assert_eq!(got[1].0, "down");
    assert!(got[1].1.is_err(), "{got:?}");
    assert!(read(&[]).is_empty());
}

#[test]
fn a_remote_device_is_found_by_name_with_the_address_that_found_it() {
    let found = vec![
        (OWN, vec![device("Here", OWN, Some("5000"))]),
        (
            OWN2,
            vec![
                device("Elsewhere", OTHER, None),
                device("Here", OWN, Some("5000")),
            ],
        ),
    ];
    assert_eq!(
        remote(&found, "elsewhere"),
        Ok(Remote {
            from: OWN2,
            arc: SocketAddrV4::new(OTHER, 4440),
        })
    );
    // Listed by both: the first address that lists it.
    assert_eq!(
        remote(&found, "HERE"),
        Ok(Remote {
            from: OWN,
            arc: SocketAddrV4::new(OWN, 4440),
        })
    );
    for name in ["Elsewhere ", "Else", ""] {
        assert_eq!(
            remote(&found, name),
            Err(format!("the device {name} is not found on the network")),
            "{name:?}"
        );
    }
    assert!(remote(&[], "Here").is_err());
}

/// A discovery on sockets of its own moves to the PC's mDNS hub once the
/// hub serves devices on its address (dstack #612); a linked one stays,
/// whatever the hub's read says (its link reconnects by itself), and
/// nothing moves on an address the hub does not list.
#[test]
fn a_discovery_moves_to_the_hub_only_from_its_own_sockets_while_the_hub_serves() {
    assert!(to_hub(false, true));
    assert!(!to_hub(true, true));
    assert!(!to_hub(true, false));
    assert!(!to_hub(false, false));
}

/// The hub is read while no discovery runs yet or one is on sockets of
/// its own; never once every discovery is linked.
#[test]
fn the_hub_is_read_only_while_a_discovery_is_not_on_it() {
    assert!(hub_wanted(&[]));
    assert!(hub_wanted(&[false]));
    assert!(hub_wanted(&[true, false]));
    assert!(hub_wanted(&[false, true]));
    assert!(!hub_wanted(&[true]));
    assert!(!hub_wanted(&[true, true]));
}

const A: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 7);
const B: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 4);
const C: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 9);

/// A refresh stops a gone address's discovery, starts a new address's
/// (through the hub where it serves devices), and moves to the hub only a
/// discovery on sockets of its own whose address the hub serves and the
/// PC still has (dstack #612).
#[test]
fn a_refresh_stops_starts_and_moves_by_address() {
    let got = steps(
        &[(A, false), (B, true), (C, false)],
        &[A, B, Ipv4Addr::new(192, 0, 2, 99)],
        &[A, C, Ipv4Addr::new(192, 0, 2, 99)],
    );
    assert_eq!(
        got,
        Steps {
            stop: vec![C],
            start: vec![(Ipv4Addr::new(192, 0, 2, 99), true)],
            to_hub: vec![A],
        }
    );
    let none = steps(&[(A, false)], &[A, B], &[]);
    assert_eq!(
        none,
        Steps {
            stop: vec![],
            start: vec![(B, false)],
            to_hub: vec![],
        }
    );
    // A linked discovery stays linked, whatever the hub's read says.
    assert_eq!(steps(&[(A, true)], &[A], &[]), Steps::default());
}

fn names(n: &[&str]) -> Vec<String> {
    n.iter().map(|s| s.to_string()).collect()
}

/// A replaced discovery ends once the new one lists every device it
/// listed (case aside), or after a sweep's longest wait and 5 s, never
/// before: the PC's devices never drop out while the new one's first
/// answers come (dstack #612's review).
#[test]
fn a_replaced_discovery_ends_once_the_new_one_lists_all_it_listed() {
    let old = names(&["mixer", "songplayer-snv"]);
    assert!(!retire(&old, &[], 0));
    assert!(!retire(&old, &names(&["mixer"]), 1_000_000_000));
    assert!(retire(
        &old,
        &names(&["Mixer", "SONGPLAYER-snv", "other"]),
        0
    ));
    assert!(retire(&[], &[], 0));
    assert!(!retire(&old, &names(&["mixer"]), RETIRE_MAX_NS - 1));
    assert!(retire(&old, &names(&["mixer"]), RETIRE_MAX_NS));
    assert_eq!(RETIRE_MAX_NS, 65_000_000_000);
}
