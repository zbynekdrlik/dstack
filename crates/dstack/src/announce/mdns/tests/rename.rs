// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #680: a record's name changed by the daemon (RFC 6762 section 9):
//! never by the device's own goodbye, and no longer than the clash lasts.

use super::*;
use crate::announce::ServiceRecord;

/// A record `TX 1@<device>` of a service type of this process and `test`,
/// its data told apart by `txt` and `port`.
fn record(test: &str, port: u16, txt: &str) -> ServiceRecord {
    let pid = std::process::id();
    ServiceRecord {
        service: Box::leak(format!("_{test}{pid:08x}._udp.local.").into_boxed_str()),
        instance: format!("TX 1@Mdns-{test}-{pid}"),
        host: format!("mdns-{test}-{pid}.local."),
        ip: Ipv4Addr::LOCALHOST,
        port,
        txt: vec![txt.to_string()],
    }
}

/// `rec`'s full name, and the one the daemon changes it to.
fn names(rec: &ServiceRecord) -> (String, String) {
    (
        format!("{}.{}", rec.instance, rec.service),
        format!("{} (2).{}", rec.instance, rec.service),
    )
}

/// The announcements of `rec`'s own and of its changed name within `wait`.
fn heard(wire: &UdpSocket, rec: &ServiceRecord, wait: Duration) -> (usize, usize) {
    let (own, changed) = names(rec);
    let me = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5353));
    let n = announcements_each(wire, &[&own, &changed], me, wait);
    (n[0], n[1])
}

/// Another responder's answer that holds `rec`'s name with other data: an
/// SRV record, TTL 120 s.
fn held_by_another(rec: &ServiceRecord) -> Vec<u8> {
    fn label(out: &mut Vec<u8>, l: &str) {
        out.push(u8::try_from(l.len()).unwrap());
        out.extend_from_slice(l.as_bytes());
    }
    let mut out = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0];
    label(&mut out, &rec.instance);
    for l in rec.service.trim_end_matches('.').split('.') {
        label(&mut out, l);
    }
    out.push(0);
    // SRV, IN with the cache-flush bit, TTL 120.
    out.extend_from_slice(&[0, 33, 0x80, 1, 0, 0, 0, 120]);
    let mut data = vec![0, 0, 0, 0];
    data.extend_from_slice(&9999u16.to_be_bytes());
    label(&mut data, "another");
    label(&mut data, "local");
    data.push(0);
    out.extend_from_slice(&u16::try_from(data.len()).unwrap().to_be_bytes());
    out.extend_from_slice(&data);
    out
}

/// resolume-snv, 24.12.2026: SongPlayer's device came back 118 ms after
/// its goodbye with a changed setting. The daemon repeats a goodbye after
/// 120 ms, heard it itself, took it for another holder of the name and
/// announced the device as `songplayer-snv (2)` until `dmdns` was
/// restarted.
#[test]
fn a_name_back_within_its_goodbye_s_repeat_keeps_its_name() {
    let _one = ONE_DAEMON.lock().unwrap_or_else(PoisonError::into_inner);
    let ip = Ipv4Addr::LOCALHOST;
    let mdns = Mdns::shared(ip).unwrap();
    let wire = group_listener(ip);
    let before = record("d680a", 4455, "latency=1");
    let mut a = Announcer::new(mdns.daemon().clone());
    a.announce(std::slice::from_ref(&before)).unwrap();
    assert_eq!(heard(&wire, &before, Duration::from_secs(4)), (2, 0));
    mdns.withdraw(&mut a, GOODBYE_WAIT).unwrap();
    let after = record("d680a", 4456, "latency=3");
    a.announce(std::slice::from_ref(&after)).unwrap();
    let (own, changed) = heard(&wire, &after, Duration::from_secs(5));
    assert_eq!(changed, 0, "the device's own goodbye takes no name");
    assert_eq!(own, 2, "announced again under its own name");
    mdns.withdraw(&mut a, GOODBYE_WAIT).unwrap();
}

