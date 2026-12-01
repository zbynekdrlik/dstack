//! dstack #527: each device's own answers, and the same-name warning.

use super::*;

use crate::announce::responder;
use crate::announce::{ARC_SERVICE, CMC_SERVICE, ServiceRecord};
use crate::subscribe::directory::DBC_SERVICE;
use crate::subscribe::instance::query;

const S: u64 = 1_000_000_000;
/// Two made-up hosts' addresses (TEST-NET-1).
const IP_A: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 10);
const IP_B: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 20);
const ID_A: [u8; 8] = [0, 0x1d, 0xc1, 0, 0, 0, 0, 0xa];
const ID_B: [u8; 8] = [0, 0x1d, 0xc1, 0, 0, 0, 0, 0xb];

fn hex(id: [u8; 8]) -> String {
    id.iter().map(|b| format!("{b:02x}")).collect()
}

/// A device's three records as its responder publishes them: `instance` on
/// `host` at `ip`, CMC on `cmc` with the id `id`.
fn device(instance: &str, host: &str, ip: Ipv4Addr, cmc: u16, id: [u8; 8]) -> Vec<ServiceRecord> {
    let rec = |service, port, txt: Vec<String>| ServiceRecord {
        service,
        instance: instance.to_string(),
        host: host.to_string(),
        ip,
        port,
        txt,
    };
    vec![
        rec(ARC_SERVICE, 4440, vec!["model=X1".to_string()]),
        rec(DBC_SERVICE, 4455, Vec::new()),
        rec(CMC_SERVICE, cmc, vec![format!("id={}", hex(id))]),
    ]
}

fn a() -> Vec<ServiceRecord> {
    device("Stage", "stage-a.local.", IP_A, 8800, ID_A)
}

fn b() -> Vec<ServiceRecord> {
    device("Stage", "stage-b.local.", IP_B, 8800, ID_B)
}

/// The device's answer to a sweep (every record, PTR first).
fn swept(recs: &[ServiceRecord]) -> Vec<Vec<u8>> {
    responder::answers(&super::super::sweep_query(1), recs)
}

/// The device's answer to a direct query of one record.
fn asked(recs: &[ServiceRecord], service: &str) -> Vec<u8> {
    let name = format!("{}.{service}", recs[0].instance);
    let q = query(1, &name).expect("a query");
    responder::answers(&q, recs).remove(0)
}

fn feed(t: &mut Answers, datagrams: &[Vec<u8>], from: Ipv4Addr, now: u64) {
    for d in datagrams {
        t.take(d, from, now);
    }
}

fn wall(ns: u64) -> SystemTime {
    wall_at(SystemTime::UNIX_EPOCH, ns)
}

/// Both devices answer every sweep, 30 s apart, from `from` to `until`.
fn both_sweep(t: &mut Answers, from: u64, until: u64) {
    let mut at = from;
    while at <= until {
        feed(t, &swept(&a()), IP_A, at);
        feed(t, &swept(&b()), IP_B, at + S);
        at += 30 * S;
    }
}

#[test]
fn an_mdns_conflict_s_rename_is_the_name_and_any_other_name_is_itself() {
    assert_eq!(device_name("Stage (2)"), "Stage");
    assert_eq!(device_name("Stage (12)"), "Stage");
    assert_eq!(device_name("Stage"), "Stage");
    assert_eq!(device_name("Stage ()"), "Stage ()");
    assert_eq!(device_name("Stage (2a)"), "Stage (2a)");
    assert_eq!(device_name("Stage (2"), "Stage (2");
    assert_eq!(device_name(" (2)"), " (2)");
    assert_eq!(device_name("Stage(2)"), "Stage(2)");
}

