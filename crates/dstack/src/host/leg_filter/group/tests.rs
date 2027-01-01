// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use super::*;

const PS1: &str = include_str!("../../../../../../tools/windows/dante-leg.ps1");

/// The adapter of the samples (a PC's real GUID replaced).
pub(crate) const ADAPTER: &str = "{00000000-1111-2222-3333-444444444444}";

/// The group as read on a PC with dante-leg.ps1 v0.6.300 installed
/// (17.12.2026, `Get-ItemProperty` of the rules' key; its adapter's GUID
/// replaced by [`ADAPTER`], nothing else changed), its rule `UDP out, from
/// Dante's ports` as read on songs-snv on 1.1.2027 with dstack #744's local
/// ports.
pub(crate) const STORE: [&str; 12] = [
    "v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=6|LPort2_10=1-21|LPort2_10=23-8091|LPort2_10=8093-8897|LPort2_10=8899-65535|IF={00000000-1111-2222-3333-444444444444}|Name=dstack Dante leg: TCP in|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=Out|Protocol=6|RPort2_10=1-21|RPort2_10=23-8091|RPort2_10=8093-65535|IF={00000000-1111-2222-3333-444444444444}|Name=dstack Dante leg: TCP out|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=17|LPort2_10=1-318|LPort2_10=321-4320|LPort2_10=4322-4439|LPort2_10=4487-5352|LPort2_10=5354-8699|LPort2_10=8709-8799|LPort2_10=8832-14335|LPort2_10=14592-29799|LPort2_10=31880-49151|LA4=0.0.0.0-223.255.255.255|LA4=224.0.1.0-224.0.1.128|LA4=224.0.1.133-238.255.255.255|LA4=240.0.0.0-255.255.255.255|IF={00000000-1111-2222-3333-444444444444}|Name=dstack Dante leg: UDP in|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=17|LPort2_10=49152-65535|RPort2_10=1-5352|RPort2_10=5354-65535|LA4=0.0.0.0-223.255.255.255|LA4=224.0.1.0-224.0.1.128|LA4=224.0.1.133-238.255.255.255|LA4=240.0.0.0-255.255.255.255|IF={00000000-1111-2222-3333-444444444444}|Name=dstack Dante leg: UDP in, ephemeral ports|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=Out|Protocol=17|LPort2_10=1-318|LPort2_10=321-4320|LPort2_10=4322-4439|LPort2_10=4487-5352|LPort2_10=5354-8699|LPort2_10=8709-8799|LPort2_10=8832-14335|LPort2_10=14592-29799|LPort2_10=31880-65535|RPort2_10=1-318|RPort2_10=321-4320|RPort2_10=4322-4439|RPort2_10=4487-5352|RPort2_10=5354-8699|RPort2_10=8709-8799|RPort2_10=8832-14335|RPort2_10=14592-29799|RPort2_10=31880-65535|IF={00000000-1111-2222-3333-444444444444}|Name=dstack Dante leg: UDP out|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=Out|Protocol=17|LPort2_10=319-320|LPort=4321|LPort2_10=4440-4486|LPort=5353|LPort2_10=8700-8708|LPort2_10=8800-8831|RPort2_10=1-318|RPort2_10=321-4320|RPort2_10=4322-4439|RPort2_10=4487-5352|RPort2_10=5354-8699|RPort2_10=8709-8799|RPort2_10=8832-14335|RPort2_10=14592-29799|RPort2_10=31880-32767|IF={00000000-1111-2222-3333-444444444444}|Name=dstack Dante leg: UDP out, from Dante's ports|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=17|IF={00000000-1111-2222-3333-444444444444}|App=%SystemRoot%\\System32\\svchost.exe|Name=dstack Dante leg: svchost.exe UDP inbound|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=Out|Protocol=17|IF={00000000-1111-2222-3333-444444444444}|App=%SystemRoot%\\System32\\svchost.exe|Name=dstack Dante leg: svchost.exe UDP outbound|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=17|IF={00000000-1111-2222-3333-444444444444}|App=%ProgramFiles%\\Bonjour\\mDNSResponder.exe|Name=dstack Dante leg: mDNSResponder.exe UDP inbound|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=Out|Protocol=17|IF={00000000-1111-2222-3333-444444444444}|App=%ProgramFiles%\\Bonjour\\mDNSResponder.exe|Name=dstack Dante leg: mDNSResponder.exe UDP outbound|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=17|IF={00000000-1111-2222-3333-444444444444}|App=%ProgramFiles(x86)%\\Bonjour\\mDNSResponder.exe|Name=dstack Dante leg: mDNSResponder.exe (x86) UDP inbound|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=Out|Protocol=17|IF={00000000-1111-2222-3333-444444444444}|App=%ProgramFiles(x86)%\\Bonjour\\mDNSResponder.exe|Name=dstack Dante leg: mDNSResponder.exe (x86) UDP outbound|EmbedCtxt=dstack Dante leg|",
];

