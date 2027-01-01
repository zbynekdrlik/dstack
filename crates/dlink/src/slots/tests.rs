// SPDX-License-Identifier: MIT OR Apache-2.0

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};

use super::*;

/// A device's state file in a folder of its own, removed with the guard.
fn state() -> (Gone, PathBuf) {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("dlink-slots-{}-{n}", std::process::id()));
    let state = dir.join("device.toml");
    (Gone(dir), state)
}

struct Gone(PathBuf);

impl Drop for Gone {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Every slot but `taken` is free.
fn but(taken: &[u16]) -> impl Fn(&Ports) -> bool + '_ {
    move |p| !taken.iter().any(|&k| slot(k).0 == *p)
}

#[test]
fn slots_count_up_from_dante_s_defaults() {
    assert_eq!(
        slot(0),
        (
            Ports {
                arc: 4440,
                cmc: 8800,
                flows: 4455
            },
            0
        )
    );
    assert_eq!(
        slot(2),
        (
            Ports {
                arc: 4442,
                cmc: 8802,
                flows: 4457
            },
            2
        )
    );
    // The last slot's ARC stays below the first flows port.
    assert!(slot(SLOTS - 1).0.arc < slot(0).0.flows);
}

/// dasio's FOH: dlisten holds slot 0, band slot 1; dsend gets slot 2.
#[test]
fn the_first_slot_whose_ports_are_free_is_taken() {
    let taken = [4440, 8800, 4455, 4441, 8801, 4456];
    let got = first_free(|p| ![p.arc, p.cmc, p.flows].iter().any(|x| taken.contains(x)));
    assert_eq!(got, Some(slot(2)));
    // One port of a slot taken is enough to skip it.
    let got = first_free(|p| p.cmc != 8800);
    assert_eq!(got, Some(slot(1)));
    assert_eq!(first_free(|_| false), None);
}

#[test]
fn a_port_held_on_the_address_does_not_bind() {
    let held = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = held.local_addr().unwrap().port();
    let free = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    let other = free.local_addr().unwrap().port();
    drop(free);
    let p = Ports {
        arc: other,
        cmc: other,
        flows: other,
    };
    assert!(binds(Ipv4Addr::LOCALHOST, &p));
    let p = Ports {
        arc: other,
        cmc: port,
        flows: other,
    };
    assert!(!binds(Ipv4Addr::LOCALHOST, &p));
}

/// A fake bind refusing `held` (address and port); every other binds.
fn refusing(held: &[(Ipv4Addr, u16)]) -> impl Fn(SocketAddrV4) -> bool + '_ {
    move |at| !held.contains(&(*at.ip(), at.port()))
}

const OURS: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 10);
const ANY: Ipv4Addr = Ipv4Addr::UNSPECIFIED;

/// dstack #200: Audinate's ConMon service (Dante Controller, DVS) holds
/// 0.0.0.0:8700 and 0.0.0.0:8800 on a Windows PC. Windows lets a socket
/// bind the PC's address beside it and hands it the unicast to that
/// address, so a device on slot 0 took ConMon's CMC replies and Dante
/// Controller on the PC read no device. A port held on the wildcard
/// address is used: the slot is skipped.
#[test]
fn a_port_held_on_the_wildcard_address_skips_the_slot() {
    let conmon = [(ANY, 8700), (ANY, 8800)];
    assert!(!binds_with(OURS, &slot(0).0, refusing(&conmon)));
    assert_eq!(
        first_free(|p| binds_with(OURS, p, refusing(&conmon))),
        Some(slot(1))
    );
    // Each of the slot's ports counts, on the wildcard address.
    for port in [4440, 8800, 4455] {
        assert!(
            !binds_with(OURS, &slot(0).0, refusing(&[(ANY, port)])),
            "{port}"
        );
    }
}

/// Our own devices hold their ports on the address: slots 0, 1, 2... as
/// before; with nothing held, slot 0 (Dante's defaults).
#[test]
fn our_devices_on_the_address_still_count_up_from_slot_0() {
    assert_eq!(
        first_free(|p| binds_with(OURS, p, refusing(&[]))),
        Some(slot(0))
    );
    let first = [(OURS, 4440), (OURS, 8800), (OURS, 4455)];
    assert_eq!(
        first_free(|p| binds_with(OURS, p, refusing(&first))),
        Some(slot(1))
    );
    // One port of the slot held on the address is enough.
    assert!(!binds_with(OURS, &slot(0).0, refusing(&[(OURS, 8800)])));
    // Another address's holder is not ours to avoid.
    let other = Ipv4Addr::new(192, 0, 2, 11);
    assert!(binds_with(OURS, &slot(0).0, refusing(&[(other, 8800)])));
}