#[test]
fn a_sweep_s_answer_says_each_record_its_id_and_its_host_s_address() {
    let d = swept(&a());
    assert_eq!(d.len(), 1, "one datagram");
    let s = said(&d[0]);
    let srvs: Vec<_> = s.records.iter().filter(|r| r.2.is_some()).collect();
    assert_eq!(srvs.len(), 3, "{s:?}");
    assert!(s.records.contains(&(
        Service::Cmc,
        "Stage".to_string(),
        Some((8800, "stage-a.local".to_string()))
    )));
    assert_eq!(s.ids, [("Stage".to_string(), ID_A)]);
    assert_eq!(s.hosts, [("stage-a.local".to_string(), IP_A)]);
    assert!(s.gone.is_empty());
    // A query is no answer: its answers are another host's known ones.
    assert_eq!(said(&super::super::sweep_query(1)), Said::default());
    assert_eq!(said(b"not dns"), Said::default());
}

#[test]
fn a_device_s_answer_carries_its_source_records_id_and_times() {
    let mut t = Answers::default();
    feed(&mut t, &swept(&a()), IP_A, 2 * S);
    feed(&mut t, &swept(&a()), IP_A, 5 * S);
    let got = t.answers(6 * S, wall);
    assert_eq!(
        got,
        [Answer {
            name: "Stage".to_string(),
            instance: "Stage".to_string(),
            sources: vec![IP_A],
            arc: Some(SocketAddrV4::new(IP_A, 4440)),
            dbc: Some(SocketAddrV4::new(IP_A, 4455)),
            cmc: Some(SocketAddrV4::new(IP_A, 8800)),
            device_id: Some(ID_A),
            first_seen: wall(2 * S),
            last_seen: wall(5 * S),
        }]
    );
    assert_eq!(
        wall_at(SystemTime::UNIX_EPOCH, 3),
        SystemTime::UNIX_EPOCH + Duration::from_nanos(3)
    );
}

/// The ticket's first cause: records of two devices of one name, each
/// heard alone and in turns, mix in the list (ARC of one, id of the
/// other); here each stays with its own source.
#[test]
fn mixed_records_from_two_devices_stay_apart_and_name_both() {
    let mut t = Answers::default();
    let mut list = super::super::Devices::default();
    // Each device's record alone, as the records' queries' answers come:
    // A's ARC, B's CMC, B's ARC, A's CMC, twice.
    let order = [
        (a(), IP_A, 0),
        (b(), IP_B, 2),
        (b(), IP_B, 0),
        (a(), IP_A, 2),
    ];
    let mut at = 0;
    for _ in 0..2 {
        for (recs, ip, i) in &order {
            let rec = &recs[*i];
            t.take(&asked(recs, rec.service), *ip, at);
            let txt = rec.txt.iter().filter_map(|kv| kv.split_once('='));
            let srv = crate::subscribe::instance::Srv {
                port: rec.port,
                ips: vec![*ip],
                txt: txt.map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            };
            list.set(Service::of(rec.service).unwrap(), "Stage", Some(&srv));
            at += 20 * S;
        }
    }
    // The list has one entry, mixed: B's ARC with A's CMC and id.
    let listed = list.list();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].arc, SocketAddrV4::new(IP_B, 4440));
    assert_eq!(listed[0].cmc, Some(SocketAddrV4::new(IP_A, 8800)));
    assert_eq!(listed[0].device_id, Some(ID_A));
    // The answers have two, each whole.
    let got = t.answers(at, wall);
    assert_eq!(got.len(), 2, "{got:?}");
    for (answer, ip, id) in [(&got[0], IP_A, ID_A), (&got[1], IP_B, ID_B)] {
        assert_eq!(answer.sources, [ip]);
        assert_eq!(answer.arc, Some(SocketAddrV4::new(ip, 4440)));
        assert_eq!(answer.cmc, Some(SocketAddrV4::new(ip, 8800)));
        assert_eq!(answer.device_id, Some(id));
    }
    let same = t.same_names(at, wall);
    assert_eq!(same.len(), 1);
    assert_eq!(same[0].name, "Stage");
    let ids: Vec<_> = same[0].answers.iter().map(|a| a.device_id).collect();
    assert_eq!(ids, [Some(ID_A), Some(ID_B)]);
}

