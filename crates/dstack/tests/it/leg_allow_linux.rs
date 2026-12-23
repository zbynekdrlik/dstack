// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #629: the Linux per-program filter of the Dante leg is three
//! files that must agree (`tools/linux/dante-leg-allow.nft`, `dleg.slice`,
//! `dstack-leg-allow@.service`): the loader hands the rules the slice they
//! ask for, follows both slices (a stopped one takes the cgroup's ID the
//! rules hold with it) and never gives up on a failed load. How the rules
//! act on real packets is `tools/linux/tests/dante-leg.test.sh`'s.

const NFT: &str = include_str!("../../../../tools/linux/dante-leg-allow.nft");
const SLICE: &str = include_str!("../../../../tools/linux/dleg.slice");
const UNIT: &str = include_str!("../../../../tools/linux/dstack-leg-allow@.service");

/// The values of `key` in a unit file, in order.
fn values<'a>(unit: &'a str, key: &str) -> Vec<&'a str> {
    unit.lines()
        .filter_map(|l| l.strip_prefix(key)?.strip_prefix('='))
        .collect()
}

/// The desktop user's slice from the root of the cgroup tree.
const USER_SLICE: &str = "user.slice/user-%i.slice/user@%i.service/dleg.slice";

#[test]
fn the_loader_hands_the_rules_the_slices_they_name() {
    let rules: Vec<&str> = NFT
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("socket cgroupv2"))
        .collect();
    assert_eq!(
        rules,
        [
            "socket cgroupv2 level 1 \"dleg.slice\" accept",
            "socket cgroupv2 level 4 $dleg_user accept"
        ]
    );
    assert_eq!(USER_SLICE.split('/').count(), 4, "the rule's level");
    assert_eq!(
        values(UNIT, "ExecStart"),
        [format!(
            "/usr/sbin/nft -D dante_leg=${{DANTE_LEG}} -D 'dleg_user=\"{USER_SLICE}\"' -f /etc/dstack/dante-leg-allow.nft"
        )]
    );
}

#[test]
fn the_loader_follows_both_slices_and_never_gives_up() {
    assert_eq!(values(UNIT, "BindsTo"), ["dleg.slice user@%i.service"]);
    let after = values(UNIT, "After");
    assert!(
        after[0].starts_with("dleg.slice user@%i.service"),
        "{after:?}"
    );
    assert_eq!(
        values(UNIT, "WantedBy"),
        ["user@%i.service dleg.slice nftables.service"]
    );
    assert_eq!(values(UNIT, "StartLimitIntervalSec"), ["0"]);
    assert_eq!(values(UNIT, "Restart"), ["on-failure"]);
    // Stopped, it takes away its own table only.
    assert_eq!(
        values(UNIT, "ExecStop"),
        ["-/usr/sbin/nft delete table inet dstack_dante_allow"]
    );
    assert!(NFT.lines().any(|l| l == "table inet dstack_dante_allow {"));
    // Started by itself at the managers' start, so it outlives every
    // service in it.
    assert_eq!(values(SLICE, "WantedBy"), ["basic.target"]);
    assert_eq!(values(SLICE, "Before"), ["basic.target"]);
    // nftables.service flushes every table at its stop and its reload.
    assert_eq!(values(UNIT, "PartOf"), ["nftables.service"]);
    assert_eq!(values(UNIT, "ReloadPropagatedFrom"), ["nftables.service"]);
    assert_eq!(values(UNIT, "ExecReload"), values(UNIT, "ExecStart"));
}

#[test]
fn the_rules_refuse_last_and_only_on_the_leg() {
    let body: Vec<&str> = NFT
        .lines()
        .map(str::trim)
        .skip_while(|l| !l.starts_with("chain out"))
        .skip(1)
        .take_while(|l| *l != "}")
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    assert_eq!(
        body[..2],
        [
            "type filter hook output priority filter; policy accept;",
            "oifname != $dante_leg accept"
        ]
    );
    assert_eq!(body.last(), Some(&"counter drop"));
}