/// That rule as every dante-leg.ps1 before dstack #744 installed it: audio to
/// a receiver's port past 14591 was dropped.
const AUDIO_HELD: &str = "v2.33|Action=Block|Active=TRUE|Dir=Out|Protocol=17|LPort2_10=319-320|LPort=4321|LPort2_10=4440-4486|LPort=5353|LPort2_10=8700-8708|LPort2_10=8800-8831|LPort2_10=14336-14591|LPort2_10=29800-31879|RPort2_10=1-318|RPort2_10=321-4320|RPort2_10=4322-4439|RPort2_10=4487-5352|RPort2_10=5354-8699|RPort2_10=8709-8799|RPort2_10=8832-14335|RPort2_10=14592-29799|RPort2_10=31880-32767|IF={00000000-1111-2222-3333-444444444444}|Name=dstack Dante leg: UDP out, from Dante's ports|EmbedCtxt=dstack Dante leg|";

/// The group as read on a PC with dante-leg.ps1 v0.6.306 installed
/// (18.12.2026, `Get-ItemProperty` of the rules' key; its adapter's GUID
/// replaced by [`ADAPTER`], nothing else changed). Against [`STORE`], the
/// four rules that left out Bome Network's 37000 (TCP in, TCP out, UDP in,
/// UDP out) are split around it: the owner's 18.12.2026 ruling (#627) took
/// that hole out again, so a PC still holding this group reads open until
/// it re-installs.
pub(crate) const STORE_0_6_306: [&str; 12] = [
    "v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=6|LPort2_10=1-21|LPort2_10=23-8091|LPort2_10=8093-8897|LPort2_10=8899-36999|LPort2_10=37001-65535|IF={00000000-1111-2222-3333-444444444444}|Name=dstack Dante leg: TCP in|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=Out|Protocol=6|RPort2_10=1-21|RPort2_10=23-8091|RPort2_10=8093-36999|RPort2_10=37001-65535|IF={00000000-1111-2222-3333-444444444444}|Name=dstack Dante leg: TCP out|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=17|LPort2_10=1-318|LPort2_10=321-4320|LPort2_10=4322-4439|LPort2_10=4487-5352|LPort2_10=5354-8699|LPort2_10=8709-8799|LPort2_10=8832-14335|LPort2_10=14592-29799|LPort2_10=31880-36999|LPort2_10=37001-49151|LA4=0.0.0.0-223.255.255.255|LA4=224.0.1.0-224.0.1.128|LA4=224.0.1.133-238.255.255.255|LA4=240.0.0.0-255.255.255.255|IF={00000000-1111-2222-3333-444444444444}|Name=dstack Dante leg: UDP in|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=17|LPort2_10=49152-65535|RPort2_10=1-5352|RPort2_10=5354-65535|LA4=0.0.0.0-223.255.255.255|LA4=224.0.1.0-224.0.1.128|LA4=224.0.1.133-238.255.255.255|LA4=240.0.0.0-255.255.255.255|IF={00000000-1111-2222-3333-444444444444}|Name=dstack Dante leg: UDP in, ephemeral ports|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=Out|Protocol=17|LPort2_10=1-318|LPort2_10=321-4320|LPort2_10=4322-4439|LPort2_10=4487-5352|LPort2_10=5354-8699|LPort2_10=8709-8799|LPort2_10=8832-14335|LPort2_10=14592-29799|LPort2_10=31880-65535|RPort2_10=1-318|RPort2_10=321-4320|RPort2_10=4322-4439|RPort2_10=4487-5352|RPort2_10=5354-8699|RPort2_10=8709-8799|RPort2_10=8832-14335|RPort2_10=14592-29799|RPort2_10=31880-36999|RPort2_10=37001-65535|IF={00000000-1111-2222-3333-444444444444}|Name=dstack Dante leg: UDP out|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=Out|Protocol=17|LPort2_10=319-320|LPort=4321|LPort2_10=4440-4486|LPort=5353|LPort2_10=8700-8708|LPort2_10=8800-8831|LPort2_10=14336-14591|LPort2_10=29800-31879|RPort2_10=1-318|RPort2_10=321-4320|RPort2_10=4322-4439|RPort2_10=4487-5352|RPort2_10=5354-8699|RPort2_10=8709-8799|RPort2_10=8832-14335|RPort2_10=14592-29799|RPort2_10=31880-32767|IF={00000000-1111-2222-3333-444444444444}|Name=dstack Dante leg: UDP out, from Dante's ports|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=17|IF={00000000-1111-2222-3333-444444444444}|App=%SystemRoot%\\System32\\svchost.exe|Name=dstack Dante leg: svchost.exe UDP inbound|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=Out|Protocol=17|IF={00000000-1111-2222-3333-444444444444}|App=%SystemRoot%\\System32\\svchost.exe|Name=dstack Dante leg: svchost.exe UDP outbound|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=17|IF={00000000-1111-2222-3333-444444444444}|App=%ProgramFiles%\\Bonjour\\mDNSResponder.exe|Name=dstack Dante leg: mDNSResponder.exe UDP inbound|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=Out|Protocol=17|IF={00000000-1111-2222-3333-444444444444}|App=%ProgramFiles%\\Bonjour\\mDNSResponder.exe|Name=dstack Dante leg: mDNSResponder.exe UDP outbound|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=In|Protocol=17|IF={00000000-1111-2222-3333-444444444444}|App=%ProgramFiles(x86)%\\Bonjour\\mDNSResponder.exe|Name=dstack Dante leg: mDNSResponder.exe (x86) UDP inbound|EmbedCtxt=dstack Dante leg|",
    "v2.33|Action=Block|Active=TRUE|Dir=Out|Protocol=17|IF={00000000-1111-2222-3333-444444444444}|App=%ProgramFiles(x86)%\\Bonjour\\mDNSResponder.exe|Name=dstack Dante leg: mDNSResponder.exe (x86) UDP outbound|EmbedCtxt=dstack Dante leg|",
];