#[test]
fn two_devices_are_named_only_once_they_answered_side_by_side() {
    let mut t = Answers::default();
    feed(&mut t, &swept(&a()), IP_A, 0);
    feed(&mut t, &swept(&b()), IP_B, S);
    assert!(t.same_names(S, wall).is_empty(), "just met");
    // Both again, side by side 1 ns under 30 s: not yet.
    feed(&mut t, &swept(&a()), IP_A, 31 * S);
    feed(&mut t, &swept(&b()), IP_B, 31 * S - 1);
    assert!(
        t.same_names(31 * S, wall).is_empty(),
        "under 30 s side by side"
    );
    // B heard 30 s after its first answer, A already past it: named.
    feed(&mut t, &swept(&b()), IP_B, 31 * S);
    let same = t.same_names(31 * S, wall);
    assert_eq!(same.len(), 1, "{same:?}");
    assert_eq!(same[0].answers.len(), 2);
}

/// The ticket's rename: B lost the name in mDNS (`Stage (2)`) while its
/// ARC still says `Stage`.
#[test]
fn an_mdns_conflict_s_rename_is_named_with_the_name_it_lost() {
    let renamed = device("Stage (2)", "stage-2.local.", IP_B, 8800, ID_B);
    let mut t = Answers::default();
    let mut at = 0;
    while at <= 90 * S {
        feed(&mut t, &swept(&a()), IP_A, at);
        feed(&mut t, &swept(&renamed), IP_B, at + S);
        at += 30 * S;
    }
    let same = t.same_names(at, wall);
    assert_eq!(same.len(), 1, "{same:?}");
    let names: Vec<_> = same[0]
        .answers
        .iter()
        .map(|a| (a.name.as_str(), a.instance.as_str()))
        .collect();
    assert_eq!(names, [("Stage", "Stage"), ("Stage", "Stage (2)")]);
    // Its goodbye under the renamed instance drops it.
    let bye = response_gone("Stage (2)._netaudio-arc._udp.local");
    let cmc_bye = response_gone("Stage (2)._netaudio-cmc._udp.local");
    let dbc_bye = response_gone("Stage (2)._netaudio-dbc._udp.local");
    for d in [bye, cmc_bye, dbc_bye] {
        t.take(&d, IP_B, at);
    }
    assert_eq!(t.answers(at, wall).len(), 1);
    assert!(t.same_names(at, wall).is_empty());
}

/// A PTR goodbye of `instance`.
fn response_gone(instance: &'static str) -> Vec<u8> {
    use simple_dns::rdata::PTR;
    use simple_dns::{CLASS, Name, ResourceRecord};
    let ty = instance.split_once('.').expect("a type").1;
    let mut p = Packet::new_reply(0);
    p.answers.push(ResourceRecord::new(
        Name::new_unchecked(ty),
        CLASS::IN,
        0,
        RData::PTR(PTR(Name::new_unchecked(instance))),
    ));
    p.build_bytes_vec().unwrap()
}

#[test]
fn a_stale_answer_is_forgotten_and_names_nothing() {
    let mut t = Answers::default();
    both_sweep(&mut t, 0, 90 * S);
    assert_eq!(t.same_names(91 * S, wall).len(), 1);
    // B stops answering after 91 s; A goes on.
    let mut at = 120 * S;
    while at <= 400 * S {
        feed(&mut t, &swept(&a()), IP_A, at);
        at += 30 * S;
    }
    let b_last = 91 * S;
    // Just under its age: still named.
    assert_eq!(t.same_names(b_last + MAX_AGE_NS - 1, wall).len(), 1);
    // At its age: forgotten.
    assert!(t.same_names(b_last + MAX_AGE_NS, wall).is_empty());
    let left = t.answers(b_last + MAX_AGE_NS, wall);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].sources, [IP_A]);
}

