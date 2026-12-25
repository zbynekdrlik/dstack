use super::*;

use simple_dns::ResourceRecord;
use simple_dns::rdata::{A, SRV, TXT};

use crate::announce::mdns::Heard;

mod send_if;

const S: u64 = 1_000_000_000;
/// A mic's instance as its device publishes it (the shape of the field's,
/// with a synthetic name): a space in the channel, the device after `@`.
const DEVICE: &str = "mics-01";
const CHANNEL: &str = "Vox 02";
const HOST: &str = "Other-Host-1.local";
const IP: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 12);

fn inst() -> String {
    instance(DEVICE, CHANNEL)
}

/// The mic's TXT (the field record's keys and values).
const TXT_KV: &[&str] = &[
    "txtvers=2",
    "dbcp1=0x1200",
    "id=2",
    "dbcp=0x1004",
    "rate=96000",
    "en=24",
    "pcm=3 4",
    "enc=24",
    "latency_ns=1000000",
    "fpp=32,32",
    "nchan=2",
];

/// An answer to the instance query: SRV and TXT, and the host's A when
/// `with_a`.
fn answer(with_a: bool) -> Vec<u8> {
    let name = inst();
    let name = Name::new_unchecked(name.trim_end_matches('.'));
    let mut p = Packet::new_reply(0);
    p.answers.push(ResourceRecord::new(
        name.clone(),
        CLASS::IN,
        120,
        RData::SRV(SRV {
            priority: 0,
            weight: 0,
            port: 4455,
            target: Name::new_unchecked(HOST),
        }),
    ));
    let mut txt = TXT::new();
    for kv in TXT_KV {
        txt.add_string(kv).unwrap();
    }
    p.answers
        .push(ResourceRecord::new(name, CLASS::IN, 120, RData::TXT(txt)));
    if with_a {
        p.additional_records.push(host_a());
    }
    p.build_bytes_vec().unwrap()
}

fn host_a() -> ResourceRecord<'static> {
    ResourceRecord::new(
        Name::new_unchecked(HOST),
        CLASS::IN,
        120,
        RData::A(A {
            address: u32::from(IP),
        }),
    )
}

fn a_answer() -> Vec<u8> {
    let mut p = Packet::new_reply(0);
    p.answers.push(host_a());
    p.build_bytes_vec().unwrap()
}

#[test]
fn a_query_asks_srv_and_txt_of_the_instance_spaces_and_at_included() {
    let bytes = query(7, &inst()).expect("a query");
    let p = Packet::parse(&bytes).unwrap();
    assert_eq!(p.id(), 7);
    let qs: Vec<(String, QTYPE)> = p
        .questions
        .iter()
        .map(|q| (q.qname.to_string(), q.qtype))
        .collect();
    let name = inst().trim_end_matches('.').to_string();
    assert_eq!(
        qs,
        [
            (name.clone(), QTYPE::TYPE(TYPE::SRV)),
            (name, QTYPE::TYPE(TYPE::TXT))
        ]
    );
    assert!(p.questions.iter().all(|q| !q.unicast_response));
    let host_bytes = host_query(8, HOST).unwrap();
    let host = Packet::parse(&host_bytes).unwrap();
    assert_eq!(host.questions.len(), 1);
    assert_eq!(host.questions[0].qname.to_string(), HOST);
    assert_eq!(host.questions[0].qtype, QTYPE::TYPE(TYPE::A));
}

#[test]
fn a_name_dns_cannot_carry_is_not_asked() {
    let long_label = format!("{}.local", "x".repeat(64));
    assert_eq!(query(1, &long_label), None);
    let long_name = vec!["y".repeat(63); 4].join(".") + ".local";
    assert!(long_name.len() >= 255);
    assert_eq!(query(1, &long_name), None);
    assert_eq!(host_query(1, "a..local"), None);
    assert!(query(1, &format!("{}.local", "x".repeat(63))).is_some());
}

#[test]
fn an_answer_reads_as_srv_txt_and_the_host_s_address() {
    let found = read(&answer(true), &inst()).expect("a DNS answer");
    assert_eq!(found.srv, Some((4455, HOST.to_ascii_lowercase())));
    let txt = found.txt.expect("its TXT");
    assert_eq!(txt.get("latency_ns").map(String::as_str), Some("1000000"));
    assert_eq!(txt.get("fpp").map(String::as_str), Some("32,32"));
    assert_eq!(found.hosts, [(HOST.to_ascii_lowercase(), IP)]);
    // Another instance's records are not this one's.
    let other = read(&answer(true), &instance(DEVICE, "Other")).unwrap();
    assert_eq!((other.srv, other.txt), (None, None));
    assert_eq!(read(b"not dns", &inst()), None);
}

