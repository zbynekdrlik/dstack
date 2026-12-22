// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #612: the systemd unit of `dmdns` (`tools/linux/dmdns.service`,
//! a release asset) keeps the lines that make it the PC's always-running
//! mDNS hub: restarted 1 s after any exit with no start limit, no
//! privilege, and nothing that cuts it off the PC's network.

const UNIT: &str = include_str!("../../../../tools/linux/dmdns.service");

/// The unit's `key=value` lines of `[section]`, in order.
fn section(name: &str) -> Vec<(String, String)> {
    let mut inside = false;
    let mut lines = Vec::new();
    for line in UNIT.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            inside = line == format!("[{name}]");
            continue;
        }
        if inside {
            let (k, v) = line.split_once('=').expect("a key=value line");
            lines.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    lines
}

/// The one value of `key` in `[section]` (a key set twice fails).
fn one(name: &str, key: &str) -> Option<String> {
    let found: Vec<String> = section(name)
        .into_iter()
        .filter(|(k, _)| k == key)
        .map(|(_, v)| v)
        .collect();
    assert!(found.len() <= 1, "{key} set {} times", found.len());
    found.into_iter().next()
}

#[test]
fn the_unit_restarts_dmdns_a_second_after_any_exit_for_ever() {
    assert_eq!(one("Service", "Type").as_deref(), Some("simple"));
    assert_eq!(
        one("Service", "ExecStart").as_deref(),
        Some("/usr/local/bin/dmdns --api 0.0.0.0:8712")
    );
    assert_eq!(one("Service", "Restart").as_deref(), Some("always"));
    assert_eq!(one("Service", "RestartSec").as_deref(), Some("1"));
    assert_eq!(one("Unit", "StartLimitIntervalSec").as_deref(), Some("0"));
    assert_eq!(
        one("Install", "WantedBy").as_deref(),
        Some("multi-user.target")
    );
}

#[test]
fn the_unit_runs_without_privilege_and_on_the_pc_s_network() {
    assert_eq!(one("Service", "DynamicUser").as_deref(), Some("yes"));
    assert_eq!(one("Service", "NoNewPrivileges").as_deref(), Some("yes"));
    assert_eq!(one("Service", "CapabilityBoundingSet").as_deref(), Some(""));
    assert_eq!(one("Service", "ProtectSystem").as_deref(), Some("strict"));
    assert_eq!(one("Service", "ProtectHome").as_deref(), Some("yes"));
    // The hub's sockets are the PC's Dante legs (UDP 5353, multicast) and
    // its links loopback TCP; the interface list is read over netlink.
    for cut in ["PrivateNetwork", "IPAddressDeny", "IPAddressAllow", "User"] {
        assert_eq!(one("Service", cut), None, "{cut} set");
    }
    let families = one("Service", "RestrictAddressFamilies").expect("set");
    for family in ["AF_INET", "AF_UNIX", "AF_NETLINK"] {
        assert!(
            families.split_whitespace().any(|f| f == family),
            "{family} not in {families}"
        );
    }
}