/// A goodbye from one source drops that source's records only.
#[test]
fn a_goodbye_drops_only_its_source_s_records() {
    let mut t = Answers::default();
    both_sweep(&mut t, 0, 60 * S);
    for ty in ["_netaudio-arc", "_netaudio-dbc"] {
        let name = format!("Stage.{ty}._udp.local");
        t.take(
            &response_gone(Box::leak(name.into_boxed_str())),
            IP_B,
            62 * S,
        );
    }
    // B's CMC still stands: one record left of B.
    assert_eq!(t.answers(62 * S, wall).len(), 2);
    t.take(
        &response_gone("Stage._netaudio-cmc._udp.local"),
        IP_B,
        62 * S,
    );
    let left = t.answers(62 * S, wall);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].device_id, Some(ID_A));
    // A goodbye of a name never heard changes nothing.
    t.take(
        &response_gone("Other._netaudio-arc._udp.local"),
        IP_B,
        62 * S,
    );
    assert_eq!(t.answers(62 * S, wall).len(), 1);
}

/// No warning 1: one device with several addresses answers from each.
#[test]
fn one_device_with_several_addresses_is_one_answer_and_no_warning() {
    let mut t = Answers::default();
    let mut at = 0;
    while at <= 300 * S {
        feed(&mut t, &swept(&a()), IP_A, at);
        // The same device's records (its id, its host) from its second
        // address, the host's A naming that one.
        let second = device("Stage", "stage-a.local.", IP_B, 8800, ID_A);
        feed(&mut t, &swept(&second), IP_B, at + S);
        at += 30 * S;
    }
    let got = t.answers(at, wall);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].sources, [IP_A, IP_B]);
    assert_eq!(got[0].device_id, Some(ID_A));
    assert!(t.same_names(at, wall).is_empty());
}

/// No warning 2: a dstack device moves to a new address, so its id (which
/// carries the address, `cmc::device_id`) changes too; the old one stays
/// fresh for 120 s after its last answer.
#[test]
fn an_address_change_gives_no_warning_while_the_old_answer_ages() {
    let old = device(
        "Stage",
        "stage.local.",
        IP_A,
        8800,
        crate::cmc::device_id(IP_A, 0),
    );
    let new = device(
        "Stage",
        "stage.local.",
        IP_B,
        8800,
        crate::cmc::device_id(IP_B, 0),
    );
    let mut t = Answers::default();
    let mut at = 0;
    while at <= 120 * S {
        feed(&mut t, &swept(&old), IP_A, at);
        at += 30 * S;
    }
    // It moved at 121 s: the old address's last answer then, the new
    // one's first half a second later.
    let moved = at - 29 * S;
    feed(&mut t, &swept(&old), IP_A, moved);
    let mut now = moved;
    while now <= moved + 300 * S {
        feed(&mut t, &swept(&new), IP_B, now + S / 2);
        assert!(t.same_names(now + S / 2, wall).is_empty(), "at {now}");
        now += 30 * S;
    }
    // Two answers while the old one is fresh, never a warning.
    let mut u = Answers::default();
    feed(&mut u, &swept(&old), IP_A, 0);
    feed(&mut u, &swept(&new), IP_B, S);
    assert_eq!(u.answers(2 * S, wall).len(), 2);
    assert!(u.same_names(100 * S, wall).is_empty());
}

/// No warning 3: several devices in one process: one source, one datagram
/// carrying two devices' records (names and processes differ).
#[test]
fn several_devices_in_one_process_give_no_warning() {
    let mut recs = device(
        "Stage",
        "pc.local.",
        IP_A,
        8800,
        crate::cmc::device_id(IP_A, 0),
    );
    recs.extend(device(
        "Booth",
        "pc.local.",
        IP_A,
        8801,
        crate::cmc::device_id(IP_A, 1),
    ));
    let mut t = Answers::default();
    let mut at = 0;
    while at <= 300 * S {
        feed(&mut t, &swept(&recs), IP_A, at);
        at += 30 * S;
    }
    let got = t.answers(at, wall);
    let names: Vec<_> = got
        .iter()
        .map(|a| (a.name.as_str(), a.cmc.map(|c| c.port())))
        .collect();
    assert_eq!(names, [("Booth", Some(8801)), ("Stage", Some(8800))]);
    assert!(t.same_names(at, wall).is_empty());
}