/// Announces `rec` and has `other` answer that it holds the name while the
/// daemon still probes it (750 ms at least). A machine that stood longer in
/// between sent the answer after the name was won, which is another case
/// (GitHub's Linux, 26.12.2026): announced anew then.
fn announce_a_held_name(
    mdns: &Mdns,
    a: &mut Announcer<impl crate::announce::Registry>,
    rec: &ServiceRecord,
    other: &UdpSocket,
    wire: &UdpSocket,
) {
    let group = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);
    for _ in 0..5 {
        let start = Instant::now();
        a.announce(std::slice::from_ref(rec)).unwrap();
        mdns.settle(GOODBYE_WAIT).unwrap();
        other.send_to(&held_by_another(rec), group).unwrap();
        if start.elapsed() < Duration::from_millis(500) {
            return;
        }
        mdns.withdraw(a, GOODBYE_WAIT).unwrap();
        // What this try put on the wire is not the next one's.
        heard(wire, rec, Duration::from_millis(300));
    }
    panic!("the machine stood over 500 ms in each of five tries");
}

/// A name another responder really holds is changed, and only as long as
/// the registration lives: once the other is gone, the next registration
/// has the configured name again.
#[test]
fn a_changed_name_ends_with_its_registration() {
    let _one = ONE_DAEMON.lock().unwrap_or_else(PoisonError::into_inner);
    let ip = Ipv4Addr::LOCALHOST;
    let mdns = Mdns::shared(ip).unwrap();
    let wire = group_listener(ip);
    let rec = record("d680b", 4455, "id=1");
    let other = UdpSocket::bind((ip, 0)).unwrap();
    let mut a = Announcer::new(mdns.daemon().clone());
    announce_a_held_name(&mdns, &mut a, &rec, &other, &wire);
    let (own, changed) = heard(&wire, &rec, Duration::from_secs(5));
    assert_eq!((own, changed), (0, 2), "the name is the other's");
    let (full, now) = names(&rec);
    let told = mdns.names().all();
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!((&told[0].record, &told[0].now), (&full, &now));
    let from = other.local_addr().unwrap().to_string();
    assert!(told[0].by.starts_with(&from), "{told:?}");
    mdns.withdraw(&mut a, GOODBYE_WAIT).unwrap();
    assert_eq!(mdns.names().all(), [], "told only as long as it lasts");
    a.announce(std::slice::from_ref(&rec)).unwrap();
    assert_eq!(
        heard(&wire, &rec, Duration::from_secs(5)),
        (2, 0),
        "nobody else holds it any more"
    );
    mdns.withdraw(&mut a, GOODBYE_WAIT).unwrap();
}

/// The first announcement of `rec`'s own name, as it came.
fn first_announcement(wire: &UdpSocket, rec: &ServiceRecord) -> Vec<u8> {
    let (full, _) = names(rec);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut buf = [0u8; 9000];
    while Instant::now() < deadline {
        match wire.recv_from(&mut buf) {
            Ok((n, _))
                if crate::subscribe::instance::read(&buf[..n], &full)
                    .is_some_and(|f| f.srv.is_some()) =>
            {
                return buf[..n].to_vec();
            }
            Ok(_) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(2)),
        }
    }
    panic!("never announced");
}

/// The daemon hears its own announcement too. One read while the same name
/// is probed with new data (a setting changed right after it) is no other
/// holder of the name.
#[test]
fn the_daemon_s_own_last_announcement_takes_no_name() {
    let _one = ONE_DAEMON.lock().unwrap_or_else(PoisonError::into_inner);
    let ip = Ipv4Addr::LOCALHOST;
    let mdns = Mdns::shared(ip).unwrap();
    let wire = group_listener(ip);
    let group = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);
    let before = record("d680c", 4455, "latency=1");
    let mut a = Announcer::new(mdns.daemon().clone());
    a.announce(std::slice::from_ref(&before)).unwrap();
    let own = first_announcement(&wire, &before);
    let after = record("d680c", 4456, "latency=3");
    a.announce(std::slice::from_ref(&after)).unwrap();
    mdns.settle(GOODBYE_WAIT).unwrap();
    // The same bytes again, as the loop would read them late.
    let echo = UdpSocket::bind((ip, 0)).unwrap();
    echo.send_to(&own, group).unwrap();
    let (own, changed) = heard(&wire, &after, Duration::from_secs(5));
    assert_eq!(changed, 0, "{:?}", mdns.names().all());
    assert!(own >= 1, "announced under its own name");
    mdns.withdraw(&mut a, GOODBYE_WAIT).unwrap();
}

