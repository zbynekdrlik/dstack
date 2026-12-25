// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The hub's query relay (dstack #612): what it sends, its rate, the ids
//! it gives; a hub on loopback relaying raw links' queries to a fake
//! responder; a linked process whose lookups go through it with no socket
//! of their own.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, UdpSocket};
use std::time::{Duration, Instant};

use simple_dns::rdata::{A, RData};
use simple_dns::{CLASS, Name, Packet, QCLASS, QTYPE, Question, ResourceRecord, TYPE};

use super::super::client::Link;
use super::super::hub::Hub;
use super::super::relay::*;
use super::super::wire::{ToDevice, ToHub};
use super::hub::{Raw, one_daemon, within};
use crate::announce::{ARC_SERVICE, ServiceRecord};
use crate::discover::{Discovery, sweep_query};
use crate::subscribe::instance::port::Port;
use crate::subscribe::instance::{Instances, MDNS, host_query, query};

const LO: Ipv4Addr = Ipv4Addr::LOCALHOST;
const FAKE: &str = "relay-fake._netaudio-arc._udp.local.";

/// A query of `questions` (name, type, QU bit).
fn asking(questions: &[(&str, TYPE, bool)]) -> Vec<u8> {
    let mut p = Packet::new_query(0x4612);
    for (name, ty, qu) in questions {
        p.questions.push(Question::new(
            Name::new_unchecked(name),
            QTYPE::TYPE(*ty),
            QCLASS::CLASS(CLASS::IN),
            *qu,
        ));
    }
    p.build_bytes_vec().unwrap()
}

fn asked(name: &str, ty: TYPE) -> Asked {
    (name.to_string(), u16::from(ty))
}

#[test]
fn the_stack_s_own_queries_pass_the_check() {
    assert_eq!(
        check_query(&query(7, FAKE).unwrap()),
        Ok(vec![
            asked("relay-fake._netaudio-arc._udp.local", TYPE::SRV),
            asked("relay-fake._netaudio-arc._udp.local", TYPE::TXT),
        ])
    );
    let chan = query(8, "TX 1@Dev-A._netaudio-chan._udp.local.").unwrap();
    assert_eq!(
        check_query(&chan).map(|a| a.len()),
        Ok(2),
        "names compare lower case"
    );
    assert_eq!(
        check_query(&host_query(9, "Dev-A.local.").unwrap()),
        Ok(vec![asked("dev-a.local", TYPE::A)])
    );
    assert_eq!(
        check_query(&sweep_query(3)),
        Ok(vec![
            asked("_netaudio-arc._udp.local", TYPE::PTR),
            asked("_netaudio-dbc._udp.local", TYPE::PTR),
            asked("_netaudio-cmc._udp.local", TYPE::PTR),
        ])
    );
    let chan_ptr = asking(&[("_netaudio-chan._udp.local", TYPE::PTR, false)]);
    assert!(check_query(&chan_ptr).is_ok());
}

#[test]
fn a_question_the_stack_never_asks_is_refused() {
    for (name, ty, qu) in [
        // NDI's and any other program's mDNS: the bypass the rule closes.
        ("_ndi._tcp.local", TYPE::PTR, false),
        ("x._ndi._tcp.local", TYPE::SRV, false),
        ("x._ndi._tcp.local", TYPE::TXT, false),
        // A service type is no instance, an instance no PTR.
        ("_netaudio-arc._udp.local", TYPE::SRV, false),
        (FAKE, TYPE::PTR, false),
        // A only under .local, never of a service name.
        ("dev.lan", TYPE::A, false),
        ("local", TYPE::A, false),
        ("_netaudio-arc._udp.local", TYPE::A, false),
        // Other types, and the QU bit (the stack asks legacy unicast).
        ("dev.local", TYPE::AAAA, false),
        (FAKE, TYPE::NSEC, false),
        (FAKE, TYPE::SRV, true),
        ("dev.local", TYPE::A, true),
    ] {
        assert_eq!(
            check_query(&asking(&[(name, ty, qu)])),
            Err(Refusal::Question),
            "{name} {ty:?} qu {qu}"
        );
    }
    // One question out of the set refuses the whole query.
    let mixed = asking(&[
        (FAKE, TYPE::SRV, false),
        ("_ndi._tcp.local", TYPE::PTR, false),
    ]);
    assert_eq!(check_query(&mixed), Err(Refusal::Question));
    // Another class, and a question for any type.
    for (name, qtype, qclass) in [
        ("dev.local", QTYPE::TYPE(TYPE::A), QCLASS::CLASS(CLASS::CH)),
        ("dev.local", QTYPE::TYPE(TYPE::A), QCLASS::ANY),
        (
            FAKE.trim_end_matches('.'),
            QTYPE::ANY,
            QCLASS::CLASS(CLASS::IN),
        ),
    ] {
        let mut p = Packet::new_query(1);
        p.questions.push(Question::new(
            Name::new_unchecked(name),
            qtype,
            qclass,
            false,
        ));
        assert_eq!(
            check_query(&p.build_bytes_vec().unwrap()),
            Err(Refusal::Question),
            "{qtype:?} {qclass:?}"
        );
    }
}

