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
    let group = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);
    let mut a = Announcer::new(mdns.daemon().clone());
    a.announce(std::slice::from_ref(&rec)).unwrap();
    mdns.settle(GOODBYE_WAIT).unwrap();
    // The name is being probed (750 ms at least).
    other.send_to(&held_by_another(&rec), group).unwrap();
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
