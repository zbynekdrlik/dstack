// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The Windows half of the leg filter's check (dstack #609): the verdict
//! read from the firewall's own store, not from a refused send (Windows
//! Firewall drops a blocked outbound datagram silently, so the Linux probe
//! cannot work there). The group `dstack Dante leg` that
//! `tools/windows/dante-leg.ps1` installs is compared, rule by rule, with
//! the shapes that script makes ([`expected`], from the same sets as the
//! script's, pinned to it by this module's tests), and the firewall
//! profiles are read. No PowerShell and no CIM: a firewall cmdlet costs a
//! process and ~0.7 s of CPU (`.claude/rules/windows-pcs.md`, #312); the
//! device reads the registry in its own process once a minute
//! (`leg_filter/windows.rs`, on the PC watches' tick (dstack #686), never a media thread).
//!
//! Where Windows keeps it (read on a PC with the group, 17.12.2026):
//! - every rule of the local store is one REG_SZ value of
//!   `HKLM\SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\FirewallRules`,
//!   `v2.33|Action=Block|Active=TRUE|Dir=Out|Protocol=17|LPort2_10=1-318|LPort=4321|...|IF={<adapter GUID>}|Name=dstack Dante leg: UDP out|EmbedCtxt=dstack Dante leg|`:
//!   a disabled rule reads `Active=FALSE`, the adapter is its GUID (the
//!   adapter's `InterfaceGuid`, `GetAdaptersAddresses`' `AdapterName`), a
//!   rule for every profile has no `Profile` field, a single port is
//!   `LPort=`, a range `LPort2_10=`;
//! - each profile's `EnableFirewall` (DWORD) and `DisabledInterfaces`
//!   under `...\FirewallPolicy\{Domain,Standard,Public}Profile` (Standard
//!   is the private profile), and a group policy's `EnableFirewall` and
//!   `AllowLocalPolicyMerge` under
//!   `HKLM\SOFTWARE\Policies\Microsoft\WindowsFirewall\{Domain,Private,Public}Profile`,
//!   which win over the local values.
//!
//! The profile the Dante adapter's network is in is not read: like
//! `dante-leg.ps1 -Mode check`, every profile must be on (its network can
//! change category; a profile that is off is reported whichever it is).

use std::net::Ipv4Addr;
use std::ops::RangeInclusive;

use super::{Look, Verdict};

/// The group's name (`$script:Group`), each rule's `EmbedCtxt`.
pub const GROUP: &str = "dstack Dante leg";

/// Dante's UDP ports and the dstack flow range (`$script:DanteUdpPorts`).
pub const DANTE_UDP_PORTS: &[&str] = &[
    "319-320",
    "4321",
    "4440-4486",
    "5353",
    "8700-8708",
    "8800-8831",
    "14336-14591",
    "29800-31879",
];

/// The ranges of [`DANTE_UDP_PORTS`] unicast audio is sent from, each
/// written as it is there, our RX and resend ports with them
/// (`$script:AudioUdpPorts`): what leaves from them goes to whatever port
/// its receiver named (dstack #744).
pub const AUDIO_UDP_PORTS: &[&str] = &["14336-14591", "29800-31879"];

/// Dante's multicast groups (`$script:DanteGroups`).
pub const DANTE_GROUPS: &[&str] = &[
    "224.0.0.0-224.0.0.255",
    "224.0.1.129-224.0.1.132",
    "239.0.0.0-239.255.255.255",
];

/// Remote access on the Dante address, both directions
/// (`$script:RemoteTcpPorts`).
pub const REMOTE_TCP_PORTS: &[&str] = &["22", "8092"];

/// Served on the PC only, TCP in (`$script:InboundTcpPorts`).
pub const INBOUND_TCP_PORTS: &[&str] = &["8898"];

/// The OS's ephemeral ports (`$script:EphemeralPorts`).
pub const EPHEMERAL_PORTS: &[&str] = &["49152-65535"];

/// The remote port whose UDP may reach the ephemeral ports unasked
/// (`$script:MdnsSourcePorts`).
pub const MDNS_SOURCE_PORTS: &[&str] = &["5353"];

/// An asker's ephemeral port (`$script:AskerPorts`).
pub const ASKER_PORTS: &[&str] = &["32768-65535"];

/// The non-Dante programs blocked on the leg (`$script:MdnsPrograms`).
pub const MDNS_PROGRAMS: &[&str] = &[
    r"%SystemRoot%\System32\svchost.exe",
    r"%ProgramFiles%\Bonjour\mDNSResponder.exe",
    r"%ProgramFiles(x86)%\Bonjour\mDNSResponder.exe",
];