#[test]
fn a_datagram_that_is_no_small_plain_query_is_refused_for_its_reason() {
    let ok = query(1, FAKE).unwrap();
    // Past 512 bytes, whatever it holds.
    let mut long = ok.clone();
    long.resize(MAX_QUERY + 1, 0);
    assert_eq!(check_query(&long), Err(Refusal::Size));
    assert_eq!(check_query(&[1, 2, 3]), Err(Refusal::Malformed));
    // A response.
    let mut reply = ok.clone();
    reply[2] |= 0x80;
    assert_eq!(check_query(&reply), Err(Refusal::NotQuery));
    // Another opcode (an update, 5).
    let mut update = ok.clone();
    update[2] = 5 << 3;
    assert_eq!(check_query(&update), Err(Refusal::NotQuery));
    // Known answers or any other record.
    let mut p = Packet::parse(&ok).unwrap();
    p.answers.push(ResourceRecord::new(
        Name::new_unchecked("dev.local"),
        CLASS::IN,
        120,
        RData::A(A { address: 1 }),
    ));
    assert_eq!(
        check_query(&p.build_bytes_vec().unwrap()),
        Err(Refusal::Records)
    );
    // An EDNS OPT record (simple-dns reads it apart from the sections).
    let mut p = Packet::parse(&ok).unwrap();
    *p.opt_mut() = Some(simple_dns::rdata::OPT {
        opt_codes: Vec::new(),
        udp_packet_size: 1232,
        version: 0,
    });
    assert_eq!(
        check_query(&p.build_bytes_vec().unwrap()),
        Err(Refusal::Records)
    );
    // No question, or more than four.
    assert_eq!(check_query(&asking(&[])), Err(Refusal::Questions));
    let five = [(FAKE, TYPE::SRV, false); 5];
    assert_eq!(check_query(&asking(&five)), Err(Refusal::Questions));
    let four = [(FAKE, TYPE::SRV, false); 4];
    assert!(check_query(&asking(&four)).is_ok());
}

#[test]
fn an_answer_reads_its_id_and_questions_and_a_query_is_none() {
    let q = query(0x0102, FAKE).unwrap();
    assert_eq!(answer_of(&q), None, "a query is no answer");
    let mut reply = q.clone();
    reply[2] |= 0x80;
    assert_eq!(
        answer_of(&reply),
        Some(Answered {
            id: 0x0102,
            asked: vec![
                asked("relay-fake._netaudio-arc._udp.local", TYPE::SRV),
                asked("relay-fake._netaudio-arc._udp.local", TYPE::TXT),
            ],
            names: Vec::new(),
        })
    );
    assert_eq!(answer_of(&[0x80; 3]), None);
    // Our responder's answer (id 0, no question): the names its records
    // carry, sorted, each once.
    let a = crate::announce::responder::answer(&q, &[fake(4440)]).unwrap();
    assert_eq!(
        answer_of(&a),
        Some(Answered {
            id: 0,
            asked: Vec::new(),
            names: vec![
                "relay-fake._netaudio-arc._udp.local".into(),
                "relay-fake.local".into()
            ],
        })
    );
    assert_eq!(&with_id(&q, 0xa1b2)[..2], [0xa1, 0xb2]);
    assert_eq!(&with_id(&q, 0xa1b2)[2..], &q[2..], "the rest as it was");
    assert_eq!(with_id(&[7], 1), [7], "too short to carry an id");
}

#[test]
fn a_link_s_rate_lets_its_burst_through_then_one_each_10_ms() {
    let t0 = 5_000_000_000;
    let mut r = Rate::default();
    let burst = (0..1000).take_while(|_| r.allow(t0)).count();
    assert_eq!(burst, usize::try_from(QUERY_BURST).unwrap());
    assert!(!r.allow(t0 + 9_999_999), "the next one 10 ms later");
    assert!(r.allow(t0 + 10_000_000));
    assert!(!r.allow(t0 + 10_000_000));
    // A second later, a second's worth.
    let more = (0..1000)
        .take_while(|_| r.allow(t0 + 1_010_000_000))
        .count();
    assert_eq!(more, usize::try_from(QUERY_RATE).unwrap());
}

fn route(link: u64, id: u16) -> Route {
    Route { link, tag: 5, id }
}

const A_SRV: &str = "a._netaudio-arc._udp.local";

/// An answer of `id` repeating `asked`, its records named `names`.
fn answered(id: u16, asked: &[Asked], names: &[&str]) -> Answered {
    Answered {
        id,
        asked: asked.to_vec(),
        names: names.iter().map(|n| n.to_string()).collect(),
    }
}