/// A record withdrawn while it is probed is probed no more: another
/// holder's answer after that changes no name.
#[test]
fn a_record_withdrawn_while_probed_is_no_longer_renamed() {
    let _one = ONE_DAEMON.lock().unwrap_or_else(PoisonError::into_inner);
    let ip = Ipv4Addr::LOCALHOST;
    let mdns = Mdns::shared(ip).unwrap();
    let wire = group_listener(ip);
    let group = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);
    let rec = record("d680d", 4455, "id=1");
    let mut a = Announcer::new(mdns.daemon().clone());
    a.announce(std::slice::from_ref(&rec)).unwrap();
    mdns.withdraw(&mut a, GOODBYE_WAIT).unwrap();
    let other = UdpSocket::bind((ip, 0)).unwrap();
    other.send_to(&held_by_another(&rec), group).unwrap();
    assert_eq!(heard(&wire, &rec, Duration::from_secs(1)), (0, 0));
    assert_eq!(mdns.names().all(), [], "nobody announces it");
    a.announce(std::slice::from_ref(&rec)).unwrap();
    assert_eq!(heard(&wire, &rec, Duration::from_secs(5)), (2, 0));
    mdns.withdraw(&mut a, GOODBYE_WAIT).unwrap();
}

/// A record announced before is asked for again after its withdrawal: the
/// name may be another's by then.
#[test]
fn a_record_announced_again_is_probed_again() {
    let _one = ONE_DAEMON.lock().unwrap_or_else(PoisonError::into_inner);
    let ip = Ipv4Addr::LOCALHOST;
    let mdns = Mdns::shared(ip).unwrap();
    let wire = group_listener(ip);
    let rec = record("d680e", 4455, "id=1");
    let mut a = Announcer::new(mdns.daemon().clone());
    a.announce(std::slice::from_ref(&rec)).unwrap();
    assert_eq!(heard(&wire, &rec, Duration::from_secs(4)), (2, 0));
    mdns.withdraw(&mut a, GOODBYE_WAIT).unwrap();
    let other = UdpSocket::bind((ip, 0)).unwrap();
    announce_a_held_name(&mdns, &mut a, &rec, &other, &wire);
    assert_eq!(
        heard(&wire, &rec, Duration::from_secs(5)),
        (0, 2),
        "the name is the other's"
    );
    mdns.withdraw(&mut a, GOODBYE_WAIT).unwrap();
}

/// Another responder's answer that holds `host` at another address.
fn host_held_by_another(host: &str) -> Vec<u8> {
    let mut out = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0];
    for l in host.trim_end_matches('.').split('.') {
        out.push(u8::try_from(l.len()).unwrap());
        out.extend_from_slice(l.as_bytes());
    }
    // The root, then A, IN with the cache-flush bit, TTL 120, 4 bytes.
    out.extend_from_slice(&[0, 0, 1, 0x80, 1, 0, 0, 0, 120, 0, 4, 127, 0, 0, 9]);
    out
}

