// SPDX-License-Identifier: MIT OR Apache-2.0
//! The generic Dante-leg filter (dstack #264) against the ports the code
//! binds: every port any device slot can take (ARC, CMC, flow control, each
//! RX and TX flow port of its block) and Dante's standard ports must be
//! accepted by both rulesets, `tools/linux/dante-leg.nft` and
//! `tools/windows/dante-leg.ps1`, and their flow range must be the code's
//! exactly. The sets are read from the files, the expectations from the
//! crate's constants, so the two never drift apart.

use std::ops::RangeInclusive;

use dstack::device::ports::{
    FLOW_PORT_FIRST, FLOW_PORT_LAST, PORT_SLOTS, RESEND_PORT_FIRST, RESEND_PORT_LAST, TX_OFFSET,
    resend_port, slot_bases,
};
use dstack::media::rx::MAX_FLOWS;

const NFT: &str = include_str!("../../../../tools/linux/dante-leg.nft");
const PS1: &str = include_str!("../../../../tools/windows/dante-leg.ps1");

/// `a-b` or `a` as a range of `T`.
fn span<T: Copy>(text: &str, parse: impl Fn(&str) -> T) -> RangeInclusive<T> {
    let text = text.trim();
    match text.split_once('-') {
        Some((a, b)) => parse(a)..=parse(b),
        None => parse(text)..=parse(text),
    }
}

fn port(text: &str) -> u16 {
    text.trim()
        .parse()
        .unwrap_or_else(|e| panic!("{text:?}: {e}"))
}

fn ipv4(text: &str) -> u32 {
    let text = text.trim();
    u32::from(
        text.parse::<std::net::Ipv4Addr>()
            .unwrap_or_else(|e| panic!("{text:?}: {e}")),
    )
}

/// The elements of the nft set `name`, as written.
fn nft_set(name: &str) -> Vec<String> {
    let start = NFT
        .find(&format!("set {name} {{"))
        .unwrap_or_else(|| panic!("no set {name} in dante-leg.nft"));
    let body = &NFT[start..];
    let body = &body[..body.find('}').expect("the set's end")];
    let elements = &body[body.find("elements = {").expect("the set's elements") + 12..];
    elements
        .split(',')
        .map(|e| e.trim().to_string())
        .filter(|e| !e.is_empty())
        .collect()
}

/// The PowerShell list `$script:<name> = @('a', 'b', ...)`, as written.
fn ps1_list(name: &str) -> Vec<String> {
    let head = format!("$script:{name} = @(");
    let start = PS1
        .find(&head)
        .unwrap_or_else(|| panic!("no {head} in dante-leg.ps1"));
    let body = &PS1[start + head.len()..];
    let body = &body[..body.find(')').expect("the list's end")];
    body.split(',')
        .map(|e| e.trim().trim_matches('\'').to_string())
        .filter(|e| !e.is_empty())
        .collect()
}

fn ports(list: &[String]) -> Vec<RangeInclusive<u16>> {
    list.iter().map(|e| span(e, port)).collect()
}

/// An IPv4 range from nft (`a.b.c.d/n`, `a-b`) or PowerShell (`a-b`).
fn addresses(list: &[String]) -> Vec<RangeInclusive<u32>> {
    list.iter()
        .map(|e| match e.split_once('/') {
            Some((addr, bits)) => {
                let first = ipv4(addr);
                let host = u32::MAX >> bits.parse::<u32>().unwrap();
                first..=first | host
            }
            None => span(e, ipv4),
        })
        .collect()
}

fn accepts<T: PartialOrd>(set: &[RangeInclusive<T>], v: &T) -> bool {
    set.iter().any(|r| r.contains(v))
}