/// Two rules of Windows' own from the same store (disabled), which the
/// check passes over.
const OTHERS: [&str; 2] = [
    "v2.33|Action=Allow|Active=FALSE|Dir=Out|Protocol=6|Profile=Public|RPort=2869|RA4=LocalSubnet|RA6=LocalSubnet|App=%SystemRoot%\\system32\\svchost.exe|Svc=fdphost|Name=@FirewallAPI.dll,-32765|Desc=@FirewallAPI.dll,-32768|EmbedCtxt=@FirewallAPI.dll,-32752|",
    "v2.33|Action=Allow|Active=FALSE|Dir=Out|Protocol=6|Profile=Public|App=%SystemRoot%\\system32\\msra.exe|Name=@FirewallAPI.dll,-33007|Desc=@FirewallAPI.dll,-33010|EmbedCtxt=@FirewallAPI.dll,-33002|",
];

/// Every profile on, as read on that PC (no group policy).
pub(crate) fn profiles_on() -> Vec<Profile> {
    PROFILES
        .iter()
        .map(|&name| Profile {
            name,
            enabled: Some(1),
            ..Profile::default()
        })
        .collect()
}

fn read_with(rules: Vec<String>) -> Result<Read, String> {
    Ok(Read {
        rules,
        profiles: profiles_on(),
    })
}

pub(crate) fn healthy() -> Result<Read, String> {
    read_with(STORE.iter().chain(&OTHERS).map(|s| s.to_string()).collect())
}

/// The store with rule `i` changed by `f`.
fn store_with(i: usize, f: impl Fn(&str) -> String) -> Result<Read, String> {
    read_with(
        STORE
            .iter()
            .enumerate()
            .map(|(k, s)| if k == i { f(s) } else { s.to_string() })
            .collect(),
    )
}

fn verdict_of(read: &Result<Read, String>) -> Verdict {
    look(read, ADAPTER).verdict
}

// ------------------------------------------------------------ the samples