/// On the real sockets: a port held on the wildcard address is not free
/// for the device on loopback either (Linux refuses that bind itself;
/// Windows needs the wildcard probe).
#[test]
fn a_port_held_on_the_wildcard_address_does_not_bind() {
    let held = UdpSocket::bind(SocketAddrV4::new(ANY, 0)).unwrap();
    let port = held.local_addr().unwrap().port();
    let p = Ports {
        arc: port,
        cmc: port,
        flows: port,
    };
    assert!(!binds(Ipv4Addr::LOCALHOST, &p));
}

#[test]
fn given_ports_win_and_an_interface_not_there_keeps_the_defaults() {
    let (_dir, state) = state();
    let given = slot(5);
    assert_eq!(
        pick(
            &Place::Ip(Ipv4Addr::LOCALHOST),
            &state,
            Some(given.0),
            Some(5)
        ),
        (Some(given.0), Some(5))
    );
    assert_eq!(
        pick(&Place::Ip(Ipv4Addr::LOCALHOST), &state, None, Some(3)),
        (None, Some(3))
    );
    assert_eq!(
        pick(&Place::Iface("no-such-net".into()), &state, None, None),
        (None, None)
    );
    assert!(!kept_file(&state).exists(), "nothing picked, nothing kept");
}

#[test]
fn on_an_address_the_first_free_slot_is_picked() {
    let (_dir, state) = state();
    // Slot 0's ARC held on loopback: slot 0 is skipped unless it was free.
    let held = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 4440));
    let (p, id) = pick(&Place::Ip(Ipv4Addr::LOCALHOST), &state, None, None);
    let (p, id) = (p.expect("a free slot"), id.expect("its id"));
    assert_eq!(slot(id), (p, id));
    if held.is_ok() {
        assert!(id >= 1, "slot 0's ARC is held");
    }
}

/// dstack #735, songs-snv 1.1.2027: dsend on its leg's name beside three
/// Dante devices took Dante's defaults and had no device.
#[test]
fn a_named_interface_is_probed_on_its_address() {
    let at = |name: &str, last: u8| IfAddr {
        name: name.into(),
        ip: Ipv4Addr::new(192, 0, 2, last),
        netmask: Ipv4Addr::new(255, 255, 255, 0),
    };
    let leg = Place::Iface("leg".into());
    let given = |list: Vec<IfAddr>| address(&leg, || Ok(list));
    assert_eq!(
        given(vec![at("lan", 7), at("leg", 10)]),
        Some(Ipv4Addr::new(192, 0, 2, 10))
    );
    // Not there, or not clear which: the defaults, and the start says why.
    assert_eq!(given(vec![at("lan", 7)]), None);
    assert_eq!(given(vec![at("leg", 10), at("leg", 11)]), None);
    assert_eq!(address(&leg, || Err(std::io::Error::other("unread"))), None);
    // An address needs no lookup.
    assert_eq!(
        address(&Place::Ip(OURS), || panic!("not looked up")),
        Some(OURS)
    );
}

#[test]
fn the_place_is_waited_for_before_its_ports_are_probed() {
    let (_dir, state) = state();
    // dstack #225: probed before the address is on an interface, every
    // slot fails to bind and the device keeps Dante's defaults, beside
    // another device of the PC once the address is there.
    let given = slot(5);
    let place = Place::Ip(Ipv4Addr::LOCALHOST);
    let waited = std::cell::Cell::new(0);
    let got = pick_when_there(&place, &state, Some(given.0), Some(5), |p| {
        assert_eq!(p, &place);
        waited.set(waited.get() + 1);
        Ok(())
    });
    assert_eq!(got, Ok((Some(given.0), Some(5))));
    assert_eq!(waited.get(), 1);
    let iface = Place::Iface("no-such-net".into());
    let got = pick_when_there(&iface, &state, None, None, |p| {
        assert_eq!(p, &iface);
        waited.set(waited.get() + 1);
        Ok(())
    });
    assert_eq!(got, Ok((None, None)));
    assert_eq!(waited.get(), 2);
    // A wait that ends in an error (a place refused) is the pick's.
    assert_eq!(
        pick_when_there(&place, &state, None, None, |_| Err("refused".to_string())),
        Err("refused".to_string())
    );
}

