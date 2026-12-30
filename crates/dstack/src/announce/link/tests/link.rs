// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A device process's link to a hub on loopback: records through an
//! announcer, the goodbyes confirmed, the heard datagrams, a hub that went
//! away and came back.

use std::net::{Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::super::client::{Link, Told, link_ended, older_hub, ping_due, read_ended, welcomed};
use super::super::hub::Hub;
use super::super::wire::{MIN_PROTO, PROTO, ToDevice};
use super::super::{PING_EVERY, Search, WELCOME_WAIT};
use super::hub::{counts, hub, one_daemon, within};
use crate::announce::mdns::{GOODBYE_WAIT, Heard, Mdns, Taps};
use crate::announce::{Announcer, CHAN_SERVICE, ServiceRecord};

const LO: Ipv4Addr = Ipv4Addr::LOCALHOST;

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
fn a_welcome_of_our_protocol_is_taken_and_anything_else_says_why_not() {
    let welcome = |proto| ToDevice::Welcome {
        proto,
        version: "9.9.9".into(),
    };
    assert_eq!(welcomed(&welcome(PROTO)), Ok(PROTO));
    // A hub of 0.6.298 to 0.6.300 (protocol 1) takes the records, relays
    // no query.
    assert_eq!(welcomed(&welcome(MIN_PROTO)), Ok(1));
    for proto in [PROTO + 1, MIN_PROTO - 1] {
        let other = welcomed(&welcome(proto)).unwrap_err();
        assert!(
            other.contains("dmdns 9.9.9") && other.contains(&format!("protocol {proto}")),
            "{other}"
        );
    }
    let refused = welcomed(&ToDevice::Refused { why: "full".into() }).unwrap_err();
    assert!(refused.contains("refused the link: full"), "{refused}");
    assert!(welcomed(&ToDevice::Synced { id: 1 }).is_err());
}

#[test]
fn only_a_hub_s_refusal_of_our_protocol_is_greeted_again_in_the_oldest() {
    // dmdns 0.6.298 to 0.6.300's words, through `welcomed`.
    let old = welcomed(&ToDevice::Refused {
        why: "the link's protocol 2 is not the hub's 1: update dstack or dmdns".into(),
    })
    .unwrap_err();
    assert!(older_hub(&old), "{old}");
    // This hub's words for a newer device.
    let new = welcomed(&ToDevice::Refused {
        why: "the link's protocol 3 is not one the hub speaks (1 to 2): update dstack or dmdns"
            .into(),
    })
    .unwrap_err();
    assert!(older_hub(&new), "{new}");
    for other in [
        "the mDNS hub refused the link: no interface of this PC holds the device's address",
        "the mDNS hub refused the link: the hub serves at most 32 links",
        "the mDNS hub (dmdns 9) speaks protocol 3, this dstack 1 to 2",
        "no mDNS hub at 127.0.0.1:1: refused",
    ] {
        assert!(!older_hub(other), "{other}");
    }
}

/// A hub of 0.6.298 to 0.6.300 on loopback: a Hello of another protocol
/// than 1 refused in its words, one of protocol 1 welcomed; every frame
/// after it read (pings, registrations) and none answered.
fn old_hub() -> SocketAddr {
    use super::super::wire::{Frames, ToHub, read_into, write_frame};
    let l = TcpListener::bind((LO, 0)).unwrap();
    let at = l.local_addr().unwrap();
    std::thread::spawn(move || {
        for s in l.incoming().take(4) {
            let Ok(mut s) = s else { return };
            std::thread::spawn(move || {
                let mut frames = Frames::default();
                loop {
                    while let Ok(Some(f)) = frames.take() {
                        let answer = match ToHub::decode(&f) {
                            Ok(ToHub::Hello { proto: 1, .. }) => ToDevice::Welcome {
                                proto: 1,
                                version: "0.6.300".into(),
                            },
                            Ok(ToHub::Hello { proto, .. }) => ToDevice::Refused {
                                why: format!(
                                    "the link's protocol {proto} is not the hub's 1: update \
                                     dstack or dmdns"
                                ),
                            },
                            _ => continue,
                        };
                        let _ = write_frame(&mut s, &answer.encode().unwrap());
                    }
                    if !matches!(read_into(&mut s, &mut frames), Ok(n) if n > 0) {
                        return;
                    }
                }
            });
        }
    });
    at
}

#[test]
fn an_older_hub_takes_the_records_and_the_lookups_keep_their_own_socket() {
    let _one = one_daemon();
    let link = Link::shared(LO, old_hub(), "link-test-old").unwrap();
    assert!(link.up());
    assert_eq!(link.proto(), MIN_PROTO, "greeted again in protocol 1");
    assert!(!link.relays());
    let port =
        crate::subscribe::instance::port::Port::open(LO, crate::subscribe::instance::MDNS).unwrap();
    assert!(!port.via_hub(), "its lookups: a socket of its own");
    assert!(port.socket().is_some());
    // A querier on it does not send to a hub that relays nothing.
    let e = link.querier().send(&[0; 12]).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::Unsupported);
}