#[test]
fn a_stored_rule_reads_its_fields() {
    let r = parse(STORE[5]).unwrap();
    assert_eq!(r.name, "dstack Dante leg: UDP out, from Dante's ports");
    assert_eq!(r.group, GROUP);
    assert!(r.block && r.active);
    assert_eq!(r.interfaces, [ADAPTER]);
    assert!(r.profiles.is_empty());
    let shape = r.shape.unwrap();
    assert!(!shape.inbound);
    assert_eq!(shape.protocol, 17);
    // A single port (`LPort=4321`) and the ranges (`LPort2_10=`) together.
    assert_eq!(
        shape.local_ports,
        [
            319..=320,
            4321..=4321,
            4440..=4486,
            5353..=5353,
            8700..=8708,
            8800..=8831
        ]
    );
    assert_eq!(shape.remote_ports.last(), Some(&(31880..=32767)));
    assert!(shape.local_addresses.is_empty());
    assert_eq!(shape.program, None);
    let app = parse(STORE[10]).unwrap();
    assert!(app.shape.as_ref().unwrap().inbound);
    assert_eq!(
        app.shape.unwrap().program.as_deref(),
        Some(r"%programfiles(x86)%\bonjour\mdnsresponder.exe")
    );
    let udp_in = parse(STORE[2]).unwrap().shape.unwrap();
    assert_eq!(
        udp_in.local_addresses[0],
        0..=u32::from(Ipv4Addr::new(223, 255, 255, 255))
    );
    assert_eq!(udp_in.local_addresses.len(), 4);
    // A disabled rule, a Windows rule of other conditions.
    let other = parse(OTHERS[0]).unwrap();
    assert!(!other.active && !other.block);
    assert_eq!(other.profiles, ["Public"]);
    assert!(
        other.shape.unwrap_err().contains("RA4=LocalSubnet"),
        "a remote address is no condition of ours"
    );
    // Not a rule.
    assert_eq!(parse(""), None);
    assert_eq!(parse("1"), None);
    assert_eq!(parse("Action=Block|"), None);
    // Conditions no rule of the group carries, each read as such.
    for odd in [
        "Dir=Both",
        "Protocol=TCP",
        "LA4=LocalSubnet",
        "LPort=RPC",
        "RPort=IPHTTPS",
        "RA4=192.0.2.1",
        "Svc=fdphost",
        "Edge=1",
        "junk",
    ] {
        let r = parse(&format!("v2.33|Dir=In|Protocol=17|{odd}|Name=x|")).unwrap();
        assert!(
            r.shape.as_ref().unwrap_err().contains(odd),
            "{odd}: {:?}",
            r.shape
        );
    }
    // A description is no condition.
    let described = parse(&STORE[0].replace("|IF=", "|Desc=x|IF=")).unwrap();
    assert_eq!(described.shape, parse(STORE[0]).unwrap().shape);
    // No direction or protocol: no shape of ours.
    assert!(parse("v2.33|Protocol=17|Name=x|").unwrap().shape.is_err());
    assert!(parse("v2.33|Dir=In|Name=x|").unwrap().shape.is_err());
}

#[test]
fn the_rules_dante_leg_ps1_installs_read_back_as_expected() {
    let stored: Vec<Stored> = STORE.iter().map(|s| parse(s).unwrap()).collect();
    let wanted = expected();
    assert_eq!(wanted.len(), 12);
    for (s, w) in stored.iter().zip(&wanted) {
        assert_eq!(s.name, w.name);
        assert_eq!(s.shape.as_ref().unwrap(), &w.shape, "{}", w.name);
    }
}

/// A PC that still holds the rule from before dstack #744 loses the sound to
/// a receiver whose port lies past 14591, so it reads `open` until it
/// re-installs, and says which rule.
#[test]
fn a_group_that_holds_audio_to_known_ports_is_open() {
    let old = store_with(5, |_| AUDIO_HELD.to_string());
    let got = look(&old, ADAPTER);
    assert_eq!(got.verdict, Verdict::Open);
    assert!(got.why.contains("UDP out, from Dante's ports"), "{got:?}");
}