/// `mdns-…-1` clashes and is announced as `mdns-…-2`, which is another
/// device's own name on the same daemon. Its withdrawal leaves the other's
/// host announced: it is not asked for again, so nobody can take it.
#[test]
fn a_renamed_record_s_withdrawal_leaves_the_device_named_so_alone() {
    let _one = ONE_DAEMON.lock().unwrap_or_else(PoisonError::into_inner);
    let ip = Ipv4Addr::LOCALHOST;
    let mdns = Mdns::shared(ip).unwrap();
    let wire = group_listener(ip);
    let group = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);
    let host = |n: u32| format!("mdns-d680f-{}x-{n}.local.", std::process::id());
    let mut neighbour = record("d680f", 4455, "id=1");
    neighbour.host = host(2);
    let mut rec = record("d680g", 4456, "id=1");
    rec.host = host(1);
    let mut b = Announcer::new(mdns.daemon().clone());
    b.announce(std::slice::from_ref(&neighbour)).unwrap();
    assert_eq!(heard(&wire, &neighbour, Duration::from_secs(4)), (2, 0));
    let mut a = Announcer::new(mdns.daemon().clone());
    a.announce(std::slice::from_ref(&rec)).unwrap();
    mdns.settle(GOODBYE_WAIT).unwrap();
    let other = UdpSocket::bind((ip, 0)).unwrap();
    other
        .send_to(&host_held_by_another(&host(1)), group)
        .unwrap();
    assert!(heard(&wire, &rec, Duration::from_secs(5)).0 >= 1);
    let told = mdns.names().all();
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!((&told[0].record, &told[0].now), (&host(1), &host(2)));
    mdns.withdraw(&mut a, GOODBYE_WAIT).unwrap();
    assert_eq!(mdns.names().all(), []);
    // The neighbour again, its data unchanged but for the port: its host is
    // still its own and announced, so no answer renames it.
    neighbour.port = 4457;
    b.announce(std::slice::from_ref(&neighbour)).unwrap();
    mdns.settle(GOODBYE_WAIT).unwrap();
    other
        .send_to(&host_held_by_another(&host(2)), group)
        .unwrap();
    assert!(heard(&wire, &neighbour, Duration::from_secs(4)).0 >= 1);
    assert_eq!(mdns.names().all(), [], "the neighbour keeps its host");
    mdns.withdraw(&mut b, GOODBYE_WAIT).unwrap();
}

/// The other order: the device whose own name it is withdraws, and the one
/// announced under it keeps that name (its own is still another's), told as
/// long as it lasts and no longer.
#[test]
fn a_device_s_withdrawal_leaves_the_one_renamed_to_its_name_alone() {
    let _one = ONE_DAEMON.lock().unwrap_or_else(PoisonError::into_inner);
    let ip = Ipv4Addr::LOCALHOST;
    let mdns = Mdns::shared(ip).unwrap();
    let wire = group_listener(ip);
    let group = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);
    let host = |n: u32| format!("mdns-d680h-{}x-{n}.local.", std::process::id());
    let mut neighbour = record("d680h", 4455, "id=1");
    neighbour.host = host(2);
    let mut rec = record("d680i", 4456, "id=1");
    rec.host = host(1);
    let mut b = Announcer::new(mdns.daemon().clone());
    b.announce(std::slice::from_ref(&neighbour)).unwrap();
    let mut a = Announcer::new(mdns.daemon().clone());
    a.announce(std::slice::from_ref(&rec)).unwrap();
    mdns.settle(GOODBYE_WAIT).unwrap();
    let other = UdpSocket::bind((ip, 0)).unwrap();
    other
        .send_to(&host_held_by_another(&host(1)), group)
        .unwrap();
    assert!(heard(&wire, &rec, Duration::from_secs(5)).0 >= 1);
    assert_eq!(mdns.names().all().len(), 1);
    mdns.withdraw(&mut b, GOODBYE_WAIT).unwrap();
    // Announced again with other data: still at the host it was changed to.
    rec.port = 4458;
    a.announce(std::slice::from_ref(&rec)).unwrap();
    let (full, _) = names(&rec);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut at = None;
    let mut buf = [0u8; 9000];
    while at.is_none() && Instant::now() < deadline {
        match wire.recv_from(&mut buf) {
            Ok((n, _)) => {
                at = crate::subscribe::instance::read(&buf[..n], &full)
                    .and_then(|f| f.srv)
                    .filter(|(port, _)| *port == 4458)
                    .map(|(_, host)| host);
            }
            Err(_) => std::thread::sleep(Duration::from_millis(2)),
        }
    }
    assert_eq!(at.as_deref(), Some(host(2).trim_end_matches('.')));
    assert_eq!(mdns.names().all().len(), 1, "still told");
    mdns.withdraw(&mut a, GOODBYE_WAIT).unwrap();
    assert_eq!(mdns.names().all(), [], "and no longer");
}

