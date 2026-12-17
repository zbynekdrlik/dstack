// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The leg filter's Windows glue (dstack #609): the firewall's store read
//! from the registry ([`crate::winreg`]) into a [`Read`], and the Dante
//! adapter's GUID from `GetAdaptersAddresses` (the adapter holding the
//! device's address, read each check: a re-created adapter has a new GUID).
//! The decision is [`super::group::look`] (tested on every OS).
//! Windows-only, so outside the mutation gate (`.cargo/mutants.toml`); its
//! Windows test reads the runner's store.

use std::net::Ipv4Addr;

use super::group::{self, PROFILES, Profile, Read};
use super::{Look, Verdict};
use crate::winreg::{HKEY_LOCAL_MACHINE, Key, Value};

/// The local store's policy key.
const POLICY: &str = r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy";
/// A group policy's firewall key.
const GPO: &str = r"SOFTWARE\Policies\Microsoft\WindowsFirewall";

/// The check of the leg holding `ip` ([`super::check`]).
pub fn check(ip: Ipv4Addr) -> Look {
    let adapter = match crate::host::windows::win_nic::of_with_index(ip) {
        Ok((_, _, guid, _, _)) => guid,
        Err(e) => {
            return Look::new(
                Verdict::Unknown,
                format!("the Dante adapter could not be found: {e}"),
            );
        }
    };
    group::look(&read(), &adapter)
}

/// A DWORD among `values`.
fn number(values: &[(String, Value)], name: &str) -> Option<u32> {
    values.iter().find_map(|(n, v)| match v {
        Value::Number(x) if n.eq_ignore_ascii_case(name) => Some(*x),
        _ => None,
    })
}

/// The firewall's rules and profiles as the registry holds them; the
/// Windows error when the rules' or a profile's key cannot be opened.
pub fn read() -> Result<Read, String> {
    let policy = Key::open(HKEY_LOCAL_MACHINE, POLICY)
        .map_err(|e| format!("{POLICY} cannot be opened ({e})"))?;
    let rules = policy
        .values("FirewallRules")
        .map_err(|e| format!("{POLICY}\\FirewallRules cannot be opened ({e})"))?
        .into_iter()
        .filter_map(|(_, v)| match v {
            Value::Text(t) => Some(t),
            Value::Number(_) => None,
        })
        .collect();
    let gpo = Key::open(HKEY_LOCAL_MACHINE, GPO).ok();
    let mut profiles = Vec::with_capacity(PROFILES.len());
    for name in PROFILES {
        let local_key = Profile::local_key(name);
        let local = policy
            .values(&local_key)
            .map_err(|e| format!("{POLICY}\\{local_key} cannot be opened ({e})"))?;
        // A REG_MULTI_SZ (or a single string): `values` leaves out a
        // multi-string, so it is read on its own.
        let path = format!(r"{POLICY}\{local_key}");
        let disabled_interfaces = crate::winreg::read_multi_sz(&path, "DisabledInterfaces")
            .or_else(|| crate::winreg::read_text(&path, "DisabledInterfaces").map(|t| vec![t]))
            .unwrap_or_default();
        // No group policy (the key or this profile's absent): nothing set.
        let policy_values = gpo
            .as_ref()
            .and_then(|k| k.values(&format!("{name}Profile")).ok())
            .unwrap_or_default();
        profiles.push(Profile {
            name,
            enabled: number(&local, "EnableFirewall"),
            disabled_interfaces,
            policy_enabled: number(&policy_values, "EnableFirewall"),
            policy_merge: number(&policy_values, "AllowLocalPolicyMerge"),
        });
    }
    Ok(Read { rules, profiles })
}

#[cfg(test)]
mod tests {
    /// The runner's store reads: every profile's state, and the rules'
    /// key (Windows' own rules at least).
    #[test]
    fn the_store_reads_on_this_pc() {
        let read = super::read().unwrap();
        assert!(read.rules.len() > 10, "{} rules", read.rules.len());
        assert!(
            read.rules
                .iter()
                .filter_map(|r| super::group::parse(r))
                .count()
                > 10
        );
        assert_eq!(read.profiles.len(), 3);
        for p in &read.profiles {
            assert!(p.enabled.is_some(), "{p:?}");
        }
        // The check of loopback's adapter names a verdict without a panic
        // (the group is not on a runner).
        let look = super::check(std::net::Ipv4Addr::LOCALHOST);
        assert_ne!(look.verdict, super::Verdict::Filtered, "{look:?}");
    }
}