/// The owner's ruling of 18.12.2026 (#627): the Dante leg carries only
/// Dante, no per-protocol hole. A PC still holding v0.6.306's group (Bome
/// Network's 37000 left out of TCP in, TCP out, UDP in and UDP out) reads
/// `open` until it re-installs: those four rules, and the one dstack #744
/// changed since (`UDP out, from Dante's ports`).
#[test]
fn a_v0_6_306_group_with_bome_network_s_hole_is_open() {
    let wanted = expected();
    for name in ["TCP in", "TCP out", "UDP in", "UDP out"] {
        let r = wanted
            .iter()
            .find(|r| r.name == format!("{GROUP}: {name}"))
            .unwrap_or_else(|| panic!("no rule {name}"));
        let set = if r.shape.inbound {
            &r.shape.local_ports
        } else {
            &r.shape.remote_ports
        };
        assert!(
            set.iter().any(|s| s.contains(&37000)),
            "{name} lets 37000 through"
        );
    }
    let read = read_with(STORE_0_6_306.iter().map(|s| s.to_string()).collect());
    let l = look(&read, ADAPTER);
    assert_eq!(l.verdict, Verdict::Open);
    assert!(l.confirm);
    let problems = rule_problems(read.as_ref().unwrap(), ADAPTER, GROUP);
    let moved: Vec<bool> = STORE_0_6_306
        .iter()
        .map(|s| parse(s).unwrap())
        .zip(&wanted)
        .map(|(o, w)| o.shape.as_ref().unwrap() != &w.shape)
        .collect();
    assert_eq!(
        moved,
        [
            true, true, true, false, true, true, false, false, false, false, false, false
        ]
    );
    assert_eq!(problems.len(), 5, "{problems:?}");
    for name in [
        "TCP in",
        "TCP out",
        "UDP in",
        "UDP out",
        "UDP out, from Dante's ports",
    ] {
        assert!(
            problems
                .iter()
                .any(|p| p.starts_with(&format!("'{GROUP}: {name}'"))),
            "{name}: {problems:?}"
        );
    }
}

#[test]
fn spans_merge_and_complement() {
    assert_eq!(ports(&["5", "1-3", "4", "10-12", "11"]), [1..=5, 10..=12]);
    assert_eq!(ports(&["1-3", "7"]), [1..=3, 7..=7]);
    assert_eq!(
        port_complement(&ports(&["1-21", "23-65535"])),
        [span("22", port).unwrap()]
    );
    assert_eq!(
        port_complement(&Vec::new()),
        [span("1-65535", port).unwrap()]
    );
    assert_eq!(
        port_complement(&ports(&["2-65534"])),
        [1..=1, 65535..=65535]
    );
    assert_eq!(
        port_complement(&ports(&["1-65535"])),
        Vec::<RangeInclusive<u16>>::new()
    );
    assert_eq!(
        address_complement(&["0.0.0.0-9.255.255.255", "11.0.0.0-255.255.255.255"]),
        [span("10.0.0.0-10.255.255.255", ipv4).unwrap()]
    );
    assert_eq!(
        address_complement(&["0.0.0.1-255.255.255.254"]),
        [0..=0, u32::MAX..=u32::MAX]
    );
    assert_eq!(span("9-3", port), None);
    assert_eq!(span("RPC", port), None);
    assert_eq!(span("0", port), None);
    assert_eq!(span("4-4", port), Some(4..=4));
}

// ------------------------------------------------------- pinned to the ps1

/// The list `$script:<name> = @(...)` of dante-leg.ps1, one line.
fn ps1_list(name: &str) -> Vec<String> {
    let head = format!("$script:{name} = @(");
    let line = PS1
        .lines()
        .find(|l| l.trim_start().starts_with(&head))
        .unwrap_or_else(|| panic!("no {head} in dante-leg.ps1"));
    let inner = line.trim().trim_start_matches(&*head).trim_end_matches(')');
    inner
        .split(',')
        .map(|s| s.trim().trim_matches('\'').to_string())
        .collect()
}

/// `$script:MdnsPrograms`, one program a line.
fn ps1_programs() -> Vec<String> {
    let start = PS1
        .find("$script:MdnsPrograms = @(")
        .expect("no MdnsPrograms");
    PS1[start..]
        .lines()
        .skip(1)
        .take_while(|l| l.trim() != ")")
        .map(|l| {
            l.trim()
                .trim_end_matches(',')
                .trim_matches('\'')
                .to_string()
        })
        .collect()
}

