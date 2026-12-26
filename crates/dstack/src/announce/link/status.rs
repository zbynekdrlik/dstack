// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! What the hub tells the rig-service contract (dstack #612, the
//! ROZHODNUTÉ of 17.12.2026: `dmdns` serves `GET /api/status` like dsync
//! and dlisten, so dcontroller sees the PC's hub itself): the hub's facts
//! ([`Facts`], read by [`super::hub::Watch::facts`]) as the status's own
//! fields ([`fields`]: `health`, `problems`, `line` and the counts). Pure;
//! the server is `dstack_endpoint::contract`, the glue `dstack_endpoint::dmdns`.
//!
//! Health is judged on what went wrong RECENTLY ([`RECENT`]): a failure
//! counted since the start stays in the counts, while its problem leaves
//! the status a minute after its last time, so a hub that got over a
//! failure reads `ok` again.
//!
//! - `bad`: a device's address got no mDNS daemon (its 5353 socket not
//!   bound: the device's records are off the network), or a device's
//!   lookups got no query socket (the relay's socket not bound).
//! - `warn`: a device's lookup refused ([`super::relay::Refusal`]: not
//!   ours, too fast, the relay busy, not sent), a link refused at its
//!   Hello, or a connection not accepted; and, as long as it lasts, a
//!   record announced under another name (dstack #680).

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::super::names::Renamed;

/// A failure's problem stays in the status this long after its last time.
pub const RECENT: Duration = Duration::from_secs(60);

/// One kind of failure: how often since the hub's start, and when last
/// (ns since the hub's start; `None`: never).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tally {
    pub count: u64,
    pub last_ns: Option<u64>,
}

impl Tally {
    /// Whether it happened within [`RECENT`] before `now_ns`.
    pub fn recent(&self, now_ns: u64) -> bool {
        self.last_ns
            .is_some_and(|at| now_ns.saturating_sub(at) <= RECENT.as_nanos() as u64)
    }
}

/// The hub's facts at one read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// Where it serves the device links.
    pub listening: SocketAddr,
    /// ns since the hub's start (the clock of every [`Tally::last_ns`]).
    pub up_ns: u64,
    /// The device links now.
    pub links: usize,
    /// The linked apps, oldest link first.
    pub apps: Vec<String>,
    /// The linked addresses, each once, in order: where some process of
    /// this PC links to the hub, its devices (which announce through it
    /// there) and dtray's discovery (`dtray::discover`, which has no
    /// records and keeps its link while it runs) alike.
    pub addresses: Vec<Ipv4Addr>,
    /// Queries relayed since the start.
    pub relayed: u64,
    /// The records announced under another name now (dstack #680).
    pub renamed: Vec<Renamed>,
    /// The addresses whose mDNS socket is deaf now, and for how many seconds
    /// (dstack #703).
    pub deaf: Vec<(Ipv4Addr, u64)>,
    /// A link's address got no mDNS daemon (5353 not bound).
    pub no_daemon: Tally,
    /// A link's lookups got no query socket.
    pub no_query_socket: Tally,
    /// A link's query refused (any [`super::relay::Refusal`]).
    pub queries_refused: Tally,
    /// A connection refused at its Hello (not ours, another address, ...).
    pub links_refused: Tally,
    /// A connection the listener could not accept.
    pub accept_failed: Tally,
}

/// The status's health words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Health {
    Ok,
    Warn,
    Bad,
}

impl Health {
    pub fn word(self) -> &'static str {
        match self {
            Health::Ok => "ok",
            Health::Warn => "warn",
            Health::Bad => "bad",
        }
    }
}

/// Each failure kind: its tally, its health while recent, and its text.
fn kinds(f: &Facts) -> [(&Tally, Health, &'static str); 5] {
    [
        (
            &f.no_daemon,
            Health::Bad,
            "a device's address got no mDNS daemon (UDP 5353 not bound): its records are off \
             the network",
        ),
        (
            &f.no_query_socket,
            Health::Bad,
            "a device's lookups got no query socket (not bound)",
        ),
        (
            &f.queries_refused,
            Health::Warn,
            "a device's lookups refused (not ours, too fast, the relay busy or not sent)",
        ),
        (
            &f.links_refused,
            Health::Warn,
            "a device link refused at its start",
        ),
        (
            &f.accept_failed,
            Health::Warn,
            "a device link's connection not accepted",
        ),
    ]
}

/// The health and the problems of `f` ([`RECENT`] failures only, the
/// worst first in the module's order).
pub fn judge(f: &Facts) -> (Health, Vec<String>) {
    let mut health = Health::Ok;
    let mut problems = Vec::new();
    for (ip, s) in &f.deaf {
        health = health.max(Health::Bad);
        problems.push(format!(
            "nobody is heard on mDNS on {ip} for {s} s though others answer: its devices are \
             out of discovery; the socket is opened again"
        ));
    }
    for (tally, level, text) in kinds(f) {
        if tally.recent(f.up_ns) {
            health = health.max(level);
            let ago = f.up_ns.saturating_sub(tally.last_ns.unwrap_or(0)) / 1_000_000_000;
            problems.push(format!("{text}: {} times, last {ago} s ago", tally.count));
        }
    }
    for r in &f.renamed {
        health = health.max(Health::Warn);
        problems.push(format!(
            "{} is announced as {}: {} holds its name",
            r.record, r.now, r.by
        ));
    }
    (health, problems)
}

/// The status's line: the links and their apps, then the first problem.
pub fn line(f: &Facts, problems: &[String]) -> String {
    let links = match f.links {
        0 => "no device linked".to_string(),
        1 => format!("1 device link ({})", f.apps.join(", ")),
        n => format!("{n} device links ({})", f.apps.join(", ")),
    };
    match problems.first() {
        Some(p) => format!("{links}; {p}"),
        None => links,
    }
}

/// The contract status's fields of the hub (the contract adds `app`,
/// `version`, `run_id`, `contract`, `machine` and `switchable`).
pub fn fields(f: &Facts) -> Map<String, Value> {
    let (health, problems) = judge(f);
    let tally = |t: &Tally| json!(t.count);
    let mut m = Map::new();
    m.insert("health".into(), json!(health.word()));
    m.insert("line".into(), json!(line(f, &problems)));
    m.insert("problems".into(), json!(problems));
    m.insert("state".into(), json!("on"));
    m.insert("listening".into(), json!(f.listening.to_string()));
    m.insert("uptime_s".into(), json!(f.up_ns / 1_000_000_000));
    m.insert("links".into(), json!(f.links));
    m.insert("apps".into(), json!(f.apps));
    m.insert("addresses".into(), json!(f.addresses));
    let renamed = |r: &Renamed| json!({"record": r.record, "now": r.now, "by": r.by});
    m.insert(
        "renamed".into(),
        json!(f.renamed.iter().map(renamed).collect::<Vec<_>>()),
    );
    let deaf = |(ip, s): &(Ipv4Addr, u64)| json!({"address": ip, "deaf_s": s});
    m.insert(
        "deaf".into(),
        json!(f.deaf.iter().map(deaf).collect::<Vec<_>>()),
    );
    m.insert(
        "counts".into(),
        json!({
            "relayed": f.relayed,
            "no_daemon": tally(&f.no_daemon),
            "no_query_socket": tally(&f.no_query_socket),
            "queries_refused": tally(&f.queries_refused),
            "links_refused": tally(&f.links_refused),
            "accept_failed": tally(&f.accept_failed),
        }),
    );
    m
}