/// The firewall profiles, as the group policy names them; the local store
/// names the private one `Standard` ([`Profile::local_key`]).
pub const PROFILES: [&str; 3] = ["Domain", "Private", "Public"];

/// Port spans, sorted and merged; empty: any port.
pub type Ports = Vec<RangeInclusive<u16>>;
/// IPv4 address spans (as numbers), sorted and merged; empty: any.
pub type Addresses = Vec<RangeInclusive<u32>>;

/// What a rule matches: the conditions `dante-leg.ps1` sets and reads back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shape {
    pub inbound: bool,
    /// 6 (TCP) or 17 (UDP).
    pub protocol: u8,
    pub local_ports: Ports,
    pub remote_ports: Ports,
    pub local_addresses: Addresses,
    /// The program's path, lower case; `None`: any program.
    pub program: Option<String>,
}

/// One rule of the group as `dante-leg.ps1` installs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// Its display name, `dstack Dante leg: <what>`.
    pub name: String,
    pub shape: Shape,
}

/// Sorted and merged (touching spans become one).
fn merged<T: Copy + Ord>(
    mut spans: Vec<RangeInclusive<T>>,
    next: impl Fn(T) -> Option<T>,
) -> Vec<RangeInclusive<T>> {
    spans.sort_by_key(|s| (*s.start(), *s.end()));
    let mut out: Vec<RangeInclusive<T>> = Vec::with_capacity(spans.len());
    for s in spans {
        if let Some(last) = out.last_mut() {
            let joins = next(*last.end()).is_none_or(|after| *s.start() <= after);
            if joins {
                *last = *last.start()..=(*last.end()).max(*s.end());
                continue;
            }
        }
        out.push(s);
    }
    out
}

/// `<a>-<b>` or `<a>` as a span, each end read by `parse`; `None` for
/// anything else (a keyword such as `RPC`, a span that ends before it
/// starts).
fn span<T: Copy + Ord>(text: &str, parse: impl Fn(&str) -> Option<T>) -> Option<RangeInclusive<T>> {
    let (a, b) = match text.split_once('-') {
        Some((a, b)) => (parse(a)?, parse(b)?),
        None => {
            let a = parse(text)?;
            (a, a)
        }
    };
    (a <= b).then_some(a..=b)
}

fn port(text: &str) -> Option<u16> {
    text.trim().parse().ok().filter(|&p| p != 0)
}

fn ipv4(text: &str) -> Option<u32> {
    text.trim().parse::<Ipv4Addr>().ok().map(u32::from)
}

/// `list`'s ports (each `<n>` or `<a>-<b>`), sorted and merged.
///
/// # Panics
/// On a list that is not ports (the constants above only).
pub fn ports(list: &[&str]) -> Ports {
    merged(
        list.iter()
            .map(|t| span(t, port).unwrap_or_else(|| panic!("not a port span: {t}")))
            .collect(),
        |p: u16| p.checked_add(1),
    )
}

/// Ports 1-65535 outside `taken` (`Get-PortComplement`).
pub fn port_complement(taken: &Ports) -> Ports {
    let mut out = Vec::new();
    let mut next: u32 = 1;
    for s in merged(taken.clone(), |p: u16| p.checked_add(1)) {
        if u32::from(*s.start()) > next {
            out.push(next as u16..=*s.start() - 1);
        }
        next = next.max(u32::from(*s.end()) + 1);
    }
    if next <= 65535 {
        out.push(next as u16..=65535);
    }
    out
}

/// Every IPv4 address outside `list` (`Get-AddressComplement`).
///
/// # Panics
/// On a list that is not addresses (the constants above only).
pub fn address_complement(list: &[&str]) -> Addresses {
    let taken = merged(
        list.iter()
            .map(|t| span(t, ipv4).unwrap_or_else(|| panic!("not an address span: {t}")))
            .collect(),
        |a: u32| a.checked_add(1),
    );
    let mut out = Vec::new();
    let mut next: u64 = 0;
    for s in taken {
        if u64::from(*s.start()) > next {
            out.push(next as u32..=*s.start() - 1);
        }
        next = next.max(u64::from(*s.end()) + 1);
    }
    if next <= u64::from(u32::MAX) {
        out.push(next as u32..=u32::MAX);
    }
    out
}