#[test]
fn no_hub_is_an_error_at_once() {
    // A port just freed: nothing listens there.
    let port = TcpListener::bind((LO, 0)).unwrap().local_addr().unwrap();
    let since = Instant::now();
    let e = Link::shared(LO, port, "link-test").err().unwrap();
    assert!(e.contains("no mDNS hub at"), "{e}");
    assert!(since.elapsed() < Duration::from_secs(1));
}

#[test]
fn a_hub_that_never_answers_the_hello_is_an_error_within_the_wait() {
    // A listener that accepts (the kernel's backlog) and says nothing.
    let silent = TcpListener::bind((LO, 0)).unwrap();
    let since = Instant::now();
    let e = Link::shared(LO, silent.local_addr().unwrap(), "link-test")
        .err()
        .unwrap();
    assert!(e.contains("did not answer"), "{e}");
    assert!(since.elapsed() >= WELCOME_WAIT);
}

#[test]
fn a_refused_hello_is_the_link_s_error() {
    let _one = one_daemon();
    let hub = hub();
    let e = Link::shared(Ipv4Addr::new(192, 0, 2, 1), hub.addr(), "link-test")
        .err()
        .unwrap();
    assert!(
        e.contains("refused the link") && e.contains("no interface"),
        "{e}"
    );
}

#[test]
fn a_device_s_records_go_through_the_link_and_its_goodbye_is_confirmed() {
    let _one = one_daemon();
    let mdns = Mdns::shared(LO).unwrap();
    let hub = hub();
    let link = Link::shared(LO, hub.addr(), "link-test").unwrap();
    assert!(link.up());
    assert_eq!(link.ip(), LO);
    let again = Link::shared(LO, hub.addr(), "link-test").unwrap();
    assert!(
        Arc::ptr_eq(&link, &again),
        "one per process, address and hub"
    );
    let (reg, unreg) = counts(&mdns);
    let mut a = Announcer::new(Arc::clone(&link));
    let mut b = Announcer::new(Arc::clone(&link));
    a.announce(&[record("link-test-a", LO)]).unwrap();
    b.announce(&[record("link-test-b", LO), record("link-test-c", LO)])
        .unwrap();
    // The hub's answer ends the wait at once, not the wait's bound.
    let since = Instant::now();
    link.settle(GOODBYE_WAIT).unwrap();
    assert!(since.elapsed() < GOODBYE_WAIT / 2, "{:?}", since.elapsed());
    assert_eq!(counts(&mdns).0 - reg, 3);
    assert_eq!(link.records(), 3);
    link.withdraw(&mut a, GOODBYE_WAIT).unwrap();
    assert_eq!(counts(&mdns).1 - unreg, 1, "A's own record only");
    assert_eq!(link.records(), 2);
    assert_eq!(hub.links(), 1);
    drop((a, again));
    drop(b);
    // The last holder's drop closes the link: the hub withdraws B's.
    drop(link);
    assert!(within(Duration::from_secs(2), || counts(&mdns).1 - unreg == 3));
    assert!(within(Duration::from_secs(2), || hub.links() == 0));
}

#[test]
fn a_refused_record_is_counted() {
    let _one = one_daemon();
    let hub = hub();
    let link = Link::shared(LO, hub.addr(), "link-test").unwrap();
    let mut a = Announcer::new(Arc::clone(&link));
    let far: Vec<ServiceRecord> = (0..3)
        .map(|n| record(&format!("link-test-far-{n}"), Ipv4Addr::new(127, 0, 0, 2)))
        .collect();
    a.announce(&far).unwrap();
    link.settle(GOODBYE_WAIT).unwrap();
    assert_eq!(link.refusals(), 3, "each record of another address");
}