/// A renamed record withdrawn while the device whose own name that is is
/// still probed: a clash of that device then is that device's alone.
#[test]
fn a_withdrawn_record_is_not_renamed_with_the_device_named_so() {
    let _one = ONE_DAEMON.lock().unwrap_or_else(PoisonError::into_inner);
    let ip = Ipv4Addr::LOCALHOST;
    let mdns = Mdns::shared(ip).unwrap();
    let group = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);
    let host = |n: u32| format!("mdns-d680j-{}x-{n}.local.", std::process::id());
    let mut rec = record("d680j", 4456, "id=1");
    rec.host = host(1);
    let mut neighbour = record("d680k", 4455, "id=1");
    neighbour.host = host(2);
    let mut a = Announcer::new(mdns.daemon().clone());
    a.announce(std::slice::from_ref(&rec)).unwrap();
    mdns.settle(GOODBYE_WAIT).unwrap();
    let other = UdpSocket::bind((ip, 0)).unwrap();
    let clash = |n: u32| {
        let changed = || mdns.names().all().iter().any(|r| r.record == host(n));
        let deadline = Instant::now() + Duration::from_secs(5);
        other
            .send_to(&host_held_by_another(&host(n)), group)
            .unwrap();
        while !changed() {
            assert!(Instant::now() < deadline, "{n} never renamed");
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    clash(1);
    let mut b = Announcer::new(mdns.daemon().clone());
    b.announce(std::slice::from_ref(&neighbour)).unwrap();
    mdns.withdraw(&mut a, GOODBYE_WAIT).unwrap();
    clash(2);
    let told: Vec<String> = mdns.names().all().into_iter().map(|r| r.record).collect();
    assert_eq!(told, [host(2)], "the withdrawn one is nobody's");
    mdns.withdraw(&mut b, GOODBYE_WAIT).unwrap();
    assert_eq!(mdns.names().all(), []);
}

/// The daemon's answer to another's probe, heard back while the name is
/// probed with new data, takes no name either: it skips the rate limit,
/// whose list tells the daemon's own packets.
#[test]
fn the_daemon_s_own_answer_to_a_probe_takes_no_name() {
    let _one = ONE_DAEMON.lock().unwrap_or_else(PoisonError::into_inner);
    let ip = Ipv4Addr::LOCALHOST;
    let mdns = Mdns::shared(ip).unwrap();
    let wire = group_listener(ip);
    socket2::SockRef::from(&wire)
        .set_multicast_if_v4(&ip)
        .unwrap();
    let group = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);
    let before = record("d680l", 4455, "latency=1");
    let mut a = Announcer::new(mdns.daemon().clone());
    a.announce(std::slice::from_ref(&before)).unwrap();
    assert_eq!(heard(&wire, &before, Duration::from_secs(4)), (2, 0));
    // A probe: the question (ANY) and the proposed SRV as an authority.
    let held = held_by_another(&before);
    let name_end = 12 + held[12..].iter().position(|b| *b == 0).unwrap() + 1;
    let mut probe = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0];
    probe.extend_from_slice(&held[12..name_end]);
    probe.extend_from_slice(&[0, 255, 0, 1]);
    probe.extend_from_slice(&held[12..]);
    wire.send_to(&probe, group).unwrap();
    let own = first_announcement(&wire, &before);
    let after = record("d680l", 4456, "latency=3");
    a.announce(std::slice::from_ref(&after)).unwrap();
    mdns.settle(GOODBYE_WAIT).unwrap();
    let echo = UdpSocket::bind((ip, 0)).unwrap();
    echo.send_to(&own, group).unwrap();
    let (_, changed) = heard(&wire, &after, Duration::from_secs(3));
    assert_eq!(changed, 0, "{:?}", mdns.names().all());
    mdns.withdraw(&mut a, GOODBYE_WAIT).unwrap();
}