#[test]
fn the_sets_are_dante_leg_ps1_s() {
    assert!(PS1.contains(&format!("$script:Group = '{GROUP}'")));
    for (name, ours) in [
        ("DanteUdpPorts", DANTE_UDP_PORTS),
        ("AudioUdpPorts", AUDIO_UDP_PORTS),
        ("DanteGroups", DANTE_GROUPS),
        ("RemoteTcpPorts", REMOTE_TCP_PORTS),
        ("InboundTcpPorts", INBOUND_TCP_PORTS),
        ("EphemeralPorts", EPHEMERAL_PORTS),
        ("MdnsSourcePorts", MDNS_SOURCE_PORTS),
        ("AskerPorts", ASKER_PORTS),
    ] {
        assert_eq!(ps1_list(name), ours, "$script:{name}");
    }
    assert_eq!(ps1_programs(), MDNS_PROGRAMS);
}

/// A rule renamed, added or removed in dante-leg.ps1 fails here until the
/// check's [`expected`] follows.
#[test]
fn the_rule_names_are_dante_leg_ps1_s() {
    // `DisplayName = "..."`, aligned with any number of spaces.
    let names: Vec<&str> = PS1
        .lines()
        .filter_map(|l| l.trim().strip_prefix("DisplayName"))
        .filter_map(|rest| rest.trim_start().strip_prefix('='))
        .map(str::trim_start)
        .collect();
    let head = "\"$($script:Group): ";
    assert!(names.iter().all(|n| n.starts_with(head)), "{names:?}");
    let fixed: Vec<String> = names
        .iter()
        .filter_map(|n| n.strip_prefix(head))
        .filter_map(|rest| rest.strip_suffix('"'))
        .filter(|what| !what.contains('$'))
        .map(|what| format!("{GROUP}: {what}"))
        .collect();
    // The program rules come from one template over MdnsPrograms.
    assert!(PS1.contains("DisplayName = \"$($script:Group): $leaf$where UDP $($dir.ToLower())\""));
    assert!(PS1.contains("$where = if ($program -like '*(x86)*') { ' (x86)' } else { '' }"));
    assert!(PS1.contains("foreach ($dir in 'Inbound', 'Outbound')"));
    assert_eq!(names.len(), fixed.len() + 1);
    let mut ps1_names = fixed;
    for p in ps1_programs() {
        for inbound in [true, false] {
            ps1_names.push(program_rule_name(GROUP, &p, inbound));
        }
    }
    let ours: Vec<String> = expected().into_iter().map(|r| r.name).collect();
    assert_eq!(ours, ps1_names);
}

// ---------------------------------------------------------------- verdicts

#[test]
fn the_installed_group_with_every_profile_on_is_filtered() {
    let l = look(&healthy(), ADAPTER);
    assert_eq!(l.verdict, Verdict::Filtered, "{}", l.why);
    assert!(l.why.contains("12 rules"), "{}", l.why);
    // Filtered is shown at once.
    assert!(!l.confirm);
    // The GUID's case and braces do not matter.
    let bare = look(&healthy(), "00000000-1111-2222-3333-444444444444");
    assert_eq!(bare.verdict, Verdict::Filtered, "{}", bare.why);
    let lower = look(
        &healthy(),
        "{00000000-1111-2222-3333-444444444444}"
            .to_lowercase()
            .as_str(),
    );
    assert_eq!(lower.verdict, Verdict::Filtered);
}

#[test]
fn a_missing_group_is_open() {
    let none = read_with(OTHERS.iter().map(|s| s.to_string()).collect());
    let l = look(&none, ADAPTER);
    assert_eq!(l.verdict, Verdict::Open);
    assert_eq!(l.why, "the group 'dstack Dante leg' is missing (no rule)");
    // Open and unknown wait for the next check to agree.
    assert!(l.confirm);
    assert!(look(&Err("x".to_string()), ADAPTER).confirm);
    assert_eq!(verdict_of(&read_with(Vec::new())), Verdict::Open);
}