#[test]
fn a_wanted_instance_is_asked_answered_and_used_until_it_ages() {
    let mut t = Table::default();
    assert_eq!(t.lookup(DEVICE, CHANNEL, 0), None);
    let name = key(&inst());
    assert_eq!(t.due(0), [Ask::Instance(name.clone())]);
    assert_eq!(t.due(QUICK_NS[0] - 1), [], "not again within 1 s");
    assert_eq!(t.due(QUICK_NS[0]), [Ask::Instance(name.clone())]);
    assert_eq!(t.answer(&answer(true), REQUERY_NS + 1), 1);
    let a = t
        .lookup(DEVICE, CHANNEL, REQUERY_NS + 2)
        .expect("the record");
    assert_eq!(
        (
            a.latency_ns,
            a.fpp_min,
            a.fpp_max,
            a.nchan,
            a.rate,
            a.tx_channel_id,
            a.dbcp1
        ),
        (1_000_000, 32, 32, 2, 96_000, 2, 0x1200)
    );
    assert_eq!(a.control, SocketAddrV4::new(IP, 4455));
    // Fresh: nothing to ask; from half its age, asked again while used.
    let answered = REQUERY_NS + 1;
    assert_eq!(t.due(answered + MAX_AGE_NS / 2 - 1), []);
    t.lookup(DEVICE, CHANNEL, answered + MAX_AGE_NS / 2);
    assert_eq!(
        t.due(answered + MAX_AGE_NS / 2),
        [Ask::Instance(name.clone())]
    );
    // Past its age the record is not used.
    assert_eq!(t.lookup(DEVICE, CHANNEL, answered + MAX_AGE_NS), None);
}

#[test]
fn an_answer_without_the_host_s_address_asks_for_it_then_completes() {
    let mut t = Table::default();
    t.lookup(DEVICE, CHANNEL, 0);
    t.due(0);
    assert_eq!(t.answer(&answer(false), S), 0);
    assert_eq!(t.lookup(DEVICE, CHANNEL, S), None);
    assert_eq!(
        t.due(REQUERY_NS),
        [Ask::Host(key(&inst()), HOST.to_ascii_lowercase())]
    );
    assert_eq!(t.answer(&a_answer(), REQUERY_NS + 1), 1);
    assert!(t.lookup(DEVICE, CHANNEL, REQUERY_NS + 2).is_some());
}

#[test]
fn an_instance_no_lookup_wants_any_more_is_not_asked() {
    let mut t = Table::default();
    t.lookup(DEVICE, CHANNEL, 0);
    t.due(0);
    assert_eq!(t.due(MAX_AGE_NS - 1).len(), 1, "still wanted");
    assert_eq!(t.due(MAX_AGE_NS), [], "a lookup a full age ago");
}

#[test]
fn an_answer_that_is_no_channel_record_is_not_used() {
    let name = inst();
    let name = Name::new_unchecked(name.trim_end_matches('.'));
    let mut p = Packet::new_reply(0);
    p.answers.push(ResourceRecord::new(
        name.clone(),
        CLASS::IN,
        120,
        RData::SRV(SRV {
            priority: 0,
            weight: 0,
            port: 4455,
            target: Name::new_unchecked(HOST),
        }),
    ));
    let txt = TXT::new().with_string("rate=96000").unwrap();
    p.answers
        .push(ResourceRecord::new(name, CLASS::IN, 120, RData::TXT(txt)));
    p.additional_records.push(host_a());
    let mut t = Table::default();
    t.lookup(DEVICE, CHANNEL, 0);
    assert_eq!(t.answer(&p.build_bytes_vec().unwrap(), 1), 0);
    assert_eq!(t.lookup(DEVICE, CHANNEL, 2), None);
}

#[test]
fn at_most_64_instances_are_kept() {
    let mut t = Table::default();
    for i in 0..MAX_INSTANCES {
        t.lookup(DEVICE, &format!("ch {i}"), 0);
    }
    t.lookup(DEVICE, "one more", 0);
    assert_eq!(t.due(0).len(), MAX_INSTANCES);
    // A kept one is still wanted again at the bound; the others age out.
    t.lookup(DEVICE, "ch 0", MAX_AGE_NS - 1);
    assert_eq!(
        t.due(MAX_AGE_NS),
        [Ask::Instance(key(&instance(DEVICE, "ch 0")))]
    );
}

#[test]
fn an_answer_with_the_srv_only_asks_the_instance_again() {
    let name = inst();
    let name = Name::new_unchecked(name.trim_end_matches('.'));
    let mut p = Packet::new_reply(0);
    p.answers.push(ResourceRecord::new(
        name,
        CLASS::IN,
        120,
        RData::SRV(SRV {
            priority: 0,
            weight: 0,
            port: 4455,
            target: Name::new_unchecked(HOST),
        }),
    ));
    let mut t = Table::default();
    t.lookup(DEVICE, CHANNEL, 0);
    t.due(0);
    assert_eq!(t.answer(&p.build_bytes_vec().unwrap(), 1), 0);
    assert_eq!(t.due(REQUERY_NS), [Ask::Instance(key(&inst()))]);
}