/// How many goodbyes (TTL 0) of `host`'s address and of `full`'s SRV `wire`
/// reads within `wait`.
fn goodbyes(wire: &UdpSocket, host: &str, full: &str, wait: Duration) -> (usize, usize) {
    use simple_dns::{Packet, rdata::RData};
    let same = |a: String, b: &str| a.eq_ignore_ascii_case(b.trim_end_matches('.'));
    let deadline = Instant::now() + wait;
    let (mut address, mut srv) = (0, 0);
    let mut buf = [0u8; 9000];
    while Instant::now() < deadline {
        let Ok((n, _)) = wire.recv_from(&mut buf) else {
            std::thread::sleep(Duration::from_millis(2));
            continue;
        };
        let Ok(p) = Packet::parse(&buf[..n]) else {
            continue;
        };
        for a in p.answers.iter().filter(|a| a.ttl == 0) {
            match a.rdata {
                RData::A(_) if same(a.name.to_string(), host) => address += 1,
                RData::SRV(_) if same(a.name.to_string(), full) => srv += 1,
                _ => {}
            }
        }
    }
    (address, srv)
}

/// A channel taken away from a running device: its record's goodbye leaves
/// the device's address, which its other records name; the last record's
/// goodbye takes it. Each goodbye goes out twice.
#[test]
fn a_record_s_goodbye_leaves_the_address_its_device_still_uses() {
    let _one = ONE_DAEMON.lock().unwrap_or_else(PoisonError::into_inner);
    let ip = Ipv4Addr::LOCALHOST;
    let mdns = Mdns::shared(ip).unwrap();
    let wire = group_listener(ip);
    let first = record("d680m", 4455, "id=1");
    let mut second = first.clone();
    second.instance = format!("TX 2@{}", first.instance);
    let mut a = Announcer::new(mdns.daemon().clone());
    a.announce(&[first.clone(), second.clone()]).unwrap();
    assert_eq!(heard(&wire, &second, Duration::from_secs(4)), (2, 0));
    let wait = Duration::from_millis(700);
    a.announce(std::slice::from_ref(&first)).unwrap();
    let (gone, _) = names(&second);
    assert_eq!(goodbyes(&wire, &first.host, &gone, wait), (0, 2));
    mdns.withdraw(&mut a, GOODBYE_WAIT).unwrap();
    let (last, _) = names(&first);
    assert_eq!(goodbyes(&wire, &first.host, &last, wait), (2, 2));
}

/// The daemon's own end withdraws what is still registered, the shared
/// address with the last record.
#[test]
fn the_daemon_s_end_withdraws_the_address_with_the_last_record() {
    let _one = ONE_DAEMON.lock().unwrap_or_else(PoisonError::into_inner);
    let ip = Ipv4Addr::LOCALHOST;
    let mdns = Mdns::shared(ip).unwrap();
    let wire = group_listener(ip);
    let first = record("d680n", 4455, "id=1");
    let mut second = first.clone();
    second.instance = format!("TX 2@{}", first.instance);
    for rec in [&first, &second] {
        mdns.daemon().register(rec.info().unwrap()).unwrap();
    }
    assert_eq!(heard(&wire, &second, Duration::from_secs(4)), (2, 0));
    mdns.daemon().shutdown().unwrap();
    let (full, _) = names(&first);
    let wait = Duration::from_millis(700);
    assert_eq!(goodbyes(&wire, &first.host, &full, wait), (1, 1));
}