/// A datagram to the group from 127.0.0.1, until `l` hands it on.
fn heard(l: &crate::announce::mdns::Listener, tag: u16) -> SocketAddr {
    let sender = UdpSocket::bind((LO, 0)).unwrap();
    socket2::SockRef::from(&sender)
        .set_multicast_if_v4(&LO)
        .unwrap();
    let mut bytes = [0u8; 12];
    bytes[..2].copy_from_slice(&tag.to_be_bytes());
    bytes[2] = 0x84;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "nothing handed on");
        sender.send_to(&bytes, ("224.0.0.251", 5353)).unwrap();
        while let Ok(d) = l.recv_timeout(Duration::from_millis(100)) {
            if d.bytes == bytes {
                assert_eq!(SocketAddr::V4(d.from), sender.local_addr().unwrap());
                return sender.local_addr().unwrap();
            }
        }
    }
}

#[test]
fn the_hub_s_heard_datagrams_reach_the_link_s_listeners_and_meter() {
    let _one = one_daemon();
    let hub = hub();
    let link = Link::shared(LO, hub.addr(), "link-test").unwrap();
    let meter = link.meter().expect("the meter");
    heard(&link.listen(Heard::All), 0x4613);
    // And the listeners of a daemon a device moved from (dstack #612).
    let left = Arc::new(Taps::default());
    let early = left.listen(Heard::All);
    link.feed_also(left);
    heard(&early, 0x4615);
    // The meter is a listener of its own with its own thread: it counts the
    // datagram beside the test's listener, not before it (ubuntu CI, PR #614).
    assert!(
        within(Duration::from_secs(2), || meter.heard() >= 1),
        "the meter reads the same datagrams"
    );
    // A listener on the address from the running link (`Mdns::listen_on`
    // asks it when the process has no daemon there).
    let found = Link::listen_on(LO, Heard::All).expect("the running link's");
    heard(&found, 0x4614);
    assert!(Link::listen_on(Ipv4Addr::new(127, 0, 0, 2), Heard::All).is_none());
    drop(link);
    assert!(Link::listen_on(LO, Heard::All).is_none(), "it ended");
}

#[test]
fn a_link_registers_its_records_again_once_its_hub_is_back() {
    let _one = one_daemon();
    let mdns = Mdns::shared(LO).unwrap();
    let first = hub();
    let addr = first.addr();
    let link = Link::shared(LO, addr, "link-test").unwrap();
    let mut a = Announcer::new(Arc::clone(&link));
    a.announce(&[record("link-test-back", LO)]).unwrap();
    link.settle(GOODBYE_WAIT).unwrap();
    // The status reads the link's own flag (`mdns_via`), holding no link.
    let up = link.up_flag();
    assert!(up.load(std::sync::atomic::Ordering::Relaxed));
    drop(first);
    assert!(within(Duration::from_secs(2), || !link.up()));
    assert!(
        !up.load(std::sync::atomic::Ordering::Relaxed),
        "the same flag"
    );
    let e = link.settle(GOODBYE_WAIT).unwrap_err();
    assert_eq!(e, super::super::client::Settle::NotLinked);
    // A record registered meanwhile is kept for the hub's return.
    a.announce(&[
        record("link-test-back", LO),
        record("link-test-meanwhile", LO),
    ])
    .unwrap();
    let (reg, _) = counts(&mdns);
    let second = Hub::start(listen_again(addr)).unwrap();
    assert!(
        within(Duration::from_secs(5), || link.up()),
        "back within 5 s"
    );
    assert_eq!(link.reconnects(), 1);
    link.settle(GOODBYE_WAIT).unwrap();
    assert_eq!(counts(&mdns).0 - reg, 2, "both registered again");
    assert_eq!(second.links(), 1);
    // And once more: each return counted.
    drop(second);
    assert!(within(Duration::from_secs(2), || !link.up()));
    let third = Hub::start(listen_again(addr)).unwrap();
    assert!(within(Duration::from_secs(5), || link.up()));
    assert_eq!(link.reconnects(), 2);
    let (_, unreg) = counts(&mdns);
    link.withdraw(&mut a, GOODBYE_WAIT).unwrap();
    assert_eq!(counts(&mdns).1 - unreg, 2);
    drop(link);
    drop(third);
}

/// A device stopped while its hub is gone: nothing of it is on a hub, so
/// its goodbye is no error (a warning says why none was sent).
#[test]
fn a_goodbye_while_the_hub_is_gone_is_no_error() {
    let _one = one_daemon();
    let first = hub();
    let link = Link::shared(LO, first.addr(), "link-test").unwrap();
    let mut a = Announcer::new(Arc::clone(&link));
    a.announce(&[record("link-test-gone", LO)]).unwrap();
    link.settle(GOODBYE_WAIT).unwrap();
    drop(first);
    assert!(within(Duration::from_secs(2), || !link.up()));
    assert_eq!(link.withdraw(&mut a, GOODBYE_WAIT), Ok(()));
    assert_eq!(link.records(), 0, "forgotten for the hub's return");
}