/// The display name of the program rule for `program` in one direction
/// (`"$($script:Group): $leaf$where UDP $($dir.ToLower())"`).
fn program_rule_name(group: &str, program: &str, inbound: bool) -> String {
    let leaf = program.rsplit('\\').next().unwrap_or(program);
    let place = if program.contains("(x86)") {
        " (x86)"
    } else {
        ""
    };
    let dir = if inbound { "inbound" } else { "outbound" };
    format!("{group}: {leaf}{place} UDP {dir}")
}

/// The group's rules as `dante-leg.ps1`'s `Get-DanteLegRules` makes them,
/// in its order.
pub fn expected() -> Vec<Rule> {
    expected_in(GROUP)
}

/// [`expected`] for a group of another name (dante-leg.ps1 installs one
/// under `$script:Group`: the Windows end-to-end test's own group).
pub fn expected_in(group: &str) -> Vec<Rule> {
    let dante = ports(DANTE_UDP_PORTS);
    let control: Vec<&str> = DANTE_UDP_PORTS
        .iter()
        .copied()
        .filter(|range| !AUDIO_UDP_PORTS.contains(range))
        .collect();
    let groups_off = address_complement(DANTE_GROUPS);
    let with = |a: &[&str], b: &[&str]| ports(&[a, b].concat());
    let rule = |what: &str, inbound, protocol, lp: Ports, rp: Ports, la: Addresses| Rule {
        name: format!("{group}: {what}"),
        shape: Shape {
            inbound,
            protocol,
            local_ports: lp,
            remote_ports: rp,
            local_addresses: la,
            program: None,
        },
    };
    let mut rules = vec![
        rule(
            "TCP in",
            true,
            6,
            port_complement(&with(REMOTE_TCP_PORTS, INBOUND_TCP_PORTS)),
            Vec::new(),
            Vec::new(),
        ),
        rule(
            "TCP out",
            false,
            6,
            Vec::new(),
            port_complement(&ports(REMOTE_TCP_PORTS)),
            Vec::new(),
        ),
        rule(
            "UDP in",
            true,
            17,
            port_complement(&with(DANTE_UDP_PORTS, EPHEMERAL_PORTS)),
            Vec::new(),
            groups_off.clone(),
        ),
        rule(
            "UDP in, ephemeral ports",
            true,
            17,
            ports(EPHEMERAL_PORTS),
            port_complement(&ports(MDNS_SOURCE_PORTS)),
            groups_off,
        ),
        rule(
            "UDP out",
            false,
            17,
            port_complement(&dante),
            port_complement(&dante),
            Vec::new(),
        ),
        rule(
            "UDP out, from Dante's ports",
            false,
            17,
            ports(&control),
            port_complement(&with(DANTE_UDP_PORTS, ASKER_PORTS)),
            Vec::new(),
        ),
    ];
    for program in MDNS_PROGRAMS {
        for inbound in [true, false] {
            rules.push(Rule {
                name: program_rule_name(group, program, inbound),
                shape: Shape {
                    inbound,
                    protocol: 17,
                    local_ports: Vec::new(),
                    remote_ports: Vec::new(),
                    local_addresses: Vec::new(),
                    program: Some(program.to_lowercase()),
                },
            });
        }
    }
    rules
}

/// A rule of the store as read from its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    /// `Name`.
    pub name: String,
    /// `EmbedCtxt`: the group.
    pub group: String,
    /// `Action=Block`.
    pub block: bool,
    /// `Active=TRUE`: enabled.
    pub active: bool,
    /// `IF`: the adapters' GUIDs, as stored; empty: every adapter.
    pub interfaces: Vec<String>,
    /// `Profile`: empty, every profile.
    pub profiles: Vec<String>,
    /// Its conditions, or the first one that is not a shape of ours (a
    /// keyword port, a remote address, a service...).
    pub shape: Result<Shape, String>,
}