/// Every UDP port a device of ours or Dante itself listens on.
fn every_bound_port() -> Vec<(String, u16)> {
    let mut all = vec![
        ("PTP event".to_string(), 319),
        ("PTP general".to_string(), 320),
        ("Audinate's multicast audio".to_string(), 4321),
        ("Audinate's unicast audio, first".to_string(), 14336),
        ("Audinate's unicast audio, last".to_string(), 14591),
        ("mDNS".to_string(), dstack::announce::mdns::PORT),
    ];
    for p in dstack::info::REQUEST_PORT..=8708 {
        all.push((format!("info {p}"), p));
    }
    all.push(("info".to_string(), dstack::info::INFO_PORT));
    all.push(("heartbeat".to_string(), dstack::info::HEARTBEAT_PORT));
    for k in 0..PORT_SLOTS {
        all.push((format!("slot {k} ARC"), dstack::arc::PORT + k));
        all.push((
            format!("slot {k} flow control"),
            dstack::flows::control::PORT + k,
        ));
        all.push((format!("slot {k} CMC"), dstack::cmc::PORT + k));
        all.push((
            format!("slot {k} resend"),
            resend_port(None, dstack::arc::PORT + k).expect("a slot's resend port"),
        ));
        let (rx, tx) = slot_bases(k);
        for n in 0..MAX_FLOWS as u16 {
            all.push((format!("slot {k} RX flow {n}"), rx + n));
            all.push((format!("slot {k} TX flow {n}"), tx + n));
        }
    }
    all
}

#[test]
fn both_rulesets_accept_every_port_any_device_slot_can_bind() {
    let linux = ports(&nft_set("dante_udp"));
    let windows = ports(&ps1_list("DanteUdpPorts"));
    let all = every_bound_port();
    // 32 slots: 3 control ports, a resend port (dstack #524) and 64 flow
    // ports each, and Dante's own ones.
    assert_eq!(all.len(), 6 + 9 + 2 + 32 * (3 + 1 + 64));
    for (what, p) in &all {
        assert!(accepts(&linux, p), "dante-leg.nft drops {what} (UDP {p})");
        assert!(
            accepts(&windows, p),
            "dante-leg.ps1 blocks {what} (UDP {p})"
        );
    }
}

#[test]
fn both_rulesets_name_the_code_s_flow_range_exactly() {
    assert_eq!(slot_bases(PORT_SLOTS - 1).1 + TX_OFFSET - 1, FLOW_PORT_LAST);
    // The resend ports (dstack #524) follow the flow range in one range.
    assert_eq!(RESEND_PORT_FIRST, FLOW_PORT_LAST + 1);
    assert_eq!(RESEND_PORT_LAST, RESEND_PORT_FIRST + PORT_SLOTS - 1);
    let range = format!("{FLOW_PORT_FIRST}-{RESEND_PORT_LAST}");
    for (file, set) in [
        ("nft", nft_set("dante_udp")),
        ("ps1", ps1_list("DanteUdpPorts")),
    ] {
        assert!(set.contains(&range), "{file}: {set:?} lacks {range}");
        let accepted = ports(&set);
        for outside in [FLOW_PORT_FIRST - 1, RESEND_PORT_LAST + 1] {
            assert!(
                !accepted.contains(&(outside..=outside)) && !accepts(&accepted, &outside),
                "{file} accepts {outside}, outside the dstack flow range"
            );
        }
    }
}

#[test]
fn both_rulesets_carry_the_same_sets() {
    assert_eq!(
        nft_set("dante_udp"),
        ps1_list("DanteUdpPorts"),
        "the UDP ports"
    );
    assert_eq!(
        nft_set("remote_tcp"),
        ps1_list("RemoteTcpPorts"),
        "remote access"
    );
    assert_eq!(nft_set("remote_tcp"), ["22", "8092"]);
    assert_eq!(
        addresses(&nft_set("dante_groups")),
        addresses(&ps1_list("DanteGroups")),
        "the Dante groups"
    );
    // mDNS answers (from 5353) reach only the OS's ephemeral ports; a DHCP
    // server's answer reaches 68 (Linux; the Windows Dante leg is static).
    assert!(NFT.contains("udp sport 5353 udp dport 32768-60999 accept"));
    assert!(NFT.contains("udp sport 67 udp dport 68 accept"));
    assert_eq!(ps1_list("MdnsSourcePorts"), ["5353"]);
    assert_eq!(ps1_list("EphemeralPorts"), ["49152-65535"]);
}