#[test]
fn two_links_asking_with_one_id_get_ids_of_their_own_and_their_own_answers() {
    let srv = vec![asked(A_SRV, TYPE::SRV)];
    let mut ids = Ids::default();
    let a = ids.assign(route(1, 0x1234), srv.clone(), 0).unwrap();
    let b = ids.assign(route(2, 0x1234), srv.clone(), 0).unwrap();
    assert_ne!(a, b);
    assert!(a != 0 && b != 0, "0 is never a hub id");
    let to = |ids: &mut Ids, id, asked: &[Asked], names: &[&str], now| {
        ids.route(&answered(id, asked, names), now)
    };
    assert_eq!(to(&mut ids, a, &srv, &[A_SRV], 1), [route(1, 0x1234)]);
    assert_eq!(to(&mut ids, b, &srv, &[A_SRV], 1), [route(2, 0x1234)]);
    // Several answers to one query (a sweep): it stays pending.
    assert_eq!(to(&mut ids, a, &srv, &[], 2), [route(1, 0x1234)]);
    // An answer that repeats no question goes by its id when its records
    // name what the query asked.
    assert_eq!(to(&mut ids, a, &[], &[A_SRV], 3), [route(1, 0x1234)]);
    // One that repeats a question the query never asked, or names nothing
    // any query asked, goes nowhere.
    let other = vec![asked("b._netaudio-arc._udp.local", TYPE::SRV)];
    assert_eq!(
        to(&mut ids, a, &other, &["b._netaudio-arc._udp.local"], 3),
        []
    );
    assert_eq!(to(&mut ids, a, &[], &["c.local"], 3), []);
    // A link's end forgets its queries only.
    ids.forget_link(1);
    assert_eq!(
        to(&mut ids, a, &srv, &[A_SRV], 4),
        [route(2, 0x1234)],
        "a's query forgotten: only the other asker of its name"
    );
    assert_eq!(to(&mut ids, b, &srv, &[A_SRV], 4), [route(2, 0x1234)]);
    assert_eq!(ids.pending(), 1);
}

#[test]
fn an_answer_whose_id_routes_nowhere_goes_to_every_asker_of_a_name_it_carries() {
    let srv = vec![asked(A_SRV, TYPE::SRV)];
    let host = vec![asked("a.local", TYPE::A)];
    let mut ids = Ids::default();
    let mut ask = |r, asked: &Vec<Asked>| ids.assign(r, asked.clone(), 0).unwrap();
    let first = ask(route(1, 7), &srv);
    ask(route(1, 8), &srv);
    ask(
        Route {
            link: 1,
            tag: 6,
            id: 9,
        },
        &host,
    );
    ask(route(2, 7), &srv);
    ask(
        route(3, 7),
        &vec![asked("b._netaudio-arc._udp.local", TYPE::SRV)],
    );
    // An answer of id 0 (no echo) naming a's SRV and A: each asker of
    // either name once (its first query's id), never link 3.
    assert_eq!(
        ids.route(&answered(0, &[], &[A_SRV, "a.local"]), 1),
        [
            route(1, 7),
            Route {
                link: 1,
                tag: 6,
                id: 9
            },
            route(2, 7)
        ]
    );
    // An id that does not fit its query's questions falls back the same.
    let wrong = vec![asked("b._netaudio-arc._udp.local", TYPE::SRV)];
    assert_eq!(
        ids.route(&answered(first, &wrong, &["b._netaudio-arc._udp.local"]), 1),
        [route(3, 7)]
    );
}

#[test]
fn a_query_s_answers_are_routed_for_its_window_only() {
    let w = u64::try_from(ANSWER_WINDOW.as_nanos()).unwrap();
    let srv = vec![asked(A_SRV, TYPE::SRV)];
    let mut ids = Ids::default();
    let a = ids.assign(route(1, 9), srv.clone(), 100).unwrap();
    let answer = answered(a, &srv, &[A_SRV]);
    assert_eq!(ids.route(&answer, 100 + w - 1), [route(1, 9)]);
    assert_eq!(ids.route(&answer, 100 + w), [], "past its window");
    assert_eq!(ids.pending(), 0);
}

#[test]
fn ids_are_never_given_twice_while_pending_and_run_out_only_past_the_most() {
    let mut ids = Ids::default();
    let mut given = std::collections::HashSet::new();
    for n in 0..MAX_PENDING {
        let id = ids.assign(route(1, 0), Vec::new(), 0).unwrap();
        assert!(given.insert(id), "id {id} given twice at {n}");
    }
    assert_eq!(ids.assign(route(1, 0), Vec::new(), 0), None, "busy");
    let w = u64::try_from(ANSWER_WINDOW.as_nanos()).unwrap();
    assert!(
        ids.assign(route(1, 0), Vec::new(), w).is_some(),
        "free again"
    );
    assert_eq!(ids.pending(), 1);
}

