// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The hub's status (dstack #612, served by `dmdns` on the rig-service
//! contract): its health judged on recent failures only, its line and
//! fields, and the facts a running hub hands its status ([`Watch`]).

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, UdpSocket};
use std::time::Duration;

use serde_json::json;

use super::super::cli::{self, Api, Options};
use super::super::hub::{Hub, Watch};
use super::super::status::*;
use super::super::wire::{PROTO, ToDevice, ToHub};
use super::hub::{Raw, hub, one_daemon, within};
use crate::subscribe::instance::query;

const LO: Ipv4Addr = Ipv4Addr::LOCALHOST;
const S: u64 = 1_000_000_000;

/// A hub up `up_s` seconds with nothing wrong.
fn quiet(up_s: u64) -> Facts {
    Facts {
        listening: "127.0.0.1:18699".parse().unwrap(),
        up_ns: up_s * S,
        links: 0,
        apps: Vec::new(),
        addresses: Vec::new(),
        relayed: 0,
        renamed: Vec::new(),
        deaf: Vec::new(),
        no_daemon: Tally::default(),
        no_query_socket: Tally::default(),
        queries_refused: Tally::default(),
        links_refused: Tally::default(),
        accept_failed: Tally::default(),
    }
}

/// `count` times, the last `at_s` seconds after the start.
fn tally(count: u64, at_s: u64) -> Tally {
    Tally {
        count,
        last_ns: Some(at_s * S),
    }
}

#[test]
fn a_hub_with_nothing_wrong_is_ok_and_says_who_is_linked() {
    let f = quiet(100);
    assert_eq!(judge(&f), (Health::Ok, Vec::new()));
    assert_eq!(line(&f, &[]), "no device linked");
    let one = Facts {
        links: 1,
        apps: vec!["obs".into()],
        ..quiet(100)
    };
    assert_eq!(line(&one, &[]), "1 device link (obs)");
    let two = Facts {
        links: 2,
        apps: vec!["obs".into(), "songplayer".into()],
        addresses: vec![Ipv4Addr::new(192, 0, 2, 7)],
        ..quiet(100)
    };
    assert_eq!(line(&two, &[]), "2 device links (obs, songplayer)");
    let m = fields(&two);
    assert_eq!(m["health"], "ok");
    assert_eq!(m["problems"], json!([]));
    assert_eq!(m["state"], "on");
    assert_eq!(m["line"], "2 device links (obs, songplayer)");
    assert_eq!(m["listening"], "127.0.0.1:18699");
    assert_eq!(m["links"], 2);
    assert_eq!(m["apps"], json!(["obs", "songplayer"]));
    assert_eq!(m["addresses"], json!(["192.0.2.7"]));
    assert_eq!(m["uptime_s"], 100);
}

#[test]
fn an_unbound_daemon_is_bad_for_a_minute_after_its_last_time() {
    let f = |at_s| Facts {
        no_daemon: tally(2, at_s),
        ..quiet(100)
    };
    let (health, problems) = judge(&f(90));
    assert_eq!(health, Health::Bad);
    assert_eq!(
        problems,
        [
            "a device's address got no mDNS daemon (UDP 5353 not bound): its records are off the \
          network: 2 times, last 10 s ago"
        ]
    );
    // 60 s after its last time it still counts; past that it is history.
    assert_eq!(judge(&f(40)).0, Health::Bad);
    assert_eq!(judge(&f(39)), (Health::Ok, Vec::new()));
    let m = fields(&f(39));
    assert_eq!(m["health"], "ok");
    assert_eq!(m["counts"]["no_daemon"], 2, "the count stays");
}