/// A unicast audio flow goes to the port its RECEIVER names, and no upper
/// end of that is known: a Yamaha card names one two higher at each new
/// subscription and passed 14591 on 1.1.2027 (dstack #744), where both
/// filters dropped our sound without a word. So what leaves from an audio
/// port passes to any port: the ranges audio is sent from, none of
/// the control ports (a program on 5353 still sends nowhere else, #610).
#[test]
fn both_rulesets_let_audio_out_to_whatever_port_its_receiver_names() {
    let linux = nft_set("audio_udp");
    assert_eq!(linux, ps1_list("AudioUdpPorts"), "the audio ports");
    let audio = ports(&linux);
    for k in 0..PORT_SLOTS {
        let (_, tx) = slot_bases(k);
        for n in 0..MAX_FLOWS as u16 {
            assert!(accepts(&audio, &(tx + n)), "slot {k} TX flow {n}");
        }
        for control in [
            dstack::arc::PORT + k,
            dstack::flows::control::PORT + k,
            dstack::cmc::PORT + k,
        ] {
            assert!(!accepts(&audio, &control), "{control} sends no audio");
        }
    }
    for control in [319, 320, 4321, 5353, 8700, 8702, 8708] {
        assert!(!accepts(&audio, &control), "{control} sends no audio flow");
    }
    for range in &linux {
        assert!(
            nft_set("dante_udp").contains(range),
            "{range} is one of Dante's ranges"
        );
    }
    // The rule stands in chain `out` and nowhere else.
    let rule = |part: &str| {
        part.lines()
            .filter(|l| l.trim() == "udp sport @audio_udp ip daddr != 224.0.0.0/4 accept")
            .count()
    };
    let (before, out) = NFT.split_at(NFT.find("chain out {").expect("chain out"));
    assert_eq!((rule(before), rule(out)), (0, 1));
}

/// dsync's status port (dsync#179: the node watch on dev1 reads `/status` on
/// TCP 8898 of every node, #264) is open INBOUND only: its own set in both
/// files, accepted in the Linux chain `in` and never in chain `out`, and
/// never in the remote-access set, which opens both directions.
#[test]
fn both_rulesets_open_dsync_s_status_port_inbound_only() {
    assert_eq!(nft_set("inbound_tcp"), ["8898"]);
    assert_eq!(ps1_list("InboundTcpPorts"), ["8898"]);
    assert!(!nft_set("remote_tcp").contains(&"8898".to_string()));
    assert!(!ps1_list("RemoteTcpPorts").contains(&"8898".to_string()));
    let chain_in = NFT.find("chain in {").expect("chain in");
    let chain_out = NFT.find("chain out {").expect("chain out");
    assert!(chain_in < chain_out, "chain in comes before chain out");
    let accepts_in = |part: &str| {
        part.lines()
            .any(|l| l.trim() == "tcp dport @inbound_tcp accept")
    };
    assert!(
        accepts_in(&NFT[chain_in..chain_out]),
        "chain in accepts 8898"
    );
    assert!(
        !NFT[chain_out..].contains("@inbound_tcp"),
        "chain out names the inbound set"
    );
}

#[test]
fn both_rulesets_accept_dante_s_groups() {
    let linux = addresses(&nft_set("dante_groups"));
    let windows = addresses(&ps1_list("DanteGroups"));
    for (what, addr) in [
        ("the info group", "224.0.0.231"),
        ("the heartbeat group", "224.0.0.233"),
        ("mDNS", "224.0.0.251"),
        ("PTP", "224.0.1.129"),
        ("PTP domains 1-3", "224.0.1.132"),
        ("a multicast audio flow", "239.255.12.34"),
    ] {
        let a = ipv4(addr);
        assert!(accepts(&linux, &a), "dante-leg.nft drops {what} ({addr})");
        assert!(
            accepts(&windows, &a),
            "dante-leg.ps1 blocks {what} ({addr})"
        );
    }
    for other in ["224.0.1.1", "230.1.2.3", "240.0.0.1"] {
        let a = ipv4(other);
        assert!(
            !accepts(&linux, &a) && !accepts(&windows, &a),
            "{other} is no Dante group"
        );
    }
}

const NOTRACK: &str = include_str!("../../../../tools/linux/dante-leg-notrack.nft");

/// The statements of the nft chain `name` in `file`, comments and blank
/// lines dropped, as written.
fn nft_chain(file: &str, name: &str) -> Vec<String> {
    let start = file
        .find(&format!("chain {name} {{"))
        .unwrap_or_else(|| panic!("no chain {name}"));
    let body = &file[start + format!("chain {name} {{").len()..];
    let body = &body[..body.find('}').expect("the chain's end")];
    body.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect()
}