#[test]
fn a_read_goes_on_with_bytes_or_an_empty_wait_and_ends_otherwise() {
    use std::io::{Error, ErrorKind};
    assert_eq!(read_ended(&Ok(5)), None);
    assert_eq!(read_ended(&Err(Error::from(ErrorKind::WouldBlock))), None);
    assert_eq!(read_ended(&Err(Error::from(ErrorKind::TimedOut))), None);
    assert_eq!(read_ended(&Ok(0)).as_deref(), Some("the hub closed it"));
    let reset = read_ended(&Err(Error::from(ErrorKind::ConnectionReset)));
    assert!(reset.is_some_and(|w| !w.is_empty()));
}

/// A link that can write no more ends, also when its reads see nothing.
#[test]
fn a_link_ends_with_its_reads_or_its_writes() {
    let closed = || Some("the hub closed it".to_string());
    assert_eq!(link_ended(None, true), None);
    assert_eq!(link_ended(closed(), true), closed());
    assert_eq!(link_ended(closed(), false), closed());
    let unsent = link_ended(None, false).unwrap();
    assert!(unsent.contains("could not be sent"), "{unsent}");
}

/// dstack #730: a hub that hangs (it reads nothing and closes nothing). The
/// write that finds no room ends the link, and its thread sees that though
/// nothing comes from the other side.
#[test]
fn a_link_to_a_hub_that_hangs_ends_once_a_write_fails() {
    use super::super::wire::write_frame;
    let listener = TcpListener::bind((LO, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let hangs = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let welcome = ToDevice::Welcome {
            proto: PROTO,
            version: "hangs".into(),
        };
        write_frame(&mut s, &welcome.encode().unwrap()).unwrap();
        (s, listener)
    });
    let link = Link::shared(Ipv4Addr::new(127, 0, 0, 4), addr, "link-test").unwrap();
    let held = hangs.join().unwrap();
    let mut rec = record("hangs", Ipv4Addr::new(127, 0, 0, 4));
    rec.txt = vec!["x".repeat(60_000)];
    // More than the buffers of both ends hold; the write that waits in vain
    // takes a second.
    let since = Instant::now();
    while link.up() && since.elapsed() < Duration::from_secs(20) {
        link.register(&rec, "hangs");
    }
    assert!(!link.up(), "the link goes on");
    assert_eq!(
        link.settle(Duration::ZERO),
        Err(super::super::client::Settle::NotLinked)
    );
    drop(link);
    drop(held);
}

/// A hub that welcomes and then answers nothing: a Sync is not confirmed
/// within its wait.
#[test]
fn a_sync_the_hub_never_answers_is_an_error_after_its_wait() {
    use super::super::wire::{ToDevice, write_frame};
    let listener = TcpListener::bind((LO, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let mute = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let welcome = ToDevice::Welcome {
            proto: PROTO,
            version: "mute".into(),
        };
        write_frame(&mut s, &welcome.encode().unwrap()).unwrap();
        // Hold the link, reading what comes, until the device closes it.
        let mut buf = [0u8; 256];
        while matches!(std::io::Read::read(&mut s, &mut buf), Ok(n) if n > 0) {}
    });
    let link = Link::shared(Ipv4Addr::new(127, 0, 0, 3), addr, "link-test").unwrap();
    let wait = Duration::from_millis(200);
    let since = Instant::now();
    let e = link.settle(wait).unwrap_err();
    assert_eq!(e, super::super::client::Settle::Late(200));
    assert!(since.elapsed() >= wait);
    drop(link);
    mute.join().unwrap();
}

#[test]
fn each_refusal_is_counted_and_warned_at_each_power_of_two() {
    let c = std::sync::atomic::AtomicU64::new(0);
    let warned: Vec<Option<u64>> = (0..5).map(|_| super::super::client::counted(&c)).collect();
    assert_eq!(warned, [Some(1), Some(2), None, Some(4), None]);
    assert_eq!(c.load(std::sync::atomic::Ordering::Relaxed), 5);
}

#[test]
fn a_ping_is_due_a_second_after_the_last() {
    assert!(!ping_due(PING_EVERY - Duration::from_millis(1)));
    assert!(ping_due(PING_EVERY));
    assert!(ping_due(PING_EVERY * 2));
}

