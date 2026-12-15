// SPDX-License-Identifier: MIT OR Apache-2.0

//! The machine a rig service runs on (contract §2, dstack #602): its rig
//! name and its IPv4 addresses on the rig's networks.
//!
//! On a box mediabox sets up the identity file [`MEDIABOX_FILE`] (written by
//! root: `{name, venue, addresses}`) is the source and wins; elsewhere the
//! service's own config gives the name (`--machine`) and the addresses are
//! the PC's own. The name is never derived from the hostname: the rig name
//! and the OS hostname differ (`cam2` on a box called `camera-box`).

use std::net::Ipv4Addr;

use serde::Deserialize;
use serde_json::{Value, json};

/// The identity file mediabox writes on every box it sets up.
pub const MEDIABOX_FILE: &str = "/etc/mediabox/machine.json";

/// A machine's identity for the status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    pub name: String,
    pub addresses: Vec<Ipv4Addr>,
}

#[derive(Deserialize)]
struct File {
    name: String,
    #[serde(default)]
    addresses: Vec<String>,
}

impl Machine {
    /// `{name, addresses}` as the status carries it.
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "addresses": self.addresses.iter().map(ToString::to_string).collect::<Vec<_>>(),
        })
    }
}

/// The addresses a machine reports: every IPv4 but loopback, link-local
/// (169.254/16), unspecified and broadcast, each once, in order.
pub fn rig_addresses(ips: &[Ipv4Addr]) -> Vec<Ipv4Addr> {
    let mut out: Vec<Ipv4Addr> = ips
        .iter()
        .copied()
        .filter(|ip| {
            !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified() && !ip.is_broadcast()
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The machine from the identity file's text (`file`, when the file is
/// there), else from the configured name and the PC's addresses `ips`.
/// `Ok(None)` when neither gives a name. A file that is there but not
/// valid is an error, never a silent fall back to the config: two
/// services on one box would then name it differently.
pub fn resolve(
    file: Option<&str>,
    configured: Option<&str>,
    ips: &[Ipv4Addr],
) -> Result<Option<Machine>, String> {
    if let Some(text) = file {
        let f: File = serde_json::from_str(text)
            .map_err(|e| format!("{MEDIABOX_FILE}: not a machine identity ({e})"))?;
        let name = f.name.trim();
        if name.is_empty() {
            return Err(format!("{MEDIABOX_FILE}: the name is empty"));
        }
        let mut addresses = Vec::with_capacity(f.addresses.len());
        for a in &f.addresses {
            let ip: Ipv4Addr = a
                .parse()
                .map_err(|_| format!("{MEDIABOX_FILE}: {a:?} is not an IPv4 address"))?;
            addresses.push(ip);
        }
        return Ok(Some(Machine {
            name: name.to_string(),
            addresses: rig_addresses(&addresses),
        }));
    }
    match configured.map(str::trim) {
        Some(name) if !name.is_empty() => Ok(Some(Machine {
            name: name.to_string(),
            addresses: rig_addresses(ips),
        })),
        _ => Ok(None),
    }
}

/// Interface name prefixes that are never a rig network (any case): a
/// container or VM bridge, a VPN (Tailscale, WireGuard, ZeroTier), WSL's
/// and Hyper-V's virtual adapters.
pub const VIRTUAL_PREFIXES: [&str; 14] = [
    "docker",
    "br-",
    "veth",
    "virbr",
    "vethernet",
    "tailscale",
    "wg",
    "zt",
    "tun",
    "lxc",
    "lxd",
    "podman",
    "vmnet",
    "vboxnet",
];

/// The PC's addresses on its rig networks, from `(interface name, address)`
/// pairs: an interface whose name starts with a [`VIRTUAL_PREFIXES`] entry
/// and the shared address space 100.64/10 (Tailscale's) are left out, then
/// [`rig_addresses`].
pub fn rig_addresses_of(ifaces: &[(String, Ipv4Addr)]) -> Vec<Ipv4Addr> {
    let ips: Vec<Ipv4Addr> = ifaces
        .iter()
        .filter(|(name, ip)| {
            let name = name.to_ascii_lowercase();
            let cgnat = ip.octets()[0] == 100 && (ip.octets()[1] & 0xc0) == 64;
            !cgnat && !VIRTUAL_PREFIXES.iter().any(|p| name.starts_with(p))
        })
        .map(|(_, ip)| *ip)
        .collect();
    rig_addresses(&ips)
}

/// The machine on this PC: [`MEDIABOX_FILE`] when it is there (Linux),
/// else `configured` with the PC's rig addresses.
pub fn this_machine(configured: Option<&str>) -> Result<Option<Machine>, String> {
    this_machine_from(std::path::Path::new(MEDIABOX_FILE), configured)
}

/// [`this_machine`] with the identity file at `file`.
pub fn this_machine_from(
    file: &std::path::Path,
    configured: Option<&str>,
) -> Result<Option<Machine>, String> {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    let ifaces: Vec<(String, Ipv4Addr)> = if_addrs::get_if_addrs()
        .map_err(|e| format!("the PC's addresses: {e}"))?
        .into_iter()
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(v4) => Some((i.name, v4.ip)),
            if_addrs::IfAddr::V6(_) => None,
        })
        .collect();
    let ips = rig_addresses_of(&ifaces);
    resolve(text.as_deref(), configured, &ips)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> Ipv4Addr {
        s.parse().unwrap()
    }

    #[test]
    fn rig_addresses_leave_out_loopback_link_local_unspecified_and_broadcast() {
        let got = rig_addresses(&[
            ip("127.0.0.1"),
            ip("10.77.7.32"),
            ip("169.254.10.1"),
            ip("0.0.0.0"),
            ip("255.255.255.255"),
            ip("10.77.8.40"),
            ip("10.77.7.32"),
        ]);
        assert_eq!(got, vec![ip("10.77.7.32"), ip("10.77.8.40")]);
    }

    #[test]
    fn the_identity_file_wins_over_the_config_and_the_pc_s_addresses() {
        let file = r#"{"name": "cam2", "venue": "snv", "addresses": ["10.77.9.62", "10.77.7.62"]}"#;
        let m = resolve(Some(file), Some("other"), &[ip("192.0.2.1")])
            .unwrap()
            .unwrap();
        assert_eq!(m.name, "cam2");
        assert_eq!(m.addresses, vec![ip("10.77.7.62"), ip("10.77.9.62")]);
    }

    #[test]
    fn without_the_file_the_configured_name_takes_the_pc_s_addresses() {
        let m = resolve(
            None,
            Some(" mbc-snv "),
            &[ip("127.0.0.1"), ip("10.77.7.32")],
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            m,
            Machine {
                name: "mbc-snv".into(),
                addresses: vec![ip("10.77.7.32")],
            }
        );
    }

    #[test]
    fn no_file_and_no_name_is_no_machine() {
        assert_eq!(resolve(None, None, &[ip("10.0.0.1")]).unwrap(), None);
        assert_eq!(resolve(None, Some("  "), &[ip("10.0.0.1")]).unwrap(), None);
    }

    #[test]
    fn a_bad_identity_file_is_an_error_never_a_fall_back() {
        for (text, says) in [
            ("not json", "not a machine identity"),
            (r#"{"name": "  "}"#, "the name is empty"),
            (
                r#"{"name": "cam2", "addresses": ["10.1.1"]}"#,
                "is not an IPv4 address",
            ),
        ] {
            let e = resolve(Some(text), Some("mbc-snv"), &[]).unwrap_err();
            assert!(e.contains(says), "{text}: {e}");
            assert!(e.starts_with(MEDIABOX_FILE), "{e}");
        }
    }

    #[test]
    fn a_file_without_addresses_reports_none() {
        let m = resolve(Some(r#"{"name": "cam2"}"#), None, &[ip("10.0.0.1")])
            .unwrap()
            .unwrap();
        assert!(m.addresses.is_empty());
    }

    #[test]
    fn this_pc_s_machine_is_the_file_s_or_the_configured_name() {
        let dir = tempfile::tempdir().unwrap();
        let none = dir.path().join("machine.json");
        let m = this_machine_from(&none, Some("test-pc")).unwrap().unwrap();
        assert_eq!(m.name, "test-pc");
        assert!(m.addresses.iter().all(|a| !a.is_loopback()), "{m:?}");
        assert_eq!(this_machine_from(&none, None).unwrap(), None);
        std::fs::write(&none, r#"{"name": "cam2", "addresses": ["10.77.9.62"]}"#).unwrap();
        let m = this_machine_from(&none, Some("test-pc")).unwrap().unwrap();
        assert_eq!(m.name, "cam2");
        assert_eq!(m.addresses, vec![ip("10.77.9.62")]);
        // A folder where the file should be is an error, never the config.
        let e = this_machine_from(dir.path(), Some("test-pc")).unwrap_err();
        assert!(e.starts_with(&dir.path().display().to_string()), "{e}");
    }

    #[test]
    fn a_named_pc_always_has_a_machine() {
        // The identity file's or the configured name: a machine either way.
        assert!(this_machine(Some("test-pc")).unwrap().is_some());
    }

    #[test]
    fn virtual_interfaces_and_tailscale_s_range_are_no_rig_network() {
        let ifaces: Vec<(String, Ipv4Addr)> = [
            ("enp5s0f1.70", "10.77.7.40"),
            ("Ethernet 3", "10.77.7.32"),
            ("docker0", "172.17.0.1"),
            ("br-1a2b", "172.18.0.1"),
            ("vethab12", "172.19.0.1"),
            ("virbr0", "192.168.122.1"),
            ("vEthernet (WSL)", "172.20.0.1"),
            ("tailscale0", "100.104.8.125"),
            ("Tailscale", "100.82.64.27"),
            ("wg0", "10.200.0.1"),
            ("zt0", "10.147.17.1"),
            ("tun0", "10.8.0.1"),
            ("lxcbr0", "10.0.3.1"),
            ("lxdbr0", "10.0.4.1"),
            ("podman0", "10.88.0.1"),
            ("vmnet8", "192.168.200.1"),
            ("vboxnet0", "192.168.56.1"),
            ("Ethernet 9", "100.64.0.1"),
            ("Ethernet 8", "100.127.255.254"),
            ("Ethernet 7", "100.128.0.1"),
            ("Ethernet 6", "100.63.255.255"),
            ("lo", "127.0.0.1"),
        ]
        .iter()
        .map(|(n, a)| (n.to_string(), ip(a)))
        .collect();
        assert_eq!(
            rig_addresses_of(&ifaces),
            vec![
                ip("10.77.7.32"),
                ip("10.77.7.40"),
                ip("100.63.255.255"),
                ip("100.128.0.1")
            ]
        );
    }

    #[test]
    fn the_status_form_is_name_and_dotted_addresses() {
        let m = Machine {
            name: "mbc-snv".into(),
            addresses: vec![ip("10.77.7.32"), ip("10.77.8.40")],
        };
        assert_eq!(
            m.to_json(),
            json!({"name": "mbc-snv", "addresses": ["10.77.7.32", "10.77.8.40"]})
        );
    }
}