#[test]
fn every_refusal_has_a_word_and_a_counter_of_its_own() {
    let words: std::collections::HashSet<&str> = Refusal::ALL.iter().map(|r| r.word()).collect();
    assert_eq!(words.len(), Refusal::ALL.len());
    let counts = Counts::default();
    assert_eq!(counts.refused(Refusal::Rate), Some(1), "the first warns");
    assert_eq!(counts.refused(Refusal::Size), Some(2));
    assert_eq!(counts.refused(Refusal::Rate), None, "the third does not");
    assert_eq!(counts.refused(Refusal::Rate), Some(4));
    counts.relayed();
    let read = counts.read("obs");
    assert_eq!(read.app, "obs");
    assert_eq!(read.relayed, 1);
    for (word, n) in read.refused {
        let want = match word {
            "rate" => 3,
            "size" => 1,
            _ => 0,
        };
        assert_eq!(n, want, "{word}");
    }
}

fn fake(port: u16) -> ServiceRecord {
    ServiceRecord {
        service: ARC_SERVICE,
        instance: "relay-fake".into(),
        host: "relay-fake.local.".into(),
        ip: LO,
        port,
        txt: Vec::new(),
    }
}

fn v4(a: SocketAddr) -> SocketAddrV4 {
    match a {
        SocketAddr::V4(a) => a,
        SocketAddr::V6(_) => panic!("IPv4"),
    }
}

/// A raw link's next relayed answer: its tag, source and DNS bytes.
fn next_answer(r: &mut Raw) -> (u32, SocketAddrV4, Vec<u8>) {
    match r.answer() {
        Some(ToDevice::Answer { tag, from, dns }) => (tag, from, dns),
        other => panic!("no answer: {other:?}"),
    }
}

/// The SRV port an answer gives the fake record.
fn srv_port(dns: &[u8]) -> u16 {
    crate::subscribe::instance::read(dns, FAKE)
        .and_then(|f| f.srv)
        .map(|(port, _)| port)
        .expect("the fake record's SRV")
}

#[test]
fn two_links_queries_of_one_id_leave_with_the_hub_s_ids_and_come_back_to_each() {
    let _one = one_daemon();
    let resp = UdpSocket::bind((LO, 0)).unwrap();
    resp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let at = v4(resp.local_addr().unwrap());
    let hub = Hub::start_to(TcpListener::bind((LO, 0)).unwrap(), at).unwrap();
    let mut a = Raw::linked_as(hub.addr(), "obs");
    let mut b = Raw::linked_as(hub.addr(), "sp");
    let q = query(0x1234, FAKE).unwrap();
    let mut buf = [0u8; 1500];
    a.send(&ToHub::Query {
        tag: 5,
        dns: q.clone(),
    });
    let (n, from_a) = resp.recv_from(&mut buf).unwrap();
    let qa = buf[..n].to_vec();
    b.send(&ToHub::Query {
        tag: 5,
        dns: q.clone(),
    });
    let (n, from_b) = resp.recv_from(&mut buf).unwrap();
    let qb = buf[..n].to_vec();
    assert_eq!(from_a, from_b, "one query socket an address");
    assert_eq!(
        from_a.ip(),
        std::net::IpAddr::V4(LO),
        "bound to the address"
    );
    assert_ne!(qa[..2], qb[..2], "ids of the hub's own");
    assert_eq!(qa[2..], q[2..], "the query otherwise as sent");
    assert_eq!(qb[2..], q[2..]);
    // Answered in the other order, each with its own port and its query's
    // id echoed (RFC 6762 §6.7, as the vendored daemon answers).
    for (query, port) in [(&qb, 2222), (&qa, 1111)] {
        for d in crate::announce::responder::answers(query, &[fake(port)]) {
            resp.send_to(
                &with_id(&d, u16::from_be_bytes([query[0], query[1]])),
                from_a,
            )
            .unwrap();
        }
    }
    // An answer for a name nobody asked goes nowhere.
    let mut other = fake(3333);
    other.instance = "relay-other".into();
    let asked_other = query(0x0101, "relay-other._netaudio-arc._udp.local.").unwrap();
    for d in crate::announce::responder::answers(&asked_other, &[other]) {
        resp.send_to(&d, from_a).unwrap();
    }
    let (tag, from, dns) = next_answer(&mut a);
    assert_eq!((tag, from), (5, at));
    assert_eq!(dns[..2], [0x12, 0x34], "the asker's own id back");
    assert_eq!(srv_port(&dns), 1111, "a's own answer");
    let (tag, from, dns) = next_answer(&mut b);
    assert_eq!((tag, from), (5, at));
    assert_eq!(dns[..2], [0x12, 0x34]);
    assert_eq!(srv_port(&dns), 2222, "b's own answer");
    // An answer with no id echoed (id 0, as our own responder builds it)
    // reaches both askers of its name, each with its own id.
    for d in crate::announce::responder::answers(&qa, &[fake(4444)]) {
        resp.send_to(&d, from_a).unwrap();
    }
    for r in [&mut a, &mut b] {
        let (tag, _, dns) = next_answer(r);
        assert_eq!(
            (tag, dns[..2].to_vec(), srv_port(&dns)),
            (5, vec![0x12, 0x34], 4444)
        );
    }
    // Nothing else came to either (the other name's answer dropped).
    assert!(a.sync(1).is_empty());
    assert!(b.sync(1).is_empty());
    let counts = hub.queries();
    assert_eq!(counts.len(), 2);
    for c in &counts {
        assert_eq!((c.relayed, c.answers, c.dropped), (1, 2, 0), "{c:?}");
    }
    a.close();
    b.close();
}