/// An answer without a device id (its CMC not heard from that source yet)
/// is its own answer and never a warning.
#[test]
fn an_answer_without_an_id_is_never_a_warning() {
    let mut t = Answers::default();
    let mut at = 0;
    while at <= 300 * S {
        feed(&mut t, &swept(&a()), IP_A, at);
        t.take(&asked(&b(), ARC_SERVICE), IP_B, at + S);
        at += 30 * S;
    }
    let got = t.answers(at, wall);
    assert_eq!(got.len(), 2);
    assert_eq!(got[1].device_id, None);
    assert_eq!(got[1].arc, Some(SocketAddrV4::new(IP_B, 4440)));
    assert_eq!(got[1].cmc, None);
    assert!(t.same_names(at, wall).is_empty());
}

/// An SRV first, its host's address in a later datagram (a host query's
/// answer): the address comes with it; one of another host is not taken.
#[test]
fn a_host_s_address_answered_later_completes_the_record() {
    let mut t = Answers::default();
    let full = asked(&a(), ARC_SERVICE);
    let mut p = Packet::parse(&full).unwrap();
    p.additional_records.clear();
    let srv_only = p.build_bytes_vec().unwrap();
    t.take(&srv_only, IP_A, 0);
    assert_eq!(t.answers(S, wall)[0].arc, None);
    let a_only = |host: &'static str| {
        use simple_dns::rdata::A;
        use simple_dns::{CLASS, Name, ResourceRecord};
        let mut p = Packet::new_reply(0);
        p.answers.push(ResourceRecord::new(
            Name::new_unchecked(host),
            CLASS::IN,
            120,
            RData::A(A {
                address: u32::from(IP_A),
            }),
        ));
        p.build_bytes_vec().unwrap()
    };
    t.take(&a_only("other.local"), IP_A, 2 * S);
    let got = t.answers(3 * S, wall);
    assert_eq!(got[0].arc, None);
    assert_eq!(
        got[0].last_seen,
        wall(0),
        "another host's address is not its answer"
    );
    t.take(&a_only("stage-a.local"), IP_A, 4 * S);
    let got = t.answers(5 * S, wall);
    assert_eq!(got[0].arc, Some(SocketAddrV4::new(IP_A, 4440)));
    assert_eq!(got[0].last_seen, wall(4 * S));
    // The same address again is kept once, the latest few only.
    for i in 0..20u8 {
        let mut p = Packet::new_reply(0);
        p.answers.push(simple_dns::ResourceRecord::new(
            simple_dns::Name::new_unchecked("stage-a.local"),
            simple_dns::CLASS::IN,
            120,
            RData::A(simple_dns::rdata::A {
                address: u32::from(Ipv4Addr::new(192, 0, 2, 100 + i)),
            }),
        ));
        t.take(&p.build_bytes_vec().unwrap(), IP_A, 6 * S);
    }
    let kept = &t.seen[&key(IP_A, "Stage")].hosts;
    assert_eq!(kept.len(), MAX_HOSTS);
    assert_eq!(
        kept.last().map(|h| h.1),
        Some(Ipv4Addr::new(192, 0, 2, 119))
    );
    // The ARC record's lowest address is the one kept.
    assert_eq!(
        t.answers(7 * S, wall)[0].arc,
        Some(SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 112), 4440))
    );
}

#[test]
fn the_records_are_bounded() {
    let mut t = Answers::default();
    for i in 0..=MAX_ANSWERS {
        let name = format!("Dev{i}");
        let recs = device(&name, "h.local.", IP_A, 8800, ID_A);
        t.take(&asked(&recs, ARC_SERVICE), IP_A, 0);
    }
    assert_eq!(t.seen.len(), MAX_ANSWERS);
    // A known one still updates.
    let recs = device("Dev0", "h.local.", IP_A, 8800, ID_A);
    t.take(&asked(&recs, CMC_SERVICE), IP_A, S);
    assert!(t.seen[&key(IP_A, "Dev0")].ids.contains_key(&ID_A));
}