/// The rule a store value holds (`v2.<n>|<key>=<value>|...`); `None` for
/// a value that is no rule.
pub fn parse(value: &str) -> Option<Stored> {
    let mut fields = value.split('|');
    if !fields.next()?.starts_with("v2.") {
        return None;
    }
    let mut stored = Stored {
        name: String::new(),
        group: String::new(),
        block: false,
        active: false,
        interfaces: Vec::new(),
        profiles: Vec::new(),
        shape: Err(String::new()),
    };
    let mut direction = None;
    let mut protocol = None;
    let mut program = None;
    let mut odd = None;
    let (mut lp, mut rp, mut la) = (Vec::new(), Vec::new(), Vec::new());
    for field in fields.filter(|f| !f.is_empty()) {
        let Some((key, v)) = field.split_once('=') else {
            odd.get_or_insert_with(|| format!("'{field}'"));
            continue;
        };
        let mut not_ours = || {
            odd.get_or_insert_with(|| format!("{key}={v}"));
        };
        match key {
            "Action" => stored.block = v == "Block",
            "Active" => stored.active = v == "TRUE",
            "Name" => stored.name = v.to_string(),
            "EmbedCtxt" => stored.group = v.to_string(),
            "IF" => stored.interfaces.push(v.to_string()),
            "Profile" => stored.profiles.push(v.to_string()),
            "Desc" => {}
            "Dir" => match v {
                "In" => direction = Some(true),
                "Out" => direction = Some(false),
                _ => not_ours(),
            },
            "Protocol" => match v.parse::<u8>() {
                Ok(p) => protocol = Some(p),
                Err(_) => not_ours(),
            },
            "App" => program = Some(v.to_lowercase()),
            "LA4" => match span(v, ipv4) {
                Some(s) => la.push(s),
                None => not_ours(),
            },
            k if k.starts_with("LPort") => match span(v, port) {
                Some(s) => lp.push(s),
                None => not_ours(),
            },
            k if k.starts_with("RPort") => match span(v, port) {
                Some(s) => rp.push(s),
                None => not_ours(),
            },
            _ => not_ours(),
        }
    }
    stored.shape = match (odd, direction, protocol) {
        (Some(odd), ..) => Err(format!("a condition dante-leg.ps1 never sets ({odd})")),
        (None, None, _) => Err("no direction".to_string()),
        (None, _, None) => Err("no protocol".to_string()),
        (None, Some(inbound), Some(protocol)) => Ok(Shape {
            inbound,
            protocol,
            local_ports: merged(lp, |p: u16| p.checked_add(1)),
            remote_ports: merged(rp, |p: u16| p.checked_add(1)),
            local_addresses: merged(la, |a: u32| a.checked_add(1)),
            program,
        }),
    };
    Some(stored)
}

/// One firewall profile as read: the local store's values and a group
/// policy's (`None`: the value is not there).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Profile {
    /// [`PROFILES`]' name.
    pub name: &'static str,
    /// The local `EnableFirewall`.
    pub enabled: Option<u32>,
    /// The local `DisabledInterfaces`: the adapters the profile leaves
    /// unfiltered, as stored (GUIDs, one or several in one text).
    pub disabled_interfaces: Vec<String>,
    /// A group policy's `EnableFirewall` (wins over the local one).
    pub policy_enabled: Option<u32>,
    /// A group policy's `AllowLocalPolicyMerge`: 0, the local rules (our
    /// group) are not applied.
    pub policy_merge: Option<u32>,
}

impl Profile {
    /// Its key's name in the local store (`Standard` for the private
    /// profile).
    pub fn local_key(name: &str) -> String {
        let local = if name == "Private" { "Standard" } else { name };
        format!("{local}Profile")
    }
}

/// What the device reads of the firewall once a minute.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Read {
    /// Every REG_SZ value of the rules' key (other rules too: only the
    /// group's are looked at).
    pub rules: Vec<String>,
    /// [`PROFILES`], in that order.
    pub profiles: Vec<Profile>,
}

/// A GUID as compared: no braces, upper case.
fn guid(text: &str) -> String {
    text.trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .to_ascii_uppercase()
}

/// The problems listed at most in a verdict's reason.
const MAX_LISTED: usize = 3;

/// The verdict on the firewall `read` for the Dante adapter whose GUID is
/// `adapter` (`{...}`): `filtered` when the group is exactly
/// [`expected`] (each rule once, enabled, Block, its shape, on that
/// adapter alone, for every profile) and every profile is on for that
/// adapter; `open` when anything of it is not (the reason names it); and
/// `unknown` when the store could not be read (or a profile's state is
/// not there and nothing else is wrong).
pub fn look(read: &Result<Read, String>, adapter: &str) -> Look {
    look_in(read, adapter, GROUP)
}

/// The text a value of `group`'s rules holds (its `EmbedCtxt` field): the
/// glue keeps only the values that hold it, before any parse.
pub fn member_mark(group: &str) -> String {
    format!("|EmbedCtxt={group}|")
}

/// [`look`] for the group `group`. Any verdict but `filtered` is
/// [`Look::confirm`]ed: reported only when the next check agrees (a store
/// read across a reinstall or a rewrite by Windows can read open once).
pub fn look_in(read: &Result<Read, String>, adapter: &str, group: &str) -> Look {
    let look = look_of(read, adapter, group);
    if look.verdict == Verdict::Filtered {
        look
    } else {
        look.confirmed_by_the_next()
    }
}