#[test]
fn an_unbound_query_socket_is_bad_and_refusals_warn() {
    let socket = Facts {
        no_query_socket: tally(1, 95),
        ..quiet(100)
    };
    let (health, problems) = judge(&socket);
    assert_eq!(health, Health::Bad);
    assert_eq!(
        problems,
        ["a device's lookups got no query socket (not bound): 1 times, last 5 s ago"]
    );
    for (f, word) in [
        (
            Facts {
                queries_refused: tally(7, 99),
                ..quiet(100)
            },
            "lookups refused",
        ),
        (
            Facts {
                links_refused: tally(1, 99),
                ..quiet(100)
            },
            "link refused",
        ),
        (
            Facts {
                accept_failed: tally(1, 99),
                ..quiet(100)
            },
            "not accepted",
        ),
    ] {
        let (health, problems) = judge(&f);
        assert_eq!(health, Health::Warn, "{word}");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains(word), "{problems:?}");
        assert_eq!(fields(&f)["health"], "warn");
    }
}

#[test]
fn the_worst_recent_failure_decides_and_the_line_names_the_first() {
    let f = Facts {
        links: 1,
        apps: vec!["obs".into()],
        queries_refused: tally(3, 99),
        no_daemon: tally(1, 98),
        relayed: 12,
        ..quiet(100)
    };
    let (health, problems) = judge(&f);
    assert_eq!(health, Health::Bad);
    assert_eq!(problems.len(), 2);
    assert!(problems[0].contains("5353"), "{problems:?}");
    assert!(problems[1].contains("lookups refused"), "{problems:?}");
    let m = fields(&f);
    assert_eq!(m["health"], "bad");
    assert_eq!(
        m["line"],
        format!("1 device link (obs); {}", problems[0]).as_str()
    );
    assert_eq!(
        m["counts"],
        json!({
            "relayed": 12,
            "no_daemon": 1,
            "no_query_socket": 0,
            "queries_refused": 3,
            "links_refused": 0,
            "accept_failed": 0,
        })
    );
    // Warn under bad never lowers it, and words are the contract's.
    assert!(Health::Bad > Health::Warn && Health::Warn > Health::Ok);
    assert_eq!(
        [Health::Ok, Health::Warn, Health::Bad].map(Health::word),
        ["ok", "warn", "bad"]
    );
}

#[test]
fn a_failure_that_never_happened_is_never_recent() {
    assert!(!Tally::default().recent(0));
    assert!(tally(1, 0).recent(0));
    assert!(tally(1, 0).recent(RECENT.as_nanos() as u64));
    assert!(!tally(1, 0).recent(RECENT.as_nanos() as u64 + 1));
}

#[test]
fn a_running_hub_s_watch_counts_its_links_refusals_and_relayed_queries() {
    let _one = one_daemon();
    // The links' queries go to a plain socket: sent, never answered.
    let sink = UdpSocket::bind((LO, 0)).unwrap();
    let to = match sink.local_addr().unwrap() {
        SocketAddr::V4(a) => a,
        SocketAddr::V6(_) => unreachable!(),
    };
    let hub = Hub::start_to(TcpListener::bind((LO, 0)).unwrap(), to).unwrap();
    let watch = hub.watch();
    let fresh = watch.facts();
    assert_eq!(fresh.listening, hub.addr());
    assert_eq!((fresh.links, fresh.relayed), (0, 0));
    assert_eq!(fresh.links_refused, Tally::default(), "never: no time");
    assert!(fresh.up_ns < 60 * S);
    // A Hello of another protocol: refused and counted.
    let mut bad = Raw::to(hub.addr());
    bad.send(&ToHub::Hello {
        proto: PROTO + 1,
        version: "0.6.306".into(),
        app: "x".into(),
        ip: LO,
    });
    assert!(matches!(bad.next(), Some(ToDevice::Refused { .. })));
    let refused = watch.facts().links_refused;
    assert_eq!(refused.count, 1);
    assert!(refused.recent(watch.facts().up_ns), "{refused:?}");
    // A linked app's query relayed, one refused.
    let mut r = Raw::linked_as(hub.addr(), "songplayer");
    r.send(&ToHub::Query {
        tag: 1,
        dns: query(7, "watch-test._netaudio-arc._udp.local.").unwrap(),
    });
    r.send(&ToHub::Query {
        tag: 2,
        dns: vec![1, 2, 3],
    });
    let back = r.sync(1);
    assert_eq!(back.len(), 1, "{back:?}");
    // The refused link leaves the list once its refusal's drain ended.
    assert!(within(Duration::from_secs(2), || watch.facts().links == 1));
    let f = watch.facts();
    assert_eq!(f.apps, ["songplayer"]);
    // The refused link's address is no linked one; the linked link's is.
    assert_eq!(f.addresses, [LO]);
    assert_eq!(f.relayed, 1);
    assert_eq!(f.queries_refused.count, 1);
    assert_eq!(judge(&f).0, Health::Warn);
    assert_eq!(fields(&f)["counts"]["links_refused"], 1);
    r.close();
    assert!(within(Duration::from_secs(5), || watch.facts().links == 0));
    assert!(watch.facts().addresses.is_empty());
    drop(hub);
    // The watch outlives the hub: no link.
    assert_eq!(watch.facts().links, 0);
}