/// The name case aside: `STAGE` and `Stage` are one name.
#[test]
fn a_name_is_one_whatever_its_case() {
    let upper = device("STAGE", "stage-b.local.", IP_B, 8800, ID_B);
    let mut t = Answers::default();
    let mut at = 0;
    while at <= 90 * S {
        feed(&mut t, &swept(&a()), IP_A, at);
        feed(&mut t, &swept(&upper), IP_B, at + S);
        at += 30 * S;
    }
    assert_eq!(t.same_names(at, wall).len(), 1);
}

#[test]
fn the_watch_counts_the_names_and_says_how_the_count_moved() {
    let mut t = Answers::default();
    assert_eq!(t.watch(0, 0), (0, None));
    both_sweep(&mut t, 0, 90 * S);
    assert_eq!(t.watch(0, 91 * S), (1, Some(true)));
    assert_eq!(t.watch(1, 91 * S), (1, None));
    assert_eq!(t.watch(2, 91 * S), (1, Some(false)));
}

/// Two processes on one PC with the same name: one source, one instance,
/// two ids in turn. Two answers, named.
#[test]
fn two_devices_of_one_name_on_one_host_are_two_answers_and_named() {
    let one = device("Stage", "pc.local.", IP_A, 8800, ID_A);
    let two = device("Stage", "pc.local.", IP_A, 8801, ID_B);
    let mut t = Answers::default();
    let mut at = 0;
    while at <= 90 * S {
        feed(&mut t, &swept(&one), IP_A, at);
        feed(&mut t, &swept(&two), IP_A, at + S);
        at += 30 * S;
    }
    let got = t.answers(at, wall);
    let ids: Vec<_> = got
        .iter()
        .map(|a| (a.device_id, a.sources.clone()))
        .collect();
    assert_eq!(ids, [(Some(ID_A), vec![IP_A]), (Some(ID_B), vec![IP_A])]);
    // Each id's own times: A's last at 90 s, B's at 91 s.
    assert_eq!(got[0].last_seen, wall(90 * S));
    assert_eq!(got[1].last_seen, wall(91 * S));
    assert_eq!(got[1].first_seen, wall(S));
    let same = t.same_names(at, wall);
    assert_eq!(same.len(), 1, "{same:?}");
    assert_eq!(same[0].answers.len(), 2);
}

/// One host with `Stage` and `Stage (2)`: two records, never one mixed.
#[test]
fn a_name_and_its_rename_from_one_host_stay_apart() {
    let one = device("Stage", "pc.local.", IP_A, 8800, ID_A);
    let two = device("Stage (2)", "pc.local.", IP_A, 8801, ID_B);
    let mut t = Answers::default();
    let mut at = 0;
    while at <= 90 * S {
        feed(&mut t, &swept(&one), IP_A, at);
        feed(&mut t, &swept(&two), IP_A, at + S);
        at += 30 * S;
    }
    let got = t.answers(at, wall);
    let seen: Vec<_> = got
        .iter()
        .map(|a| (a.instance.as_str(), a.cmc.map(|c| c.port()), a.device_id))
        .collect();
    assert_eq!(
        seen,
        [
            ("Stage", Some(8800), Some(ID_A)),
            ("Stage (2)", Some(8801), Some(ID_B))
        ]
    );
    assert_eq!(t.same_names(at, wall).len(), 1);
}

/// A device that restarts on its address under another id: no warning, and
/// the old id leaves once it is old.
#[test]
fn a_new_id_from_one_source_is_no_warning_and_the_old_one_ages_out() {
    let old = device("Stage", "pc.local.", IP_A, 8800, ID_A);
    let new = device("Stage", "pc.local.", IP_A, 8800, ID_B);
    let mut t = Answers::default();
    for at in [0, 30, 60] {
        feed(&mut t, &swept(&old), IP_A, at * S);
    }
    let mut at = 61 * S;
    while at <= 151 * S {
        feed(&mut t, &swept(&new), IP_A, at);
        assert!(t.same_names(at, wall).is_empty(), "at {at}");
        at += 30 * S;
    }
    assert_eq!(t.answers(60 * S + MAX_AGE_NS - 1, wall).len(), 2);
    feed(&mut t, &swept(&new), IP_A, 60 * S + MAX_AGE_NS);
    let got = t.answers(60 * S + MAX_AGE_NS, wall);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].device_id, Some(ID_B));
    // One id left: the record's own times again (first heard at 0).
    assert_eq!(got[0].first_seen, wall(0));
}