#[test]
fn a_query_the_hub_must_not_send_is_refused_counted_and_never_sent() {
    let _one = one_daemon();
    let resp = UdpSocket::bind((LO, 0)).unwrap();
    let at = v4(resp.local_addr().unwrap());
    let hub = Hub::start_to(TcpListener::bind((LO, 0)).unwrap(), at).unwrap();
    let mut r = Raw::linked(hub.addr());
    let ndi = asking(&[("_ndi._tcp.local", TYPE::PTR, false)]);
    r.send(&ToHub::Query { tag: 1, dns: ndi });
    r.send(&ToHub::Query {
        tag: 1,
        dns: vec![0; MAX_QUERY + 1],
    });
    let refused = r.sync(1);
    assert_eq!(refused.len(), 2, "{refused:?}");
    for (msg, word) in refused.iter().zip(["question", "size"]) {
        assert!(
            matches!(msg, ToDevice::QueryRefused { tag: 1, why } if why.ends_with(word)),
            "{msg:?} for {word}"
        );
    }
    // Past its rate: the burst goes, the rest is refused.
    let sent = QUERY_BURST + 50;
    for id in 0..sent {
        let dns = query(u16::try_from(id).unwrap(), FAKE).unwrap();
        r.send(&ToHub::Query { tag: 1, dns });
    }
    let rate = r.sync(2);
    assert!(
        rate.iter()
            .all(|m| matches!(m, ToDevice::QueryRefused { tag: 1, why } if why.ends_with("rate"))),
        "{rate:?}"
    );
    let rate = u64::try_from(rate.len()).unwrap();
    // How many depends on the time the sends took (one more each 10 ms):
    // the burst went, some were refused.
    assert!(rate > 0, "none refused for the rate");
    assert!(
        sent - rate >= QUERY_BURST,
        "{rate} refused within the burst"
    );
    // What reached the network: our queries only, never NDI's.
    resp.set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    let mut buf = [0u8; 1500];
    let mut got = 0;
    while let Ok((n, _)) = resp.recv_from(&mut buf) {
        assert!(check_query(&buf[..n]).is_ok(), "{:?}", &buf[..n]);
        got += 1;
    }
    assert_eq!(got, sent - rate);
    let c = &hub.queries()[0];
    assert_eq!(c.relayed, sent - rate);
    let n = |word: &str| c.refused.iter().find(|(w, _)| *w == word).unwrap().1;
    assert_eq!((n("question"), n("size"), n("rate")), (1, 1, rate));
    r.close();
}

#[test]
fn a_query_the_hub_s_socket_cannot_send_is_refused_unsent() {
    let _one = one_daemon();
    // A broadcast without SO_BROADCAST: every send fails (EACCES,
    // WSAEACCES).
    let to = SocketAddrV4::new(Ipv4Addr::BROADCAST, 5353);
    let hub = Hub::start_to(TcpListener::bind((LO, 0)).unwrap(), to).unwrap();
    let mut r = Raw::linked(hub.addr());
    for id in 1..=3 {
        r.send(&ToHub::Query {
            tag: 1,
            dns: query(id, FAKE).unwrap(),
        });
    }
    let refused = r.sync(1);
    assert_eq!(refused.len(), 3, "{refused:?}");
    assert!(
        refused.iter().all(
            |m| matches!(m, ToDevice::QueryRefused { tag: 1, why } if why.ends_with("unsent"))
        ),
        "{refused:?}"
    );
    let c = &hub.queries()[0];
    assert_eq!(c.relayed, 0);
    assert_eq!(c.refused.iter().find(|(w, _)| *w == "unsent").unwrap().1, 3);
    r.close();
}

/// A responder for the fake record on loopback (answers as our own
/// responder answers a direct query, to the asker), until 10 s pass
/// without a query.
fn responder(port: u16) -> SocketAddrV4 {
    let sock = UdpSocket::bind((LO, 0)).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let at = v4(sock.local_addr().unwrap());
    std::thread::spawn(move || {
        let mut buf = [0u8; 1500];
        while let Ok((n, from)) = sock.recv_from(&mut buf) {
            for d in crate::announce::responder::answers(&buf[..n], &[fake(port)]) {
                let _ = sock.send_to(&d, from);
            }
        }
    });
    at
}