/// dstack #713, mbc 28.12.2026: slot 1 dasio's, 2 dlisten's (fixed), 3
/// smixer's. After a restart smixer was there before dlisten and took its
/// slot, and dlisten had no device.
#[test]
fn a_device_gets_its_slot_of_last_time_whoever_starts_first() {
    let (_dir, state) = state();
    assert_eq!(pick_free(&state, but(&[0, 1, 2]), || ()), Some(slot(3)));
    // The restart: dlisten is not there yet.
    assert_eq!(pick_free(&state, but(&[0, 1]), || ()), Some(slot(3)));
    assert_eq!(pick_free(&state, but(&[]), || ()), Some(slot(3)));
}

/// A slot kept while the device it is fixed to was away: found taken once,
/// the device moves and keeps the new one.
#[test]
fn a_kept_slot_that_is_taken_gives_way_for_good() {
    let (_dir, state) = state();
    assert_eq!(pick_free(&state, but(&[0, 1]), || ()), Some(slot(2)));
    assert_eq!(pick_free(&state, but(&[0, 1, 2]), || ()), Some(slot(3)));
    assert_eq!(pick_free(&state, but(&[0, 1]), || ()), Some(slot(3)));
}

/// Two devices of one PC keep one slot each; no free slot changes nothing.
#[test]
fn each_state_file_has_its_own_slot() {
    let ((_a, first), (_b, second)) = (state(), state());
    assert_eq!(pick_free(&first, but(&[]), || ()), Some(slot(0)));
    assert_eq!(pick_free(&second, but(&[0]), || ()), Some(slot(1)));
    assert_eq!(pick_free(&second, |_| false, || ()), None);
    assert_eq!(pick_free(&second, but(&[]), || ()), Some(slot(1)));
    assert_eq!(pick_free(&first, but(&[]), || ()), Some(slot(0)));
    assert_eq!(
        kept_file(Path::new("/s/pc-dlisten.toml")),
        PathBuf::from("/s/pc-dlisten.slot")
    );
}

/// What is no slot in the file (cut, by hand, past the last) counts as
/// none kept; a file that cannot be written does not stop the pick.
#[test]
fn a_kept_file_that_says_no_slot_is_as_none() {
    let (_dir, state) = state();
    std::fs::create_dir_all(state.parent().unwrap()).unwrap();
    for text in ["", "x", "-1", "15", "70000"] {
        std::fs::write(kept_file(&state), text).unwrap();
        assert_eq!(
            pick_free(&state, but(&[0]), || ()),
            Some(slot(1)),
            "{text:?}"
        );
        assert_eq!(
            pick_free(&state, but(&[]), || ()),
            Some(slot(1)),
            "{text:?}"
        );
    }
    std::fs::write(kept_file(&state), "14\n").unwrap();
    assert_eq!(pick_free(&state, but(&[]), || ()), Some(slot(14)));
    // Its folder is a file: nothing can be kept there.
    let under = kept_file(&state).join("device.toml");
    assert_eq!(pick_free(&under, but(&[0]), || ()), Some(slot(1)));
}

/// A restart while the run before still closes its sockets: the device
/// waits for its own slot instead of taking another device's.
#[test]
fn a_kept_slot_is_waited_for_a_moment() {
    let (_dir, state) = state();
    assert_eq!(pick_free(&state, but(&[0]), || ()), Some(slot(1)));
    let pauses = std::cell::Cell::new(0);
    let until = |n: u32| {
        let pauses = &pauses;
        move |p: &Ports| *p != slot(1).0 || pauses.get() >= n
    };
    let pause = || pauses.set(pauses.get() + 1);
    assert_eq!(pick_free(&state, until(3), pause), Some(slot(1)));
    assert_eq!(pauses.get(), 3, "no longer than needed");
    pauses.set(0);
    assert_eq!(pick_free(&state, until(LOOKS), pause), Some(slot(0)));
    assert_eq!(pauses.get(), LOOKS - 1, "then it moves");
}

#[test]
fn no_file_keeps_nothing_and_an_unreadable_one_is_an_error() {
    let (_dir, state) = state();
    assert_eq!(kept(&kept_file(&state)).unwrap(), None);
    std::fs::create_dir_all(kept_file(&state)).unwrap();
    assert!(kept(&kept_file(&state)).is_err());
}