#[test]
fn a_record_keeps_its_latest_ids_only() {
    let mut t = Answers::default();
    for i in 0..=MAX_IDS as u8 {
        let recs = device("Stage", "pc.local.", IP_A, 8800, [0, 0, 0, 0, 0, 0, 0, i]);
        t.take(&asked(&recs, CMC_SERVICE), IP_A, u64::from(i) * S);
    }
    let ids = &t.seen[&key(IP_A, "Stage")].ids;
    assert_eq!(ids.len(), MAX_IDS);
    assert!(!ids.contains_key(&[0; 8]), "the oldest left");
    assert!(ids.contains_key(&[0, 0, 0, 0, 0, 0, 0, MAX_IDS as u8]));
}

/// A record with one id keeps its own times: an id heard once, its ARC
/// later, is last seen at the ARC.
#[test]
fn one_id_s_answer_is_last_seen_at_its_latest_record() {
    let mut t = Answers::default();
    t.take(&asked(&a(), CMC_SERVICE), IP_A, 0);
    t.take(&asked(&a(), ARC_SERVICE), IP_A, 50 * S);
    let got = t.answers(51 * S, wall);
    assert_eq!(got[0].last_seen, wall(50 * S));
    assert_eq!(got[0].device_id, Some(ID_A));
}

/// The old address's A withdrawn (TTL 0) is no address of the record, and
/// no sign of life.
#[test]
fn a_withdrawn_address_is_dropped_and_is_not_heard() {
    let mut t = Answers::default();
    feed(&mut t, &swept(&a()), IP_A, 0);
    use simple_dns::rdata::A;
    use simple_dns::{CLASS, Name, ResourceRecord};
    let mut p = Packet::new_reply(0);
    p.answers.push(ResourceRecord::new(
        Name::new_unchecked("stage-a.local"),
        CLASS::IN,
        0,
        RData::A(A {
            address: u32::from(IP_A),
        }),
    ));
    let bye = p.build_bytes_vec().unwrap();
    assert_eq!(said(&bye).hosts_gone, [("stage-a.local".to_string(), IP_A)]);
    assert!(said(&bye).hosts.is_empty());
    t.take(&bye, IP_A, 10 * S);
    let got = t.answers(11 * S, wall);
    assert_eq!(got[0].arc, None, "its only address withdrawn");
    assert_eq!(got[0].last_seen, wall(0));
}

/// A CMC goodbye while the ARC stays: the id goes, no warning from it.
#[test]
fn a_cmc_goodbye_drops_the_id_and_its_warning() {
    let mut t = Answers::default();
    both_sweep(&mut t, 0, 90 * S);
    assert_eq!(t.same_names(91 * S, wall).len(), 1);
    t.take(
        &response_gone("Stage._netaudio-cmc._udp.local"),
        IP_B,
        92 * S,
    );
    let got = t.answers(92 * S, wall);
    assert_eq!(got.len(), 2);
    assert_eq!(got[1].device_id, None);
    assert_eq!(got[1].arc, Some(SocketAddrV4::new(IP_B, 4440)));
    assert!(t.same_names(92 * S, wall).is_empty());
}

/// The answer's instance is the ARC record's, even when another record of
/// the name came first in another case.
#[test]
fn the_instance_is_the_arc_record_s() {
    let lower = device("stage", "stage-a.local.", IP_A, 8800, ID_A);
    let mut t = Answers::default();
    t.take(&asked(&lower, CMC_SERVICE), IP_A, 0);
    assert_eq!(t.answers(S, wall)[0].instance, "stage");
    t.take(&asked(&a(), ARC_SERVICE), IP_A, S);
    // A later CMC record in the other case does not take it back.
    t.take(&asked(&lower, CMC_SERVICE), IP_A, 2 * S);
    let got = t.answers(3 * S, wall);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].instance, "Stage");
    assert_eq!(got[0].name, "Stage");
}