#[test]
fn a_name_of_254_bytes_is_asked_and_one_of_255_is_not() {
    let labels = |n: usize| {
        let mut parts = vec!["z".repeat(63); 3];
        parts.push("z".repeat(n - 3 * 64));
        parts.join(".")
    };
    assert_eq!(labels(254).len(), 254);
    assert!(query(1, &labels(254)).is_some());
    assert_eq!(query(1, &labels(255)), None);
}

#[test]
fn the_thread_asks_a_responder_and_the_lookup_then_has_the_record() {
    let responder = UdpSocket::bind("127.0.0.1:0").unwrap();
    responder
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let to = match responder.local_addr().unwrap() {
        std::net::SocketAddr::V4(a) => a,
        other => panic!("{other}"),
    };
    let mut i = Instances::new();
    assert_eq!(i.lookup(DEVICE, CHANNEL), None);
    assert!(i.start_to(Ipv4Addr::LOCALHOST, to).unwrap());
    assert!(!i.start_to(Ipv4Addr::LOCALHOST, to).unwrap(), "once");
    let mut buf = [0u8; 1500];
    let (n, from) = responder.recv_from(&mut buf).expect("a query");
    let q = Packet::parse(&buf[..n]).unwrap();
    assert_eq!(
        q.questions[0].qname.to_string(),
        inst().trim_end_matches('.')
    );
    responder.send_to(&answer(true), from).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let found = loop {
        if let Some(a) = i.lookup(DEVICE, CHANNEL) {
            break a;
        }
        assert!(Instant::now() < deadline, "never resolved");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!((found.latency_ns, found.fpp_max), (1_000_000, 32));
}

#[test]
fn a_lookup_marks_the_resolver_asked_and_a_failed_start_is_tried_once() {
    let mut i = Instances::new();
    assert!(!i.asked());
    assert_eq!(i.lookup(DEVICE, CHANNEL), None);
    assert!(i.asked());
    assert!(!i.tried() && !i.started());
    // No multicast on an address this box does not have.
    assert!(i.start(Ipv4Addr::new(192, 0, 2, 1)).is_err());
    assert!(i.tried() && !i.started());
}

#[test]
fn a_record_read_by_the_thread_ages_on_the_resolver_s_clock() {
    let responder = UdpSocket::bind("127.0.0.1:0").unwrap();
    responder
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let to = match responder.local_addr().unwrap() {
        std::net::SocketAddr::V4(a) => a,
        other => panic!("{other}"),
    };
    let t = Arc::new(std::sync::atomic::AtomicU64::new(5 * S));
    let mut i = Instances::with_clock(Arc::clone(&t));
    i.lookup(DEVICE, CHANNEL);
    i.start_to(Ipv4Addr::LOCALHOST, to).unwrap();
    let mut buf = [0u8; 1500];
    let (_, from) = responder.recv_from(&mut buf).expect("a query");
    responder.send_to(&answer(true), from).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while i.lookup(DEVICE, CHANNEL).is_none() {
        assert!(Instant::now() < deadline, "never resolved");
        std::thread::sleep(Duration::from_millis(10));
    }
    t.store(5 * S + MAX_AGE_NS - 1, Ordering::Relaxed);
    assert!(i.lookup(DEVICE, CHANNEL).is_some(), "fresh");
    t.store(5 * S + MAX_AGE_NS + S, Ordering::Relaxed);
    assert!(i.lookup(DEVICE, CHANNEL).is_none(), "aged on the clock");
}

#[test]
fn dropping_the_resolver_stops_its_thread() {
    let i = Instances::new();
    let stop = i.stop_flag();
    assert!(!stop.load(Ordering::Relaxed));
    drop(i);
    assert!(stop.load(Ordering::Relaxed));
}

#[test]
fn an_unanswered_name_is_asked_at_1_2_4_then_every_10_s() {
    let mut t = Table::default();
    t.lookup(DEVICE, CHANNEL, 0);
    let mut asked = Vec::new();
    let mut now = 0;
    while now <= 40 * S {
        t.lookup(DEVICE, CHANNEL, now);
        if !t.due(now).is_empty() {
            asked.push(now / (S / 10));
        }
        now += S / 10;
    }
    // In tenths of a second: 0, +1 s, +2 s, +4 s, then +10 s each.
    assert_eq!(asked, [0, 10, 30, 70, 170, 270, 370]);
    assert_eq!(requery_after(1), QUICK_NS[0]);
    assert_eq!(requery_after(3), QUICK_NS[2]);
    assert_eq!(requery_after(4), REQUERY_NS);
}

#[test]
fn a_name_is_young_until_answered_or_past_its_grace() {
    let mut t = Table::default();
    assert!(!t.young(DEVICE, CHANNEL, 0), "never wanted");
    t.lookup(DEVICE, CHANNEL, S);
    assert!(t.young(DEVICE, CHANNEL, S + GRACE_NS - 1));
    assert!(!t.young(DEVICE, CHANNEL, S + GRACE_NS), "past its grace");
    t.due(S);
    assert_eq!(t.answer(&answer(true), 2 * S), 1);
    assert!(!t.young(DEVICE, CHANNEL, 2 * S), "answered");
}

#[test]
fn only_a_running_resolver_keeps_a_young_name_from_arc() {
    let t = Arc::new(std::sync::atomic::AtomicU64::new(S));
    let mut i = Instances::with_clock(Arc::clone(&t));
    assert_eq!(
        i.direct(DEVICE, CHANNEL),
        Direct::Missing,
        "not querying: nothing kept"
    );
    assert!(i.asked(), "a lookup reached it");
    let responder = UdpSocket::bind("127.0.0.1:0").unwrap();
    let to = match responder.local_addr().unwrap() {
        std::net::SocketAddr::V4(a) => a,
        other => panic!("{other}"),
    };
    i.start_to(Ipv4Addr::LOCALHOST, to).unwrap();
    assert_eq!(i.direct(DEVICE, CHANNEL), Direct::Waiting);
    t.store(S + GRACE_NS, Ordering::Relaxed);
    assert_eq!(i.direct(DEVICE, CHANNEL), Direct::Missing, "past its grace");
}

#[test]
fn direct_reads_the_record_or_its_grace_at_one_time() {
    let mut t = Table::default();
    assert_eq!(t.direct(DEVICE, CHANNEL, S), Direct::Waiting, "wanted now");
    assert_eq!(t.direct(DEVICE, CHANNEL, S + GRACE_NS), Direct::Missing);
    t.due(S + GRACE_NS);
    assert_eq!(t.answer(&answer(true), S + GRACE_NS), 1);
    let Direct::Found(a) = t.direct(DEVICE, CHANNEL, S + GRACE_NS) else {
        panic!("answered")
    };
    assert_eq!(Some(a), t.lookup(DEVICE, CHANNEL, S + GRACE_NS));
}

#[test]
fn the_thread_spaces_its_queries() {
    // A wireless mic receiver answered none of a burst of 29 queries.
    let responder = UdpSocket::bind("127.0.0.1:0").unwrap();
    responder
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let to = match responder.local_addr().unwrap() {
        std::net::SocketAddr::V4(a) => a,
        other => panic!("{other}"),
    };
    let mut i = Instances::new();
    for ch in ["a", "b", "c"] {
        i.lookup(DEVICE, ch);
    }
    i.start_to(Ipv4Addr::LOCALHOST, to).unwrap();
    let mut buf = [0u8; 1500];
    let mut at = Vec::new();
    for _ in 0..3 {
        responder.recv_from(&mut buf).expect("a query");
        at.push(Instant::now());
    }
    for w in at.windows(2) {
        assert!(
            w[1].duration_since(w[0]) >= PACE - Duration::from_millis(2),
            "{:?}",
            w[1].duration_since(w[0])
        );
    }
}

/// A device's `_netaudio-arc` record as a direct query names it.
const ARC_NAME: &str = "card._netaudio-arc._udp.local.";

/// An answer to the query of [`ARC_NAME`]: its SRV (port 4440 on
/// `card.local`), and the A records `ips` of that host plus one of another
/// host.
fn arc_answer(ips: &[Ipv4Addr]) -> Vec<u8> {
    let mut p = Packet::new_reply(0);
    p.answers.push(ResourceRecord::new(
        Name::new_unchecked(ARC_NAME.trim_end_matches('.')),
        CLASS::IN,
        120,
        RData::SRV(SRV {
            priority: 0,
            weight: 0,
            port: 4440,
            target: Name::new_unchecked("Card.local"),
        }),
    ));
    for ip in ips {
        p.additional_records.push(ResourceRecord::new(
            Name::new_unchecked("card.local"),
            CLASS::IN,
            120,
            RData::A(A {
                address: u32::from(*ip),
            }),
        ));
    }
    p.additional_records.push(ResourceRecord::new(
        Name::new_unchecked("other.local"),
        CLASS::IN,
        120,
        RData::A(A {
            address: u32::from(Ipv4Addr::new(10, 0, 0, 99)),
        }),
    ));
    p.build_bytes_vec().unwrap()
}

#[test]
fn a_device_s_record_completes_with_its_srv_and_its_host_s_addresses_no_txt() {
    let mut t = Table::default();
    assert_eq!(t.record(ARC_NAME, 0), None);
    assert_eq!(t.due(0), [Ask::Instance(key(ARC_NAME))]);
    let (a, b) = (Ipv4Addr::new(10, 0, 0, 20), Ipv4Addr::new(10, 0, 0, 5));
    assert_eq!(t.answer(&arc_answer(&[a, b, a]), S), 1);
    let want = Srv {
        port: 4440,
        ips: vec![b, a],
        txt: HashMap::new(),
    };
    assert_eq!(t.record(ARC_NAME, S), Some(want.clone()));
    assert_eq!(t.record("Card._Netaudio-Arc._udp.local", S), Some(want));
    // Asked again from half its age, used until its age.
    assert!(t.due(S + MAX_AGE_NS / 2 - 1).is_empty());
    assert_eq!(t.due(S + MAX_AGE_NS / 2), [Ask::Instance(key(ARC_NAME))]);
    assert!(t.record(ARC_NAME, S + MAX_AGE_NS - 1).is_some());
    assert_eq!(t.record(ARC_NAME, S + MAX_AGE_NS), None);
}

#[test]
fn a_device_s_record_without_its_host_s_address_asks_for_the_host() {
    let mut t = Table::default();
    t.record(ARC_NAME, 0);
    t.due(0);
    assert_eq!(t.answer(&arc_answer(&[]), S), 0);
    assert_eq!(t.record(ARC_NAME, S), None);
    // The query's wait (its first quick one) passes: the host's A is asked.
    let next = S + requery_after(1);
    assert_eq!(
        t.due(next),
        [Ask::Host(key(ARC_NAME), "card.local".to_string())]
    );
    assert_eq!(
        t.answer(&arc_answer(&[Ipv4Addr::new(10, 0, 0, 5)]), next),
        1
    );
    assert_eq!(
        t.record(ARC_NAME, next).unwrap().ips,
        [Ipv4Addr::new(10, 0, 0, 5)]
    );
}

#[test]
fn a_channel_record_still_needs_its_txt() {
    let mut t = Table::default();
    t.lookup(DEVICE, CHANNEL, 0);
    t.due(0);
    // SRV and A but no TXT: not complete, and asked again as an instance.
    let name = inst();
    let mut p = Packet::new_reply(0);
    p.answers.push(ResourceRecord::new(
        Name::new_unchecked(name.trim_end_matches('.')),
        CLASS::IN,
        120,
        RData::SRV(SRV {
            priority: 0,
            weight: 0,
            port: 4455,
            target: Name::new_unchecked(HOST),
        }),
    ));
    p.additional_records.push(host_a());
    assert_eq!(t.answer(&p.build_bytes_vec().unwrap(), S), 0);
    assert_eq!(t.lookup(DEVICE, CHANNEL, S), None);
    assert_eq!(t.due(S + requery_after(1)), [Ask::Instance(key(&name))]);
}

#[test]
fn the_resolver_asks_a_device_s_record_by_its_name() {
    let responder = UdpSocket::bind("127.0.0.1:0").unwrap();
    responder
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let to = match responder.local_addr().unwrap() {
        std::net::SocketAddr::V4(a) => a,
        other => panic!("{other}"),
    };
    let mut i = Instances::new();
    assert_eq!(i.record("card", "_netaudio-arc._udp.local."), None);
    assert!(i.asked());
    i.start_to(Ipv4Addr::LOCALHOST, to).unwrap();
    let mut buf = [0u8; 1500];
    let (n, from) = responder.recv_from(&mut buf).expect("a query");
    let q = Packet::parse(&buf[..n]).unwrap();
    assert_eq!(
        q.questions[0].qname.to_string(),
        ARC_NAME.trim_end_matches('.')
    );
    responder
        .send_to(&arc_answer(&[Ipv4Addr::LOCALHOST]), from)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let found = loop {
        if let Some(r) = i.record("card", "_netaudio-arc._udp.local.") {
            break r;
        }
        assert!(Instant::now() < deadline, "never resolved");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(found.port, 4440);
}

/// A goodbye (dstack #141, the network listing): a forgotten record is
/// gone at once, not used until its age.
#[test]
fn a_forgotten_record_is_gone_at_once() {
    let mut t = Table::default();
    t.record(ARC_NAME, 0);
    t.answer(&arc_answer(&[Ipv4Addr::new(10, 0, 0, 5)]), S);
    assert!(t.record(ARC_NAME, S).is_some());
    t.forget("CARD._netaudio-arc._udp.local");
    assert_eq!(t.record(ARC_NAME, S), None);
    // The resolver's own: a datagram heard elsewhere completes it, and the
    // forget drops it.
    let i = Instances::new();
    assert_eq!(i.record("card", "_netaudio-arc._udp.local."), None);
    i.answer(&arc_answer(&[Ipv4Addr::new(10, 0, 0, 5)]));
    assert!(i.record("card", "_netaudio-arc._udp.local.").is_some());
    i.forget("card", "_netaudio-arc._udp.local.");
    assert_eq!(i.record("card", "_netaudio-arc._udp.local."), None);
}

/// The records of an answer to [`ARC_NAME`]: SRV (4440 on `card.local`),
/// the TXT `model=X1` when `txt`, and an A of that host for each of `ips`.
fn arc_records(ips: &[Ipv4Addr], txt: bool) -> Vec<ResourceRecord<'static>> {
    let name = Name::new_unchecked(ARC_NAME.trim_end_matches('.'));
    let mut out = vec![ResourceRecord::new(
        name.clone(),
        CLASS::IN,
        120,
        RData::SRV(SRV {
            priority: 0,
            weight: 0,
            port: 4440,
            target: Name::new_unchecked("card.local"),
        }),
    )];
    if txt {
        let mut t = TXT::new();
        t.add_string("model=X1").unwrap();
        out.push(ResourceRecord::new(name, CLASS::IN, 120, RData::TXT(t)));
    }
    for ip in ips {
        out.push(ResourceRecord::new(
            Name::new_unchecked("card.local"),
            CLASS::IN,
            120,
            RData::A(A {
                address: u32::from(*ip),
            }),
        ));
    }
    out
}

/// [`arc_answer`] with the record's TXT (`model=X1`) too.
fn arc_answer_txt(ips: &[Ipv4Addr]) -> Vec<u8> {
    let mut p = Packet::new_reply(0);
    p.answers = arc_records(ips, true);
    p.build_bytes_vec().unwrap()
}

/// dstack #141 (v0.6.58, dcontroller saw devices removed and added again):
/// another host's query carries known answers in its answer section; a
/// query is no answer and changes nothing.
#[test]
fn a_query_s_known_answers_are_no_answer() {
    let mut t = Table::default();
    t.record(ARC_NAME, 0);
    // A query with the record as its known answer.
    let mut q = Packet::new_query(1);
    q.questions.push(Question::new(
        Name::new_unchecked(ARC_NAME.trim_end_matches('.')),
        QTYPE::TYPE(TYPE::SRV),
        QCLASS::CLASS(CLASS::IN),
        false,
    ));
    q.answers = arc_records(&[Ipv4Addr::new(10, 0, 0, 5)], true);
    let bytes = q.build_bytes_vec().unwrap();
    assert!(
        !Packet::parse(&bytes)
            .unwrap()
            .has_flags(simple_dns::PacketFlag::RESPONSE)
    );
    assert_eq!(read(&bytes, ARC_NAME), None);
    assert_eq!(t.answer(&bytes, S), 0);
    assert_eq!(t.record(ARC_NAME, S), None);
}

/// dstack #141 (v0.6.58): an answer with SRV and A but no TXT keeps the
/// TXT the record had (a device's id, its model), and an address seen
/// within the record's age stays among its addresses: a device's listing
/// never flips with what one datagram happened to carry.
#[test]
fn a_partial_answer_keeps_the_record_s_txt_and_recent_addresses() {
    let mut t = Table::default();
    t.record(ARC_NAME, 0);
    let (low, lan) = (Ipv4Addr::new(10, 0, 0, 5), Ipv4Addr::new(10, 0, 9, 230));
    assert_eq!(t.answer(&arc_answer_txt(&[low]), S), 1);
    assert_eq!(t.answer(&arc_answer(&[lan]), 2 * S), 1);
    let r = t.record(ARC_NAME, 2 * S).unwrap();
    assert_eq!(r.txt.get("model").map(String::as_str), Some("X1"));
    assert_eq!(r.ips, [low, lan]);
    // An address not seen for the record's age is dropped.
    let late = S + MAX_AGE_NS;
    assert_eq!(t.answer(&arc_answer(&[lan]), late), 1);
    assert_eq!(t.record(ARC_NAME, late).unwrap().ips, [lan]);
}

/// dstack #141 (v0.6.58): a refresh whose answer lacks the target's A asks
/// for that A; before, it asked the instance again and again until the
/// record aged out and the device was listed as gone.
#[test]
fn a_refresh_without_the_host_s_address_asks_for_the_address() {
    let mut t = Table::default();
    t.record(ARC_NAME, 0);
    t.due(0);
    assert_eq!(t.answer(&arc_answer(&[Ipv4Addr::new(10, 0, 0, 5)]), S), 1);
    let refresh = S + MAX_AGE_NS / 2;
    assert_eq!(t.due(refresh), [Ask::Instance(key(ARC_NAME))]);
    // The refresh's answer: SRV only.
    assert_eq!(t.answer(&arc_answer(&[]), refresh), 0);
    let next = refresh + REQUERY_NS;
    assert_eq!(
        t.due(next),
        [Ask::Host(key(ARC_NAME), "card.local".to_string())]
    );
}

/// dstack #527: each answer the thread receives also goes to the reader
/// set with `start_heard`, with its source, after the table took it.
#[test]
fn the_thread_hands_each_answer_and_its_source_to_its_reader() {
    let responder = UdpSocket::bind("127.0.0.1:0").unwrap();
    responder
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let to = match responder.local_addr().unwrap() {
        std::net::SocketAddr::V4(a) => a,
        other => panic!("{other}"),
    };
    type Log = Vec<(Vec<u8>, SocketAddrV4, bool)>;
    let heard: Arc<Mutex<Log>> = Arc::default();
    let mut i = Instances::new();
    let log = Arc::clone(&heard);
    let table = Arc::clone(&i.table);
    let reader: HeardFn = Arc::new(move |bytes, from| {
        // The table has the record already when the reader is called.
        let had = lock(&table).entries.values().any(|e| e.srv.is_some());
        log.lock().unwrap().push((bytes.to_vec(), from, had));
    });
    assert_eq!(i.record("card", "_netaudio-arc._udp.local."), None);
    assert!(i.start_heard(Ipv4Addr::LOCALHOST, to, reader).unwrap());
    let mut buf = [0u8; 1500];
    let (_, from) = responder.recv_from(&mut buf).expect("a query");
    let answer = arc_answer(&[Ipv4Addr::LOCALHOST]);
    responder.send_to(&answer, from).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while heard.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "never handed on");
        std::thread::sleep(Duration::from_millis(10));
    }
    let got = heard.lock().unwrap().clone();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, answer);
    assert_eq!(got[0].1, to, "its source");
    assert!(got[0].2, "after the table took it");
    assert!(i.record("card", "_netaudio-arc._udp.local.").is_some());
}