#[test]
fn a_partial_group_is_open() {
    let partial = read_with(STORE[..11].iter().map(|s| s.to_string()).collect());
    let l = look(&partial, ADAPTER);
    assert_eq!(l.verdict, Verdict::Open);
    assert!(l.why.contains("holds 11 rules, not 12"), "{}", l.why);
    assert!(l.why.contains("(x86) UDP outbound': 0 rules"), "{}", l.why);
    // A rule twice.
    let mut twice: Vec<String> = STORE.iter().map(|s| s.to_string()).collect();
    twice.push(STORE[0].to_string());
    let l = look(&read_with(twice), ADAPTER);
    assert_eq!(l.verdict, Verdict::Open);
    assert!(l.why.contains("TCP in': 2 rules"), "{}", l.why);
    // A rule's ports narrowed (an old group, or edited by hand).
    let narrowed = store_with(4, |s| {
        s.replace("RPort2_10=31880-65535", "RPort2_10=31880-60000")
    });
    let l = look(&narrowed, ADAPTER);
    assert_eq!(l.verdict, Verdict::Open);
    assert!(
        l.why
            .contains("'dstack Dante leg: UDP out' matches other ports"),
        "{}",
        l.why
    );
    // A condition the script never sets narrows a Block rule.
    let narrowed = store_with(0, |s| s.replace("|IF=", "|RA4=192.0.2.1|IF="));
    let l = look(&narrowed, ADAPTER);
    assert_eq!(l.verdict, Verdict::Open);
    assert!(l.why.contains("RA4=192.0.2.1"), "{}", l.why);
    // Only for one profile.
    let one = store_with(1, |s| s.replace("|IF=", "|Profile=Private|IF="));
    assert!(look(&one, ADAPTER).why.contains("profiles Private only"));
    // An Allow rule of that name.
    let allow = store_with(2, |s| s.replace("Action=Block", "Action=Allow"));
    assert!(look(&allow, ADAPTER).why.contains("not a Block rule"));
    // Another program.
    let app = store_with(7, |s| s.replace("svchost.exe|", "other.exe|"));
    assert!(
        look(&app, ADAPTER)
            .why
            .contains("matches other ports, addresses or programs")
    );
    // A rule of the group's name in another group is not the group's.
    let elsewhere = store_with(8, |s| {
        s.replace("EmbedCtxt=dstack Dante leg", "EmbedCtxt=x")
    });
    assert!(look(&elsewhere, ADAPTER).why.contains("holds 11 rules"));
}

#[test]
fn an_inactive_rule_is_open() {
    let off = store_with(6, |s| s.replace("Active=TRUE", "Active=FALSE"));
    let l = look(&off, ADAPTER);
    assert_eq!(l.verdict, Verdict::Open);
    assert_eq!(
        l.why,
        "'dstack Dante leg: svchost.exe UDP inbound' is disabled"
    );
}

#[test]
fn a_group_on_another_adapter_is_open() {
    let l = look(&healthy(), "{99999999-1111-2222-3333-444444444444}");
    assert_eq!(l.verdict, Verdict::Open);
    assert!(l.why.contains("not on the Dante adapter"), "{}", l.why);
    assert!(l.why.ends_with("; and 9 more"), "{}", l.why);
    // A rule on every adapter is not the script's (it would cut the LAN).
    let every = store_with(3, |s| {
        s.replace("IF={00000000-1111-2222-3333-444444444444}|", "")
    });
    assert!(look(&every, ADAPTER).why.contains("is on every adapter"));
    // A rule on two adapters.
    let two = store_with(3, |s| {
        s.replace("|IF=", "|IF={99999999-1111-2222-3333-444444444444}|IF=")
    });
    assert_eq!(verdict_of(&two), Verdict::Open);
}

#[test]
fn a_profile_that_is_off_is_open() {
    for (i, name) in PROFILES.iter().enumerate() {
        let mut read = healthy().unwrap();
        read.profiles[i].enabled = Some(0);
        let l = look(&Ok(read), ADAPTER);
        assert_eq!(l.verdict, Verdict::Open);
        assert_eq!(l.why, format!("the firewall profile {name} is off"));
    }
    // A group policy wins over the local value, both ways.
    let mut read = healthy().unwrap();
    read.profiles[2].policy_enabled = Some(0);
    assert_eq!(verdict_of(&Ok(read.clone())), Verdict::Open);
    read.profiles[2].enabled = Some(0);
    read.profiles[2].policy_enabled = Some(1);
    assert_eq!(verdict_of(&Ok(read)), Verdict::Filtered);
    // A group policy that leaves out the local rules.
    let mut read = healthy().unwrap();
    read.profiles[0].policy_merge = Some(0);
    assert!(
        look(&Ok(read.clone()), ADAPTER)
            .why
            .contains("ignores the local rules")
    );
    read.profiles[0].policy_merge = Some(1);
    assert_eq!(verdict_of(&Ok(read)), Verdict::Filtered);
    // The profile off on the Dante adapter alone.
    let mut read = healthy().unwrap();
    read.profiles[1].disabled_interfaces = vec![
        "{A6F745B8-EAB0-4C72-BE8A-C126961F0E6D},{00000000-1111-2222-3333-444444444444}".to_string(),
    ];
    let l = look(&Ok(read.clone()), ADAPTER);
    assert_eq!(l.verdict, Verdict::Open);
    assert!(
        l.why.contains("Private is off on the Dante adapter"),
        "{}",
        l.why
    );
    read.profiles[1].disabled_interfaces =
        vec!["{A6F745B8-EAB0-4C72-BE8A-C126961F0E6D}".to_string()];
    assert_eq!(verdict_of(&Ok(read)), Verdict::Filtered);
}