/// Every non-comment line of the notrack file outside its two chain
/// bodies: the table, its idempotent delete, the table's definition and
/// its closing brace, nothing else (no include, no define, no added rule).
#[test]
fn the_notrack_ruleset_is_one_idempotent_table_with_no_include() {
    let mut outside = Vec::new();
    let mut in_chain = false;
    for line in NOTRACK.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with("chain ") {
            in_chain = true;
        } else if in_chain && line == "}" {
            in_chain = false;
        } else if !in_chain {
            outside.push(line);
        }
    }
    assert_eq!(
        outside,
        [
            "table inet dstack_dante_leg_notrack",
            "delete table inet dstack_dante_leg_notrack",
            "table inet dstack_dante_leg_notrack {",
            "}",
        ],
        "create, delete, then define the one table, so a reload replaces it"
    );
    assert_eq!(
        NOTRACK
            .lines()
            .filter(|l| l.trim().starts_with("chain "))
            .count(),
        2,
        "raw_pre and raw_out only"
    );
    // The main filter keeps no raw chain: the notrack table is loaded only
    // on a PC with no NAT and no other stateful firewall.
    assert!(!NFT.contains("notrack"), "dante-leg.nft stays NAT-safe");
    assert!(!NFT.contains("priority raw"));
}

/// Both chains run before conntrack and untrack exactly the packets not
/// on the leg: everything on the leg stays tracked for dante-leg.nft's
/// `ct state` rules.
#[test]
fn the_notrack_chains_exempt_exactly_the_non_leg_interfaces() {
    assert_eq!(
        nft_chain(NOTRACK, "raw_pre"),
        [
            "type filter hook prerouting priority raw; policy accept;",
            "iifname != $dante_leg notrack",
        ]
    );
    assert_eq!(
        nft_chain(NOTRACK, "raw_out"),
        [
            "type filter hook output priority raw; policy accept;",
            "oifname != $dante_leg notrack",
        ]
    );
    // The leg's name is the same variable the main filter tests.
    assert!(NFT.contains("iifname != $dante_leg accept"));
    assert!(NFT.contains("oifname != $dante_leg accept"));
}

const MDNS_CAP: &str = include_str!("../../../../tools/linux/dante-mdns-cap.nft");

/// The rule lines of `file` that cap a rate, as written (indent included;
/// comments that name the rule left out).
fn rate_caps(file: &str) -> Vec<&str> {
    file.lines()
        .filter(|l| !l.trim_start().starts_with('#') && l.contains("limit rate over"))
        .collect()
}

/// The one-leg cap file (#288) carries dante-leg.nft's two mDNS caps byte
/// for byte, in the same order, so the caps cannot drift apart.
#[test]
fn the_mdns_cap_ruleset_carries_the_dante_leg_caps_byte_for_byte() {
    let leg = rate_caps(NFT);
    assert_eq!(
        leg.len(),
        2,
        "dante-leg.nft: the query cap and the 50/s cap"
    );
    assert_eq!(rate_caps(MDNS_CAP), leg);
}

/// The one-leg cap file is one idempotent table with one output chain,
/// policy accept, holding only the two caps: no input chain, no other
/// drop, no interface to name, so it never cuts a one-leg PC's LAN.
#[test]
fn the_mdns_cap_ruleset_is_one_table_of_the_two_caps_only() {
    let mut outside = Vec::new();
    let mut in_chain = false;
    for line in MDNS_CAP.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with("chain ") {
            in_chain = true;
        } else if in_chain && line == "}" {
            in_chain = false;
        } else if !in_chain {
            outside.push(line);
        }
    }
    assert_eq!(
        outside,
        [
            "table inet dstack_mdns_cap",
            "delete table inet dstack_mdns_cap",
            "table inet dstack_mdns_cap {",
            "}",
        ],
        "create, delete, then define the one table, so a reload replaces it"
    );
    assert_eq!(
        MDNS_CAP
            .lines()
            .filter(|l| l.trim().starts_with("chain "))
            .count(),
        1,
        "the output chain only"
    );
    let mut want = vec!["type filter hook output priority filter; policy accept;".to_string()];
    want.extend(rate_caps(NFT).iter().map(|l| l.trim().to_string()));
    assert_eq!(nft_chain(MDNS_CAP, "out"), want);
    assert!(!MDNS_CAP.contains("$dante_leg"), "no interface to name");
}