#[test]
fn a_linked_process_s_lookups_and_sweeps_go_through_the_hub_with_no_socket_of_their_own() {
    let _one = one_daemon();
    let hub = Hub::start_to(TcpListener::bind((LO, 0)).unwrap(), responder(4440)).unwrap();
    let link = Link::shared(LO, hub.addr(), "relay-test").unwrap();
    let mut i = Instances::new();
    i.start(LO).unwrap();
    assert!(i.via_hub());
    assert!(!i.has_socket(), "no socket of its own for the queries");
    let mut srv = None;
    assert!(
        within(Duration::from_secs(5), || {
            srv = i.record("relay-fake", ARC_SERVICE);
            srv.is_some()
        }),
        "the record read through the hub"
    );
    let srv = srv.unwrap();
    assert_eq!((srv.port, srv.ips.clone()), (4440, vec![LO]));
    // A discovery's sweeps too.
    let (d, _changes) = Discovery::start_to(LO, MDNS, None).unwrap();
    assert!(d.sweeps_via_hub());
    assert!(
        within(Duration::from_secs(5), || d
            .devices()
            .iter()
            .any(|dev| dev.name == "relay-fake")),
        "the sweep's device listed"
    );
    d.stop().unwrap();
    // Lookups to anything but mDNS's group keep a socket of their own.
    let unicast = Port::open(LO, SocketAddrV4::new(LO, 9)).unwrap();
    assert!(!unicast.via_hub() && unicast.socket().is_some());
    let c = &hub.queries()[0];
    assert!(c.relayed >= 2 && c.answers >= 2, "{c:?}");
    // The hub gone: the querier refuses at once (no wait), and a port sends
    // from a socket of its own then.
    drop(hub);
    assert!(within(Duration::from_secs(3), || !link.up()));
    let q = link.querier();
    let since = Instant::now();
    let e = q.send(&query(1, FAKE).unwrap()).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::NotConnected);
    assert!(since.elapsed() < Duration::from_millis(50));
    assert!(q.recv_within(Duration::ZERO).is_none());
    let port = Port::open(LO, MDNS).unwrap();
    assert!(port.via_hub() && port.socket().is_none());
    port.send_to(&query(1, FAKE).unwrap(), MDNS).unwrap();
    let own = port.socket().expect("opened for the lookup");
    assert_eq!(own.local_addr().unwrap().ip(), std::net::IpAddr::V4(LO));
    assert_eq!(socket2::SockRef::from(own).multicast_if_v4().unwrap(), LO);
}

#[test]
fn while_the_hub_is_gone_a_linked_process_s_lookups_leave_from_its_own_socket() {
    use crate::announce::Registry;
    let _one = one_daemon();
    let hub = Hub::start_to(TcpListener::bind((LO, 0)).unwrap(), responder(4440)).unwrap();
    let link = Link::shared(LO, hub.addr(), "relay-test-down").unwrap();
    drop(hub);
    assert!(within(Duration::from_secs(3), || !link.up()));
    // A record this process's own daemon answers on 127.0.0.1 (as the
    // PC's other responders answer a lookup from the app's port).
    let mdns = crate::announce::mdns::Mdns::shared(LO).unwrap();
    let mut rec = fake(4441);
    rec.instance = "relay-down".into();
    let info = rec.info().unwrap();
    let fullname = info.get_fullname().to_string();
    Registry::register(mdns.daemon(), &rec, info).unwrap();
    let mut i = Instances::new();
    i.start(LO).unwrap();
    assert!(i.via_hub(), "linked, its hub gone");
    let mut srv = None;
    let read = within(Duration::from_secs(10), || {
        srv = i.record("relay-down", ARC_SERVICE);
        srv.is_some()
    });
    Registry::unregister(mdns.daemon(), &fullname).unwrap();
    assert!(read, "read from the process's own socket");
    assert_eq!(srv.unwrap().port, 4441);
    assert_eq!(i.send_errors(), 0, "every lookup went out");
}

#[test]
fn a_hub_s_refusals_of_a_linked_process_s_queries_count_as_failed_sends() {
    let _one = one_daemon();
    // Every relayed send fails (a broadcast without SO_BROADCAST): the hub
    // refuses each query `unsent`.
    let to = SocketAddrV4::new(Ipv4Addr::BROADCAST, 5353);
    let hub = Hub::start_to(TcpListener::bind((LO, 0)).unwrap(), to).unwrap();
    let _link = Link::shared(LO, hub.addr(), "relay-test-refused").unwrap();
    let mut i = Instances::new();
    i.start(LO).unwrap();
    assert!(i.via_hub());
    assert_eq!(i.record("relay-fake", ARC_SERVICE), None, "wanted, asked");
    assert!(
        within(Duration::from_secs(3), || i.send_errors() > 0),
        "a refused query is a failed send (dstack-far's name check reads it)"
    );
    assert!(
        hub.queries()[0]
            .refused
            .iter()
            .any(|(w, n)| *w == "unsent" && *n > 0)
    );
}