#[test]
fn an_unreadable_store_is_unknown() {
    let l = look(&Err("RegOpenKeyExW failed (5)".to_string()), ADAPTER);
    assert_eq!(l.verdict, Verdict::Unknown);
    assert!(
        l.why
            .contains("could not be read: RegOpenKeyExW failed (5)")
    );
    // A profile's state not there, nothing else wrong.
    let mut read = healthy().unwrap();
    read.profiles[0].enabled = None;
    assert_eq!(verdict_of(&Ok(read.clone())), Verdict::Unknown);
    read.profiles.pop();
    let l = look(&Ok(read.clone()), ADAPTER);
    assert_eq!(l.verdict, Verdict::Unknown);
    assert!(l.why.contains("Public was not read"), "{}", l.why);
    // Something open outweighs what is not known.
    read.rules.remove(0);
    assert_eq!(verdict_of(&Ok(read)), Verdict::Open);
}

#[test]
fn the_private_profile_is_standard_in_the_local_store() {
    assert_eq!(Profile::local_key("Domain"), "DomainProfile");
    assert_eq!(Profile::local_key("Private"), "StandardProfile");
    assert_eq!(Profile::local_key("Public"), "PublicProfile");
}

/// Only the values holding the group's mark are kept by the glue; the
/// mark is in every rule of the group and in no other.
#[test]
fn the_member_mark_picks_the_group_s_values() {
    let mark = member_mark(GROUP);
    assert_eq!(mark, "|EmbedCtxt=dstack Dante leg|");
    assert!(STORE.iter().all(|s| s.contains(&mark)));
    assert!(!OTHERS.iter().any(|s| s.contains(&mark)));
    assert!(!"v2.33|Name=x|EmbedCtxt=dstack Dante leg 2|".contains(&mark));
}

/// The group's rules as installed under another name (dante-leg.ps1's
/// `$script:Group`, the Windows end-to-end test) read with that name.
#[test]
fn a_group_of_another_name_is_read_with_its_name() {
    let name = "dstack-test-leg-1234";
    let renamed: Vec<String> = STORE
        .iter()
        .map(|s| s.replace("dstack Dante leg", name))
        .collect();
    let read = read_with(renamed);
    let l = look_in(&read, ADAPTER, name);
    assert_eq!(l.verdict, Verdict::Filtered, "{}", l.why);
    assert!(l.why.contains(name), "{}", l.why);
    assert_eq!(expected_in(name).len(), 12);
    assert!(
        expected_in(name)
            .iter()
            .all(|r| r.name.starts_with(&format!("{name}: ")))
    );
    // Under the real name the same store has no group.
    assert_eq!(look(&read, ADAPTER).verdict, Verdict::Open);
    // Every rule disabled: twelve lines, one a rule (the end-to-end test's
    // shape), whatever the GUID's case or braces.
    let off: Vec<String> = read
        .as_ref()
        .unwrap()
        .rules
        .iter()
        .map(|s| s.replace("Active=TRUE", "Active=FALSE"))
        .collect();
    let problems = rule_problems(
        &Read {
            rules: off,
            profiles: Vec::new(),
        },
        "00000000-1111-2222-3333-444444444444",
        name,
    );
    let want: Vec<String> = expected_in(name)
        .iter()
        .map(|r| format!("'{}' is disabled", r.name))
        .collect();
    assert_eq!(problems, want);
}