/// A starter that serves nothing but checks it was handed the hub's
/// watch.
fn serves(api: &Api, watch: Watch) -> Result<SocketAddr, String> {
    assert_eq!(api.machine.as_deref(), Some("pc"));
    assert!(watch.facts().listening.ip().is_loopback());
    Ok(api.addr)
}

fn fails(_: &Api, _: Watch) -> Result<SocketAddr, String> {
    Err("taken".into())
}

fn never(_: &Api, _: Watch) -> Result<SocketAddr, String> {
    panic!("no API was asked")
}

#[test]
fn the_api_is_started_only_when_asked_and_its_failure_is_not_the_hub_s() {
    let hub = hub();
    let at = SocketAddr::V4(SocketAddrV4::new(LO, 8712));
    let asked = Options {
        machine: Some("pc".into()),
        ..Options::with_api(Some(at))
    };
    assert_eq!(cli::start_api(&asked, serves, &hub), Some(at));
    assert_eq!(cli::start_api(&asked, fails, &hub), None);
    assert_eq!(cli::start_api(&Options::with_api(None), never, &hub), None);
}

#[test]
fn a_renamed_record_is_a_problem_as_long_as_it_lasts() {
    use crate::announce::names::Renamed;
    let f = Facts {
        renamed: vec![Renamed {
            record: "a.local.".into(),
            now: "a-2.local.".into(),
            by: "192.0.2.7:5353 (A 192.0.2.7)".into(),
        }],
        ..quiet(100_000)
    };
    let (health, problems) = judge(&f);
    assert_eq!(health, Health::Warn);
    assert_eq!(
        problems,
        ["a.local. is announced as a-2.local.: 192.0.2.7:5353 (A 192.0.2.7) holds its name"]
    );
    assert_eq!(
        fields(&f)["renamed"],
        json!([{
            "record": "a.local.",
            "now": "a-2.local.",
            "by": "192.0.2.7:5353 (A 192.0.2.7)",
        }])
    );
    assert_eq!(fields(&quiet(1))["renamed"], json!([]));
}

/// dstack #703: a daemon that hears nobody is the hub's worst state, as long
/// as it lasts.
#[test]
fn a_deaf_address_is_bad_as_long_as_it_lasts() {
    let f = Facts {
        deaf: vec![(LO, 75)],
        ..quiet(100)
    };
    let (health, problems) = judge(&f);
    assert_eq!(health, Health::Bad);
    assert_eq!(problems.len(), 1);
    assert!(
        problems[0].starts_with("nobody is heard on mDNS on 127.0.0.1 for 75 s"),
        "{problems:?}"
    );
    assert_eq!(
        fields(&f)["deaf"],
        json!([{"address": "127.0.0.1", "deaf_s": 75}])
    );
    assert_eq!(fields(&quiet(1))["deaf"], json!([]));
}