/// [`answer`] with every record's TTL 0: the source's goodbye.
fn goodbye() -> Vec<u8> {
    let bytes = answer(true);
    let mut p = Packet::parse(&bytes).unwrap();
    for rr in p.answers.iter_mut().chain(&mut p.additional_records) {
        rr.ttl = 0;
    }
    p.build_bytes_vec().unwrap()
}

/// The FOH card of 20.12.2026 (dstack #637): it multicasts its answers, so
/// none reaches the query's own port; the daemon's socket hears them.
#[test]
fn an_answer_heard_on_the_group_resolves_a_wanted_name_asked_or_not() {
    let responder = UdpSocket::bind("127.0.0.1:0").unwrap();
    let to = match responder.local_addr().unwrap() {
        std::net::SocketAddr::V4(a) => a,
        other => panic!("{other}"),
    };
    let taps = Arc::new(crate::announce::mdns::Taps::default());
    let mut i = Instances::new();
    assert_eq!(i.lookup(DEVICE, CHANNEL), None);
    i.start_tapped(Ipv4Addr::LOCALHOST, to, Some(taps.listen(Heard::Answers)))
        .unwrap();
    // The responder never answers the query; the announcement comes late.
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(i.lookup(DEVICE, CHANNEL), None);
    taps.feed(&answer(true), "10.0.0.12:5353".parse().unwrap());
    let deadline = Instant::now() + Duration::from_secs(5);
    while i.lookup(DEVICE, CHANNEL).is_none() {
        assert!(Instant::now() < deadline, "never resolved");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn queries_to_the_group_listen_on_the_address_s_running_daemon() {
    let _one = crate::announce::mdns::tests::ONE_DAEMON
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let mdns = crate::announce::mdns::Mdns::shared(Ipv4Addr::LOCALHOST).unwrap();
    let before = mdns.listeners();
    let mut plain = Instances::new();
    plain.start(Ipv4Addr::LOCALHOST).unwrap();
    assert_eq!(mdns.listeners(), before + 1);
    // Discovery hands its own group datagrams on: no second listener.
    let mut heard = Instances::new();
    heard
        .start_heard(Ipv4Addr::LOCALHOST, MDNS, Arc::new(|_, _| {}))
        .unwrap();
    assert_eq!(mdns.listeners(), before + 1);
}

#[test]
fn a_goodbye_is_no_answer() {
    assert_eq!(read(&goodbye(), &inst()), Some(Found::default()));
    let mut t = Table::default();
    t.lookup(DEVICE, CHANNEL, 0);
    assert_eq!(t.answer(&goodbye(), 1), 0);
    assert_eq!(t.lookup(DEVICE, CHANNEL, 2), None);
    // Nor does it take an answered record away.
    assert_eq!(t.answer(&answer(true), 3), 1);
    t.answer(&goodbye(), 4);
    assert!(t.lookup(DEVICE, CHANNEL, 5).is_some());
}

#[test]
fn other_hosts_addresses_never_push_out_the_one_an_answer_waits_for() {
    let mut t = Table::default();
    t.lookup(DEVICE, CHANNEL, 0);
    t.answer(&a_answer(), 1);
    assert_eq!(t.answer(&answer(false), 2), 1, "its address came before");
    let mut t = Table::default();
    t.lookup(DEVICE, CHANNEL, 0);
    assert_eq!(t.answer(&answer(false), 1), 0);
    let mut p = Packet::new_reply(0);
    p.answers.push(host_a());
    for n in 0..MAX_HOSTS as u32 {
        p.answers.push(ResourceRecord::new(
            Name::new_unchecked("another.local"),
            CLASS::IN,
            120,
            RData::A(A { address: n }),
        ));
    }
    assert_eq!(t.answer(&p.build_bytes_vec().unwrap(), 2), 1);
}

#[test]
fn a_name_wanted_again_after_a_pause_is_asked_at_once_and_quickly() {
    let mut t = Table::default();
    let mut asked = Vec::new();
    let mut now = 0;
    // Wanted for 9 s, not for 3 s, then again: a rename tried twice.
    while now <= 20 * S {
        if !(9 * S..12 * S).contains(&now) {
            t.lookup(DEVICE, CHANNEL, now);
        }
        if !t.due(now).is_empty() {
            asked.push(now / (S / 10));
        }
        now += S / 10;
    }
    assert_eq!(asked, [0, 10, 30, 70, 120, 130, 150, 190]);
    // Its grace is not begun again: a source that never answers goes
    // straight to ARC.
    assert!(!t.young(DEVICE, CHANNEL, 12 * S));
}

#[test]
fn a_pause_shorter_than_the_limit_or_a_fresh_record_asks_nothing_new() {
    let mut t = Table::default();
    t.lookup(DEVICE, CHANNEL, 0);
    t.due(0);
    t.lookup(DEVICE, CHANNEL, PAUSE_NS - 1);
    t.due(PAUSE_NS - 1);
    t.lookup(DEVICE, CHANNEL, PAUSE_NS);
    assert_eq!(t.due(PAUSE_NS), [], "the second query just went out");
    t.answer(&answer(true), PAUSE_NS);
    t.lookup(DEVICE, CHANNEL, 20 * S);
    assert_eq!(t.due(20 * S), [], "its record is fresh");
}

#[test]
fn a_full_table_drops_a_name_no_lookup_wants_for_a_new_one() {
    let mut t = Table::with_max(2);
    t.lookup(DEVICE, "old", 0);
    t.lookup(DEVICE, "kept", 1);
    t.lookup(DEVICE, "new", MAX_AGE_NS - 1);
    assert_eq!(t.due(1).len(), 2, "none has aged: the new one waits");
    t.lookup(DEVICE, "new", MAX_AGE_NS);
    let names: Vec<_> = t.entries.keys().cloned().collect();
    assert_eq!(
        names,
        [
            key(&instance(DEVICE, "kept")),
            key(&instance(DEVICE, "new"))
        ]
    );
}

/// An address heard before the device moved, on the group (dstack #637),
/// is not dated anew by a later answer that carries the device's address.
#[test]
fn an_answer_s_own_address_replaces_one_heard_before_it() {
    let (old, new) = (Ipv4Addr::new(10, 0, 0, 5), Ipv4Addr::new(10, 0, 0, 9));
    let a_only = |ip: Ipv4Addr| {
        let mut p = Packet::new_reply(0);
        p.answers.push(ResourceRecord::new(
            Name::new_unchecked("card.local"),
            CLASS::IN,
            120,
            RData::A(A {
                address: u32::from(ip),
            }),
        ));
        p.build_bytes_vec().unwrap()
    };
    let mut t = Table::default();
    t.record(ARC_NAME, 0);
    assert_eq!(t.answer(&a_only(old), 1), 0);
    assert_eq!(t.answer(&arc_answer(&[new]), S), 1);
    assert_eq!(t.record(ARC_NAME, S).unwrap().ips, [new]);
}

/// A device's plain record is read every 30 s by a reader of our own: a
/// source that never answers is asked no more often for it.
#[test]
fn a_plain_record_wanted_again_after_a_pause_keeps_its_wait() {
    let mut t = Table::default();
    let mut asked = Vec::new();
    for now in 0..=30 {
        if now % 5 == 0 {
            t.record(ARC_NAME, now * S);
        }
        if !t.due(now * S).is_empty() {
            asked.push(now);
        }
    }
    assert_eq!(asked, [0, 1, 3, 7, 17, 27]);
}

/// dstack #612: a hub that came up after the source's SRV passes no address
/// query for its host, so the instance is asked again now and then.
#[test]
fn a_host_s_address_that_never_comes_has_its_instance_asked_every_fourth_time() {
    let mut t = Table::default();
    t.record(ARC_NAME, 0);
    t.due(0);
    t.answer(&arc_answer(&[]), S);
    let mut now = S;
    let mut asked = Vec::new();
    for _ in 0..7 {
        now += REQUERY_NS;
        t.record(ARC_NAME, now);
        asked.extend(t.due(now));
    }
    let kinds: String = asked
        .iter()
        .map(|a| match a {
            Ask::Host(..) => 'h',
            Ask::Instance(_) => 'i',
        })
        .collect();
    assert_eq!(kinds, "hhihhhi");
}