#[test]
fn a_host_s_a_is_relayed_only_once_an_srv_the_hub_saw_names_it() {
    let _one = one_daemon();
    let resp = UdpSocket::bind((LO, 0)).unwrap();
    resp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let at = v4(resp.local_addr().unwrap());
    let hub = Hub::start_to(TcpListener::bind((LO, 0)).unwrap(), at).unwrap();
    let mut r = Raw::linked(hub.addr());
    let host = host_query(0x2222, "relay-fake.local.").unwrap();
    r.send(&ToHub::Query {
        tag: 1,
        dns: host.clone(),
    });
    let refused = r.sync(1);
    assert!(
        matches!(&refused[..], [ToDevice::QueryRefused { tag: 1, why }] if why.ends_with("host")),
        "{refused:?}"
    );
    // An SRV naming it, in an answer the hub routed.
    r.send(&ToHub::Query {
        tag: 1,
        dns: query(0x1234, FAKE).unwrap(),
    });
    let mut buf = [0u8; 1500];
    let (n, hub_at) = resp.recv_from(&mut buf).unwrap();
    let q = buf[..n].to_vec();
    for d in crate::announce::responder::answers(&q, &[fake(4440)]) {
        resp.send_to(&with_id(&d, u16::from_be_bytes([q[0], q[1]])), hub_at)
            .unwrap();
    }
    next_answer(&mut r);
    r.send(&ToHub::Query { tag: 1, dns: host });
    assert!(r.sync(2).is_empty(), "relayed");
    let (n, _) = resp.recv_from(&mut buf).unwrap();
    assert_eq!(
        check_query(&buf[..n]),
        Ok(vec![asked("relay-fake.local", TYPE::A)])
    );
    // An SRV the hub's daemon heard (another device's announcement) names
    // a host too.
    let mut heard = fake(4442);
    heard.instance = "relay-heard".into();
    heard.host = "relay-heard.local.".into();
    let asked_heard = query(0, "relay-heard._netaudio-arc._udp.local.").unwrap();
    let announcement = crate::announce::responder::answer(&asked_heard, &[heard]).unwrap();
    let sender = UdpSocket::bind((LO, 0)).unwrap();
    socket2::SockRef::from(&sender)
        .set_multicast_if_v4(&LO)
        .unwrap();
    let other = host_query(0x3333, "relay-heard.local.").unwrap();
    let mut id = 2;
    let relayed = within(Duration::from_secs(5), || {
        sender
            .send_to(&announcement, ("224.0.0.251", 5353))
            .unwrap();
        std::thread::sleep(Duration::from_millis(150));
        id += 1;
        r.send(&ToHub::Query {
            tag: 1,
            dns: other.clone(),
        });
        r.sync(id).is_empty()
    });
    assert!(relayed, "the heard SRV's target taken");
    r.close();
}

#[test]
fn a_target_is_known_from_an_srv_for_its_keep_and_the_oldest_go_past_the_most() {
    let keep = u64::try_from(TARGET_KEEP.as_nanos()).unwrap();
    let srv_of = |host: &str| {
        let mut rec = fake(4440);
        rec.host = format!("{host}.local.");
        crate::announce::responder::answer(&query(0, FAKE).unwrap(), &[rec]).unwrap()
    };
    let mut t = Targets::default();
    let a_of = |host: &str| vec![asked(host, TYPE::A)];
    assert!(!t.knows("dev-a.local", 0));
    assert!(!t.allow(&a_of("dev-a.local"), 0));
    t.learn(&srv_of("Dev-A"), 10);
    assert!(t.knows("dev-a.local", 10), "names compare lower case");
    assert!(t.knows("dev-a.local", 10 + keep - 1));
    assert!(!t.knows("dev-a.local", 10 + keep), "past its keep");
    assert!(t.allow(&a_of("dev-a.local"), 11));
    // Questions of other types are not its to judge.
    assert!(t.allow(&[asked(FAKE, TYPE::SRV)], 11));
    assert!(!t.allow(&[asked(FAKE, TYPE::SRV), asked("dev-b.local", TYPE::A)], 11));
    // A query (no record) and what does not read teach nothing.
    t.learn(&query(0, FAKE).unwrap(), 12);
    t.learn(&[1, 2, 3], 12);
    // Past the most, the oldest goes first.
    let mut t = Targets::default();
    for n in 0..=MAX_TARGETS {
        t.learn(&srv_of(&format!("h{n}")), u64::try_from(n).unwrap() + 1);
    }
    assert!(!t.knows("h0.local", 5000), "the oldest dropped");
    assert!(t.knows("h1.local", 5000));
    assert!(t.knows(&format!("h{MAX_TARGETS}.local"), 5000));
}

