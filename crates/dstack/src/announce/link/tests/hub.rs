// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The hub: its decisions on fake input, and a hub on loopback driven by a
//! raw link (the frames by hand), its daemon the process's one on
//! 127.0.0.1 (`announce::mdns::tests::ONE_DAEMON`: one test at a time).

use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::{MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::super::hub::*;
use super::super::wire::{
    Frames, MIN_PROTO, PROTO, RENAMED_MOST, ToDevice, ToHub, read_into, write_frame,
};
use super::super::{LEASE, MAX_LINKS};
use crate::announce::mdns::{GOODBYE_WAIT, Mdns};
use crate::announce::{CHAN_SERVICE, ServiceRecord};
use crate::winsock::ClonePrivate as _;

const LO: Ipv4Addr = Ipv4Addr::LOCALHOST;

#[test]
fn a_name_is_its_link_s_until_that_link_gives_it_up() {
    let mut o = Owners::default();
    assert_eq!(o.claim("A._x", 1, "obs"), Claim::Taken);
    assert_eq!(
        o.claim("a._X", 1, "obs"),
        Claim::Taken,
        "its own again (names compare without case)"
    );
    assert_eq!(o.claim("a._x", 2, "sp"), Claim::Refused, "another app's");
    assert!(!o.release("a._x", 2), "not link 2's");
    assert_eq!(o.claim("b", 1, "obs"), Claim::Taken);
    assert_eq!(o.claim("c", 2, "sp"), Claim::Taken);
    assert_eq!(o.release_all(1), ["a._x", "b"]);
    assert_eq!(o.claim("a._x", 2, "sp"), Claim::Taken, "free once given up");
    assert!(o.release("A._X", 2));
    assert!(!o.release("a._x", 2), "already free");
    assert_eq!(o.claim("a._x", 3, "sp"), Claim::Taken);
    assert_eq!(o.release_all(2), ["c"]);
    assert_eq!(o.release_all(2), Vec::<String>::new());
}

#[test]
fn a_newer_link_of_the_same_app_takes_its_names_over() {
    let mut o = Owners::default();
    assert_eq!(o.claim("a", 1, "obs@127.0.0.1"), Claim::Taken);
    assert_eq!(o.claim("b", 1, "obs@127.0.0.1"), Claim::Taken);
    assert_eq!(o.claim("a", 2, "obs@127.0.0.1"), Claim::TakenOver);
    assert_eq!(
        o.claim("a", 2, "obs@127.0.0.1"),
        Claim::Taken,
        "its own now"
    );
    assert_eq!(
        o.claim("a", 1, "obs@127.0.0.1"),
        Claim::Refused,
        "the older link never takes it back"
    );
    assert_eq!(
        o.claim("a", 3, "obs@127.0.0.2"),
        Claim::Refused,
        "another address"
    );
    assert!(!o.release("a", 1), "the old link's no more");
    assert_eq!(o.release_all(1), ["b"], "the old link's end takes only b");
    assert_eq!(o.release_all(2), ["a"]);
}

#[test]
fn a_link_s_names_are_read_without_being_released() {
    let mut o = Owners::default();
    assert_eq!(o.claim("B", 1, "obs"), Claim::Taken);
    assert_eq!(o.claim("a", 1, "obs"), Claim::Taken);
    assert_eq!(o.claim("c", 2, "sp"), Claim::Taken);
    assert!(o.holds("A", 1), "names compare without case");
    assert!(!o.holds("a", 2));
    assert!(!o.holds("x", 1));
    assert_eq!(o.held_by(1), ["a", "b"]);
    assert_eq!(o.held_by(1), ["a", "b"], "still held: read only");
    assert_eq!(o.claim("a", 3, "sp"), Claim::Refused, "held until released");
    assert_eq!(o.held_by(9), Vec::<String>::new());
}

#[test]
fn a_link_s_owner_key_is_its_app_and_address() {
    let a = Admitted {
        ip: LO,
        app: "obs64".into(),
        version: "x".into(),
        proto: PROTO,
    };
    assert_eq!(a.who(), "obs64@127.0.0.1");
}

#[test]
fn a_link_has_room_for_a_new_name_under_its_most_and_always_for_its_own() {
    let mut held: std::collections::BTreeSet<String> = (0..super::super::MAX_RECORDS - 1)
        .map(|n| n.to_string())
        .collect();
    assert!(room_for(&held, "new"));
    held.insert("last".into());
    assert!(!room_for(&held, "new"), "at the most");
    assert!(room_for(&held, "last"), "a change of its own");
}

#[test]
fn a_wait_ends_when_done_or_at_its_bound() {
    let mut asked = 0;
    assert!(wait_for(
        || {
            asked += 1;
            asked == 3
        },
        Duration::from_secs(5)
    ));
    assert_eq!(asked, 3, "asked until done");
    let since = Instant::now();
    assert!(!wait_for(|| false, Duration::from_millis(50)));
    assert!(since.elapsed() >= Duration::from_millis(50));
}

fn hello(proto: u16, ip: Ipv4Addr) -> ToHub {
    ToHub::Hello {
        proto,
        version: "0.6.297".into(),
        app: "obs".into(),
        ip,
    }
}

#[test]
fn a_hello_of_our_protocol_and_a_local_address_is_taken() {
    let ours = |ip: Ipv4Addr| ip == LO;
    assert_eq!(
        admit(&hello(PROTO, LO), ours),
        Ok(Admitted {
            ip: LO,
            app: "obs".into(),
            version: "0.6.297".into(),
            proto: PROTO,
        })
    );
    // A device of 0.6.298 to 0.6.300 (protocol 1, no queries) is served.
    assert_eq!(admit(&hello(MIN_PROTO, LO), ours).map(|a| a.proto), Ok(1));
    let other = admit(&hello(PROTO + 1, LO), ours).unwrap_err();
    assert!(
        other.contains("protocol 3") && other.contains("(1 to 2)"),
        "{other}"
    );
    let old = admit(&hello(MIN_PROTO - 1, LO), ours).unwrap_err();
    assert!(old.contains("protocol 0"), "{old}");
    let foreign = admit(&hello(PROTO, Ipv4Addr::new(192, 0, 2, 1)), ours).unwrap_err();
    assert!(foreign.contains("no interface"), "{foreign}");
    let not_hello = admit(&ToHub::Ping, ours).unwrap_err();
    assert!(not_hello.contains("no Hello"), "{not_hello}");
}

#[test]
fn the_pc_s_own_addresses_are_held_and_others_not() {
    assert!(held_locally(LO));
    assert!(!held_locally(Ipv4Addr::new(192, 0, 2, 1)));
}

fn record(device: &str, ip: Ipv4Addr) -> ServiceRecord {
    ServiceRecord {
        service: CHAN_SERVICE,
        instance: format!("TX 1@{device}"),
        host: format!("{device}.local."),
        ip,
        port: 4455,
        txt: vec!["id=1".to_string()],
    }
}

#[test]
fn a_record_must_be_the_link_s_address_and_under_local() {
    assert_eq!(check_record(&record("a", LO), LO), Ok(()));
    let mut upper = record("a", LO);
    upper.host = "A.LOCAL.".into();
    assert_eq!(check_record(&upper, LO), Ok(()));
    let other = check_record(&record("a", Ipv4Addr::new(127, 0, 0, 2)), LO).unwrap_err();
    assert!(other.contains("address"), "{other}");
    let mut host = record("a", LO);
    host.host = "a.example.".into();
    assert!(check_record(&host, LO).unwrap_err().contains(".local."));
}

#[test]
fn a_link_s_end_names_its_cause() {
    assert_eq!(ended(&Ok(0)), "the device closed the link");
    for kind in [io::ErrorKind::WouldBlock, io::ErrorKind::TimedOut] {
        assert_eq!(
            ended(&Err(io::Error::from(kind))),
            format!("no frame within the lease ({} s)", LEASE.as_secs())
        );
    }
    let reset = ended(&Err(io::Error::from(io::ErrorKind::ConnectionReset)));
    assert!(reset.starts_with("the link failed: "), "{reset}");
}

/// The daemons on 127.0.0.1, one test at a time.
pub(super) fn one_daemon() -> MutexGuard<'static, ()> {
    crate::announce::mdns::tests::ONE_DAEMON
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// A hub on 127.0.0.1, an OS-chosen port.
pub(super) fn hub() -> Hub {
    Hub::start(TcpListener::bind((LO, 0)).unwrap()).unwrap()
}

/// The daemon's counts of registered and withdrawn records (the test holds
/// it, so it is the hub's whatever links come and go).
pub(super) fn counts(mdns: &Mdns) -> (i64, i64) {
    let m = mdns.settle(GOODBYE_WAIT).unwrap();
    let n = |k: &str| m.get(k).copied().unwrap_or(0);
    (n("register"), n("unregister"))
}

/// Waits up to `bound` for `done`; whether it came.
pub(super) fn within(bound: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + bound;
    while !done() {
        if deadline.saturating_duration_since(Instant::now()).is_zero() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

/// A link driven by hand.
pub(super) struct Raw {
    s: TcpStream,
    frames: Frames,
}

impl Raw {
    pub(super) fn to(hub: SocketAddr) -> Raw {
        let s = TcpStream::connect(hub).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        Raw {
            s,
            frames: Frames::default(),
        }
    }

    pub(super) fn send(&mut self, m: &ToHub) {
        write_frame(&mut self.s, &m.encode().unwrap()).unwrap();
    }

    pub(super) fn send_bytes(&mut self, frame: &[u8]) {
        write_frame(&mut self.s, frame).unwrap();
    }

    /// The next frame, `None` once the hub closed the link.
    pub(super) fn next(&mut self) -> Option<ToDevice> {
        loop {
            if let Some(f) = self.frames.take().unwrap() {
                return Some(ToDevice::decode(&f).unwrap());
            }
            match read_into(&mut self.s, &mut self.frames) {
                Ok(0) => return None,
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => return None,
                Err(e) => panic!("no frame from the hub: {e}"),
            }
        }
    }

    /// The next frame that is no heard datagram.
    pub(super) fn answer(&mut self) -> Option<ToDevice> {
        loop {
            match self.next() {
                Some(ToDevice::Heard(_)) => {}
                other => return other,
            }
        }
    }

    /// Hello (the app `obs`), welcomed.
    pub(super) fn linked(hub: SocketAddr) -> Raw {
        Raw::linked_as(hub, "obs")
    }

    /// Hello of `app`, welcomed.
    pub(super) fn linked_as(hub: SocketAddr, app: &str) -> Raw {
        let mut r = Raw::to(hub);
        r.send(&ToHub::Hello {
            proto: PROTO,
            version: "0.6.297".into(),
            app: app.into(),
            ip: LO,
        });
        assert!(matches!(
            r.answer(),
            Some(ToDevice::Welcome { proto: PROTO, .. })
        ));
        r
    }

    /// A Sync answered: every frame before it ran.
    pub(super) fn sync(&mut self, id: u32) -> Vec<ToDevice> {
        self.send(&ToHub::Sync { id });
        let mut before = Vec::new();
        loop {
            match self.answer() {
                Some(ToDevice::Synced { id: got }) if got == id => return before,
                Some(other) => before.push(other),
                None => panic!("the hub closed the link before the Sync"),
            }
        }
    }

    pub(super) fn close(self) {
        let _ = self.s.shutdown(std::net::Shutdown::Both);
    }
}

#[test]
fn a_link_s_record_is_registered_and_withdrawn_by_its_own_frames() {
    let _one = one_daemon();
    let mdns = Mdns::shared(LO).unwrap();
    let hub = hub();
    let mut r = Raw::linked(hub.addr());
    let (reg, unreg) = counts(&mdns);
    r.send(&ToHub::Register(record("hub-test-own", LO)));
    assert_eq!(r.sync(1), []);
    assert_eq!(counts(&mdns).0 - reg, 1);
    r.send(&ToHub::Unregister {
        fullname: "TX 1@hub-test-own._netaudio-chan._udp.local.".into(),
    });
    assert_eq!(r.sync(2), []);
    assert_eq!(counts(&mdns).1 - unreg, 1, "withdrawn (names without case)");
    // A withdrawal of what it does not hold is refused; nothing goes.
    r.send(&ToHub::Unregister {
        fullname: "x._netaudio-chan._udp.local.".into(),
    });
    assert!(matches!(r.sync(3)[..], [ToDevice::Refused { .. }]));
    assert_eq!(counts(&mdns).1 - unreg, 1);
    r.close();
    assert!(within(Duration::from_secs(2), || hub.links() == 0));
    assert_eq!(counts(&mdns).1 - unreg, 1, "nothing left to withdraw");
}

/// A device of 0.6.298 to 0.6.300 (protocol 1) on a new hub: welcomed in
/// its own protocol (its `welcomed` takes only 1), its records taken.
#[test]
fn a_hello_of_the_oldest_protocol_is_welcomed_in_it_and_its_records_taken() {
    let _one = one_daemon();
    let mdns = Mdns::shared(LO).unwrap();
    let hub = hub();
    let mut r = Raw::to(hub.addr());
    r.send(&hello(MIN_PROTO, LO));
    assert!(
        matches!(r.answer(), Some(ToDevice::Welcome { proto: 1, .. })),
        "welcomed in protocol 1"
    );
    let (reg, _) = counts(&mdns);
    r.send(&ToHub::Register(record("hub-test-old", LO)));
    assert_eq!(r.sync(1), []);
    assert_eq!(counts(&mdns).0 - reg, 1);
    r.close();
    assert!(within(Duration::from_secs(2), || hub.links() == 0));
}

/// dstack #609: a device announces its record again with a changed TXT
/// (its leg filter or mDNS state, `daemon::serve`) on the same link; the
/// hub takes it as the link's own record (no refusal) and registers it
/// again, withdrawing nothing.
#[test]
fn a_link_s_record_announced_again_with_a_new_txt_is_registered_again() {
    let _one = one_daemon();
    let mdns = Mdns::shared(LO).unwrap();
    let hub = hub();
    let mut r = Raw::linked(hub.addr());
    let (reg, unreg) = counts(&mdns);
    let first = record("hub-test-txt", LO);
    r.send(&ToHub::Register(first.clone()));
    assert_eq!(r.sync(1), []);
    let mut again = first;
    again.txt.push("dstack_leg_filter=open".to_string());
    r.send(&ToHub::Register(again));
    assert_eq!(r.sync(2), [], "the link's own name is taken again");
    assert_eq!(counts(&mdns), (reg + 2, unreg));
    r.close();
    assert!(within(Duration::from_secs(2), || hub.links() == 0));
    assert_eq!(
        counts(&mdns).1 - unreg,
        1,
        "one record withdrawn at the end"
    );
}

#[test]
fn a_closed_link_s_records_are_withdrawn_at_once() {
    let _one = one_daemon();
    let mdns = Mdns::shared(LO).unwrap();
    let hub = hub();
    let mut r = Raw::linked(hub.addr());
    r.send(&ToHub::Register(record("hub-test-closed-a", LO)));
    r.send(&ToHub::Register(record("hub-test-closed-b", LO)));
    r.sync(1);
    let (_, unreg) = counts(&mdns);
    r.close();
    assert!(
        within(Duration::from_secs(2), || counts(&mdns).1 - unreg == 2),
        "the goodbyes of a crashed app's records"
    );
    assert!(within(Duration::from_secs(2), || hub.links() == 0));
}

#[test]
fn a_silent_link_is_withdrawn_after_the_lease_and_not_before() {
    let _one = one_daemon();
    let mdns = Mdns::shared(LO).unwrap();
    let hub = hub();
    let mut r = Raw::linked(hub.addr());
    r.send(&ToHub::Register(record("hub-test-silent", LO)));
    r.sync(1);
    let (_, unreg) = counts(&mdns);
    let since = Instant::now();
    assert!(within(LEASE + Duration::from_secs(2), || counts(&mdns).1 > unreg));
    let after = since.elapsed();
    assert!(
        after >= LEASE - Duration::from_millis(200),
        "withdrawn after {after:?}"
    );
    assert_eq!(r.next(), None, "the hub closed the link");
}

#[test]
fn a_ping_keeps_a_link_past_the_lease() {
    let _one = one_daemon();
    let mdns = Mdns::shared(LO).unwrap();
    let hub = hub();
    let mut r = Raw::linked(hub.addr());
    r.send(&ToHub::Register(record("hub-test-pinged", LO)));
    r.sync(1);
    let (_, unreg) = counts(&mdns);
    let until = Instant::now() + LEASE + Duration::from_secs(1);
    while Instant::now() < until {
        r.send(&ToHub::Ping);
        std::thread::sleep(Duration::from_millis(500));
    }
    assert_eq!(counts(&mdns).1, unreg, "kept while it pings");
    assert_eq!(r.sync(2), []);
    r.close();
}

#[test]
fn a_name_another_link_holds_is_refused_and_its_record_kept() {
    let _one = one_daemon();
    let mdns = Mdns::shared(LO).unwrap();
    let hub = hub();
    let mut a = Raw::linked_as(hub.addr(), "obs");
    let mut b = Raw::linked_as(hub.addr(), "songplayer");
    a.send(&ToHub::Register(record("hub-test-twice", LO)));
    a.sync(1);
    let (reg, unreg) = counts(&mdns);
    b.send(&ToHub::Register(record("hub-test-twice", LO)));
    match &b.sync(1)[..] {
        [ToDevice::Refused { why }] => assert!(why.contains("another link"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(counts(&mdns).0, reg, "not registered again");
    b.close();
    assert!(within(Duration::from_secs(2), || hub.links() == 1));
    assert_eq!(counts(&mdns).1, unreg, "B's end takes none of A's");
    a.close();
    assert!(within(Duration::from_secs(2), || counts(&mdns).1 - unreg == 1));
}

/// #612's review: a device whose link ended registers its records again on
/// a new link at once, maybe before the hub's thread closed the old one.
/// The new link of the same app takes them over; the old one's end and its
/// own withdrawal take nothing of them.
#[test]
fn a_newer_link_of_the_same_app_takes_over_and_the_old_one_s_end_keeps_its_records() {
    let _one = one_daemon();
    let mdns = Mdns::shared(LO).unwrap();
    let hub = hub();
    let mut old = Raw::linked(hub.addr());
    old.send(&ToHub::Register(record("hub-test-over-a", LO)));
    old.send(&ToHub::Register(record("hub-test-over-b", LO)));
    old.sync(1);
    let mut new = Raw::linked(hub.addr());
    new.send(&ToHub::Register(record("hub-test-over-a", LO)));
    assert_eq!(new.sync(1), [], "taken over, not refused");
    let (reg, unreg) = counts(&mdns);
    // A late Register of the old link (a frame it sent before its end)
    // takes nothing back.
    old.send(&ToHub::Register(record("hub-test-over-a", LO)));
    match &old.sync(2)[..] {
        [ToDevice::Refused { why }] => assert!(why.contains("another link"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(counts(&mdns).0, reg, "not registered again");
    old.send(&ToHub::Unregister {
        fullname: "TX 1@hub-test-over-a._netaudio-chan._udp.local.".into(),
    });
    assert_eq!(old.sync(3), []);
    assert_eq!(
        counts(&mdns).1,
        unreg,
        "the old link's withdrawal takes none"
    );
    old.close();
    // The old link's end withdraws b only.
    assert!(within(Duration::from_secs(2), || counts(&mdns).1 - unreg == 1));
    assert!(within(Duration::from_secs(2), || hub.links() == 1));
    new.close();
    assert!(within(Duration::from_secs(2), || counts(&mdns).1 - unreg == 2));
}

#[test]
fn a_record_of_another_address_or_a_second_hello_is_refused() {
    let _one = one_daemon();
    let mdns = Mdns::shared(LO).unwrap();
    let hub = hub();
    let mut r = Raw::linked(hub.addr());
    let (reg, _) = counts(&mdns);
    r.send(&ToHub::Register(record(
        "hub-test-other",
        Ipv4Addr::new(127, 0, 0, 2),
    )));
    r.send(&hello(PROTO, LO));
    let mut bad = record("hub-test-bad", LO);
    // mdns-sd refuses a TXT key that is not ASCII.
    bad.txt = vec!["\u{fc}=1".into()];
    r.send(&ToHub::Register(bad));
    let refused = r.sync(1);
    assert_eq!(refused.len(), 3, "{refused:?}");
    for (msg, text) in refused.iter().zip(["address", "second Hello", "mdns-sd"]) {
        assert!(
            matches!(msg, ToDevice::Refused { why } if why.contains(text)),
            "{msg:?} for {text}"
        );
    }
    assert_eq!(counts(&mdns).0, reg);
    r.close();
}

#[test]
fn a_hello_of_another_protocol_or_address_and_a_frame_not_read_end_the_link() {
    let _one = one_daemon();
    let hub = hub();
    for first in [
        hello(PROTO + 1, LO),
        hello(PROTO, Ipv4Addr::new(192, 0, 2, 1)),
        ToHub::Ping,
    ] {
        let mut r = Raw::to(hub.addr());
        r.send(&first);
        assert!(
            matches!(r.next(), Some(ToDevice::Refused { .. })),
            "{first:?}"
        );
        assert_eq!(r.next(), None, "closed after {first:?}");
    }
    // A record of a type that is not ours ends a linked link.
    let mut r = Raw::linked(hub.addr());
    let mut frame = ToHub::Register(record("hub-test-type", LO))
        .encode()
        .unwrap();
    let at = frame.windows(5).position(|w| w == b"-chan").unwrap();
    frame[at + 1] = b'x';
    r.send_bytes(&frame);
    assert_eq!(r.answer(), None);
    assert!(within(Duration::from_secs(2), || hub.links() == 0));
}

#[test]
fn the_hub_refuses_a_link_past_its_most() {
    let _one = one_daemon();
    let hub = hub();
    // Linked and pinging, so none ends on its lease before the last comes.
    let mut held: Vec<Raw> = (0..MAX_LINKS).map(|_| Raw::linked(hub.addr())).collect();
    for r in &mut held {
        r.send(&ToHub::Ping);
    }
    assert_eq!(hub.links(), MAX_LINKS);
    let mut over = Raw::to(hub.addr());
    match over.next() {
        Some(ToDevice::Refused { why }) => assert!(why.contains("at most 32"), "{why}"),
        other => panic!("{other:?}"),
    }
    drop(held);
}

#[test]
fn the_hub_hands_what_its_socket_hears_to_a_listening_link() {
    use std::net::UdpSocket;
    let _one = one_daemon();
    let hub = hub();
    let mut r = Raw::linked(hub.addr());
    r.send(&ToHub::Listen);
    r.send(&ToHub::Listen);
    r.sync(1);
    let sender = UdpSocket::bind((LO, 0)).unwrap();
    socket2::SockRef::from(&sender)
        .set_multicast_if_v4(&LO)
        .unwrap();
    let me = sender.local_addr().unwrap();
    let mut tag = [0u8; 12];
    tag[..2].copy_from_slice(&0x4612u16.to_be_bytes());
    tag[2] = 0x84;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut heard = 0;
    while heard == 0 {
        assert!(Instant::now() < deadline, "nothing handed on");
        sender.send_to(&tag, ("224.0.0.251", 5353)).unwrap();
        // A second Listen started no second copy: each datagram comes once.
        r.s.set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        loop {
            let got = match r.frames.take().unwrap() {
                Some(f) => ToDevice::decode(&f).unwrap(),
                None => match read_into(&mut r.s, &mut r.frames) {
                    Ok(0) => panic!("the hub closed the stream"),
                    Ok(_) => continue,
                    Err(_) => break,
                },
            };
            if let ToDevice::Heard(d) = got
                && d.bytes == tag
            {
                assert_eq!(SocketAddr::V4(d.from), me);
                heard += 1;
            }
        }
    }
    assert_eq!(heard, 1, "one copy a datagram");
    r.close();
}

/// A refusal of a device that already closed ends at once (its read sees
/// the end), not at the drain's bound.
#[test]
fn a_refusal_of_a_closed_device_ends_at_once() {
    let listener = TcpListener::bind((LO, 0)).unwrap();
    let device = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (hub_side, _) = listener.accept().unwrap();
    drop(device);
    let since = Instant::now();
    refuse(&hub_side, "full");
    assert!(since.elapsed() < REFUSE_DRAIN / 2, "{:?}", since.elapsed());
}

/// A record the daemon refused stays the link's: its withdrawal is the
/// daemon's to refuse, never "a record this link does not hold" (#612's
/// third review).
#[test]
fn a_record_the_daemon_refused_stays_the_link_s() {
    let _one = one_daemon();
    let mdns = Mdns::shared(LO).unwrap();
    let hub = hub();
    let mut r = Raw::linked(hub.addr());
    // The daemon gone: it refuses every command from now on.
    let _stopping = mdns.daemon().shutdown().unwrap();
    assert!(within(Duration::from_secs(2), || mdns
        .daemon()
        .get_metrics()
        .is_err()));
    r.send(&ToHub::Register(record("hub-test-refused", LO)));
    match r.answer() {
        Some(ToDevice::Refused { why }) => {
            assert!(why.contains("daemon refused a record"), "{why}")
        }
        other => panic!("{other:?}"),
    }
    r.send(&ToHub::Unregister {
        fullname: "TX 1@hub-test-refused._netaudio-chan._udp.local.".into(),
    });
    match r.answer() {
        Some(ToDevice::Refused { why }) => {
            assert!(why.contains("daemon refused a withdrawal"), "{why}")
        }
        other => panic!("{other:?}"),
    }
    r.close();
}

/// #612's review: a refusal reads what the device sent for at most
/// `REFUSE_DRAIN` in all, even from a device that keeps sending (the
/// accept thread refuses past `MAX_LINKS`), and the device reads the
/// reason, not a reset.
#[test]
fn a_refusal_drains_a_bounded_time_and_the_device_reads_its_reason() {
    let listener = TcpListener::bind((LO, 0)).unwrap();
    let mut device = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (hub_side, _) = listener.accept().unwrap();
    let mut writer = device.clone_private().unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let theirs = std::sync::Arc::clone(&stop);
    // A device that keeps sending while it is refused.
    let trickle = std::thread::spawn(move || {
        while !theirs.load(std::sync::atomic::Ordering::Relaxed) {
            if writer.write_all(&[0, 1, 0x05]).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let since = Instant::now();
    refuse(&hub_side, "full");
    let took = since.elapsed();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    trickle.join().unwrap();
    assert!(took >= REFUSE_DRAIN, "{took:?}");
    assert!(took < REFUSE_DRAIN * 3, "{took:?}");
    device
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut frames = Frames::default();
    let mut got = None;
    while got.is_none() {
        assert!(
            read_into(&mut device, &mut frames).unwrap() > 0,
            "no reason read"
        );
        got = frames.take().unwrap();
    }
    assert_eq!(
        ToDevice::decode(&got.unwrap()),
        Ok(ToDevice::Refused { why: "full".into() })
    );
}

#[test]
fn a_dropped_hub_closes_its_links_and_withdraws() {
    let _one = one_daemon();
    let mdns = Mdns::shared(LO).unwrap();
    let hub = hub();
    let addr = hub.addr();
    let mut r = Raw::linked(addr);
    r.send(&ToHub::Register(record("hub-test-drop", LO)));
    r.sync(1);
    let (_, unreg) = counts(&mdns);
    drop(hub);
    assert_eq!(counts(&mdns).1 - unreg, 1);
    assert_eq!(r.next(), None);
    assert!(TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err());
    let _ = r.s.write_all(&[0]);
}

/// dstack #680: the hosts a link is told of are those of the records it
/// still holds, and one frame names at most [`RENAMED_MOST`].
#[test]
fn a_link_is_told_the_renamed_hosts_of_its_own_records_and_no_more_than_fit() {
    use crate::announce::names::tests::changed;
    use mdns_sd::RRType;
    let _one = one_daemon();
    let mdns = Mdns::shared(LO).unwrap();
    let hub = hub();
    let mut r = Raw::to(hub.addr());
    r.send(&ToHub::Hello {
        proto: PROTO,
        version: "1.0.1".into(),
        app: "obs".into(),
        ip: LO,
    });
    assert!(matches!(r.answer(), Some(ToDevice::Welcome { .. })));
    let recs: Vec<ServiceRecord> = (0..=RENAMED_MOST)
        .map(|n| record(&format!("hub-test-r{n:03}"), LO))
        .collect();
    for rec in &recs {
        r.send(&ToHub::Register(rec.clone()));
    }
    r.sync(1);
    let names = mdns.names();
    names.on(changed(&recs[0].host, "a-2.local.", RRType::A));
    names.on(changed(&recs[1].host, "b-2.local.", RRType::A));
    // The last list told by the frame after the next (the hub looks after
    // each frame, so a change may already be told with the one before).
    let told = |r: &mut Raw, id: u32| -> Vec<String> {
        let mut got = r.sync(id);
        got.extend(r.sync(id + 1));
        got.into_iter()
            .map(|m| match m {
                ToDevice::Renamed(all) => all.into_iter().map(|x| x.now).collect(),
                other => panic!("{other:?}"),
            })
            .next_back()
            .unwrap_or_default()
    };
    assert_eq!(told(&mut r, 10), ["a-2.local.", "b-2.local."]);
    let fullname = format!("{}.{}", recs[0].instance, recs[0].service);
    r.send(&ToHub::Unregister { fullname });
    assert_eq!(told(&mut r, 20), ["b-2.local."], "the first is gone");
    r.send(&ToHub::Register(recs[0].clone()));
    for rec in &recs {
        names.on(changed(&rec.host, "z-2.local.", RRType::A));
    }
    assert_eq!(told(&mut r, 40).len(), RENAMED_MOST);
    r.close();
}