#[test]
fn a_reconnect_s_failure_is_told_once_until_it_changes_or_the_link_is_back() {
    let mut t = Told::default();
    assert!(t.new_reason("no hub"));
    assert!(!t.new_reason("no hub"));
    assert!(t.new_reason("protocol 2"));
    assert!(!t.new_reason("protocol 2"));
    t.clear();
    assert!(t.new_reason("protocol 2"));
}

/// A listener on `addr`, which a hub dropped just before had: within 5 s, as
/// a program another test starts holds a copy of the old one until its exec
/// (dstack #664).
fn listen_again(addr: std::net::SocketAddr) -> TcpListener {
    let from = std::time::Instant::now();
    loop {
        match TcpListener::bind(addr) {
            Ok(l) => return l,
            Err(e) => assert!(from.elapsed() < Duration::from_secs(5), "{addr}: {e}"),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// dstack #680: a record the hub's daemon announces under another name is in
/// the hub's facts, and told to the link that holds it (its name or its
/// host) at its next ping, never to another link or to an older device.
#[test]
fn a_renamed_record_is_told_to_the_device_that_holds_it_and_to_no_other() {
    use super::super::wire::ToHub;
    use super::hub::Raw;
    use crate::announce::names::tests::changed;
    use mdns_sd::{NameEvent, RRType};
    let _one = one_daemon();
    let mdns = Mdns::shared(LO).unwrap();
    let hub = hub();
    let link = Link::shared(LO, hub.addr(), "renamed-test").unwrap();
    let mut ours = Announcer::new(Arc::clone(&link));
    let rec = record("Renamed-Ours", LO);
    ours.announce(std::slice::from_ref(&rec)).unwrap();
    // A device of 0.6.297: it would end its link at a frame it cannot read.
    let mut old = Raw::linked_as(hub.addr(), "old");
    old.send(&ToHub::Register(record("renamed-old", LO)));
    assert_eq!(old.sync(1), []);
    link.settle(GOODBYE_WAIT).unwrap();
    let full = |r: &ServiceRecord| format!("{}.{}", r.instance, r.service);
    let names = mdns.names();
    names.on(changed(&full(&rec), "x (2)", RRType::SRV));
    names.on(changed(&rec.host, "x-2.local.", RRType::A));
    names.on(changed(
        &full(&record("renamed-old", LO)),
        "y (2)",
        RRType::SRV,
    ));
    assert_eq!(hub.watch().facts().renamed.len(), 3);
    let told = || -> Vec<String> { link.names().all().into_iter().map(|r| r.now).collect() };
    assert!(within(PING_EVERY * 5, || told().len() == 2), "{:?}", told());
    let mut now = told();
    now.sort();
    assert_eq!(now, ["x (2)", "x-2.local."]);
    assert_eq!(old.sync(2), [], "never told to the older device");
    names.on(NameEvent::Forgotten {
        original: full(&rec),
    });
    names.on(NameEvent::Forgotten {
        original: rec.host.clone(),
    });
    assert!(within(PING_EVERY * 5, || told().is_empty()), "{:?}", told());
    names.on(changed(&rec.host, "x-2.local.", RRType::A));
    assert!(within(PING_EVERY * 5, || told().len() == 1));
    // The link's end: no hub announces them any more.
    old.close();
    drop(hub);
    assert!(within(Duration::from_secs(5), || told().is_empty()));
}

/// dstack #612: a link another device of the process still holds, its hub
/// gone, is no hub to move to; the same link is given once it is back.
#[test]
fn a_search_gives_no_link_while_its_hub_is_gone() {
    let _one = one_daemon();
    let first = hub();
    let at = first.addr();
    let held = Link::shared(LO, at, "link-test").unwrap();
    drop(first);
    assert!(within(Duration::from_secs(3), || !held.up()));
    let every = Duration::from_millis(20);
    let search = Search::start(LO, at, "link-test".into(), every).unwrap();
    let until = Instant::now() + 15 * every;
    while Instant::now() < until {
        assert!(search.found().is_none(), "its hub is gone");
        std::thread::sleep(every);
    }
    let _again = Hub::start(TcpListener::bind(at).unwrap()).unwrap();
    let mut found = None;
    assert!(within(Duration::from_secs(5), || {
        found = search.found();
        found.is_some()
    }));
    assert!(Arc::ptr_eq(&found.unwrap(), &held));
    assert!(search.found().is_none(), "given once");
}