#[test]
fn the_query_socket_is_tried_again_after_a_wait_that_doubles() {
    let s = |d: Duration| u64::try_from(d.as_nanos()).unwrap();
    assert_eq!(retry_wait(1), RELAY_RETRY);
    assert_eq!(retry_wait(2), RELAY_RETRY * 2);
    assert_eq!(retry_wait(6), Duration::from_secs(32));
    assert_eq!(retry_wait(7), RELAY_RETRY_MAX);
    assert_eq!(retry_wait(u32::MAX), RELAY_RETRY_MAX);
    let mut r = Retry::default();
    assert!(r.due(0));
    assert_eq!(r.failed(100), 1);
    assert!(!r.due(100 + s(RELAY_RETRY) - 1));
    assert!(r.due(100 + s(RELAY_RETRY)));
    assert_eq!(r.failed(200), 2);
    assert!(!r.due(200 + s(RELAY_RETRY) * 2 - 1));
    assert!(r.due(200 + s(RELAY_RETRY) * 2));
    r.worked();
    assert!(r.due(0));
    assert_eq!(r.failed(0), 1, "counted from the start again");
}

#[test]
fn the_stack_s_longest_query_fits() {
    // A 253-byte instance name (DNS's longest: 255 bytes on the wire), labels of
    // at most 63 bytes.
    let suffix = "._netaudio-chan._udp.local";
    let label = "a".repeat(63);
    let mut name = format!("{label}.{label}.{label}");
    name.push('.');
    name.push_str(&"b".repeat(253 - name.len() - suffix.len()));
    name.push_str(suffix);
    assert_eq!(name.len(), 253);
    let longest = query(1, &name).expect("a name DNS carries");
    assert_eq!(longest.len(), 530, "simple-dns compresses no name");
    assert!(longest.len() <= MAX_QUERY);
    assert!(check_query(&longest).is_ok());
}

#[test]
fn a_process_with_no_link_on_the_address_asks_from_a_socket_of_its_own() {
    let _one = one_daemon();
    // No link of this process runs on the address (the link tests take
    // the same lock).
    assert!(Link::running(LO).is_none());
    let port = Port::open(LO, MDNS).unwrap();
    assert!(!port.via_hub());
    let sock = port.socket().unwrap();
    assert_eq!(sock.local_addr().unwrap().ip(), std::net::IpAddr::V4(LO));
    assert_eq!(socket2::SockRef::from(sock).multicast_if_v4().unwrap(), LO);
    let mut i = Instances::new();
    i.start(LO).unwrap();
    assert!(!i.via_hub());
    assert!(i.has_socket());
}

/// dstack #612: a port opened before the process had a link takes the hub
/// at its next lookup, and its own socket is read on for the answers to
/// the lookups it sent before.
#[test]
fn a_port_opened_before_the_link_takes_the_hub_at_its_next_lookup() {
    use crate::subscribe::instance::port::Recv;
    let _one = one_daemon();
    let port = Port::open(LO, MDNS).unwrap();
    assert!(!port.via_hub());
    let own = port
        .socket()
        .expect("no link: its own")
        .local_addr()
        .unwrap();
    port.send_to(&query(1, FAKE).unwrap(), MDNS).unwrap();
    let hub = Hub::start_to(TcpListener::bind((LO, 0)).unwrap(), responder(4440)).unwrap();
    let _link = Link::shared(LO, hub.addr(), "relay-late").unwrap();
    assert!(!port.via_hub(), "at its next lookup, not before");
    port.send_to(&query(2, FAKE).unwrap(), MDNS).unwrap();
    assert!(port.via_hub());
    // A late answer to the first lookup comes to the own socket.
    let late = UdpSocket::bind((LO, 0)).unwrap();
    late.send_to(b"late", own).unwrap();
    let mut buf = [0; 2048];
    let mut heard = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while heard.len() < 2 && Instant::now() < deadline {
        if let Some((n, _)) = port
            .recv_within(&mut buf, Duration::from_millis(200))
            .unwrap()
        {
            heard.push(buf[..n].to_vec());
        }
    }
    assert!(heard.iter().any(|h| h == b"late"), "its own socket");
    assert!(heard.iter().any(|h| h != b"late"), "the hub's answer");
    let c = &hub.queries()[0];
    assert_eq!(c.relayed, 1, "{c:?}");
    // A lookup to anything but the group never takes the hub.
    let unicast = Port::open(LO, SocketAddrV4::new(LO, 9)).unwrap();
    unicast.send_to(b"x", SocketAddrV4::new(LO, 9)).unwrap();
    assert!(!unicast.via_hub());
}