fn look_of(read: &Result<Read, String>, adapter: &str, group: &str) -> Look {
    let read = match read {
        Ok(read) => read,
        Err(e) => {
            return Look::new(
                Verdict::Unknown,
                format!("the firewall's store could not be read: {e}"),
            );
        }
    };
    let ours = guid(adapter);
    let mut problems = rule_problems(read, &ours, group);
    let mut unknown = Vec::new();
    for name in PROFILES {
        match read.profiles.iter().find(|p| p.name == name) {
            Some(p) => profile_problems(p, &ours, &mut problems, &mut unknown),
            None => unknown.push(format!("the firewall profile {name} was not read")),
        }
    }
    if !problems.is_empty() {
        let more = problems.len().saturating_sub(MAX_LISTED);
        let mut why = problems[..problems.len().min(MAX_LISTED)].join("; ");
        if more > 0 {
            why.push_str(&format!("; and {more} more"));
        }
        return Look::new(Verdict::Open, why);
    }
    if !unknown.is_empty() {
        return Look::new(Verdict::Unknown, unknown.join("; "));
    }
    Look::new(
        Verdict::Filtered,
        format!(
            "the group '{group}' ({} rules) is on the Dante adapter, every firewall profile on",
            expected_in(group).len()
        ),
    )
}

/// The rules of `group` in `read` against [`expected_in`] for the
/// adapter whose GUID is `adapter` (any case, braces or not), one line a
/// problem.
pub fn rule_problems(read: &Read, adapter: &str, group: &str) -> Vec<String> {
    let ours = guid(adapter);
    let rules: Vec<Stored> = read
        .rules
        .iter()
        .filter_map(|v| parse(v))
        .filter(|r| r.group == group)
        .collect();
    let wanted = expected_in(group);
    if rules.is_empty() {
        return vec![format!("the group '{group}' is missing (no rule)")];
    }
    let mut problems = Vec::new();
    if rules.len() != wanted.len() {
        problems.push(format!(
            "the group '{group}' holds {} rules, not {}",
            rules.len(),
            wanted.len()
        ));
    }
    for want in &wanted {
        let found: Vec<&Stored> = rules.iter().filter(|r| r.name == want.name).collect();
        let [r] = found[..] else {
            problems.push(format!(
                "'{}': {} rules with that name",
                want.name,
                found.len()
            ));
            continue;
        };
        if !r.active {
            problems.push(format!("'{}' is disabled", want.name));
        }
        if !r.block {
            problems.push(format!("'{}' is not a Block rule", want.name));
        }
        let on: Vec<String> = r.interfaces.iter().map(|i| guid(i)).collect();
        if on != [ours.as_str()] {
            let on = if on.is_empty() {
                "every adapter".to_string()
            } else {
                on.join(",")
            };
            problems.push(format!(
                "'{}' is on {on}, not on the Dante adapter",
                want.name
            ));
        }
        if !r.profiles.is_empty() {
            problems.push(format!(
                "'{}' holds for the profiles {} only",
                want.name,
                r.profiles.join(",")
            ));
        }
        match &r.shape {
            Ok(shape) if *shape == want.shape => {}
            Ok(_) => problems.push(format!(
                "'{}' matches other ports, addresses or programs than dante-leg.ps1's",
                want.name
            )),
            Err(e) => problems.push(format!("'{}': {e}", want.name)),
        }
    }
    problems
}

/// One profile's problems (`problems`) and what is not known of it
/// (`unknown`).
fn profile_problems(
    p: &Profile,
    ours: &str,
    problems: &mut Vec<String>,
    unknown: &mut Vec<String>,
) {
    match p.policy_enabled.or(p.enabled) {
        Some(0) => problems.push(format!("the firewall profile {} is off", p.name)),
        Some(_) => {}
        None => unknown.push(format!(
            "the firewall profile {}'s state is not in the store",
            p.name
        )),
    }
    if p.policy_merge == Some(0) {
        problems.push(format!(
            "a group policy ignores the local rules (the group) in the firewall profile {}",
            p.name
        ));
    }
    if p.disabled_interfaces.iter().any(|t| {
        t.split(|c: char| c == ',' || c.is_whitespace())
            .any(|one| !one.is_empty() && guid(one) == ours)
    }) {
        problems.push(format!(
            "the firewall profile {} is off on the Dante adapter (DisabledInterfaces)",
            p.name
        ));
    }
}

#[cfg(test)]
pub(crate) mod tests;
