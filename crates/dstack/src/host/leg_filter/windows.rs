// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The leg filter's Windows glue (dstack #609): the firewall's store read
//! from the registry ([`crate::winreg`]) and the Dante adapter's GUID from
//! `GetAdaptersAddresses` (the adapter holding the device's address, read
//! each check: a re-created adapter has a new GUID). What it reads is
//! decided in cross-platform code, tested on every OS: when to read again
//! ([`super::store::Store`]), the values' data and the profiles
//! ([`super::store`]), the verdict ([`super::group::look`]).
//! Windows-only, so outside the mutation gate (`.cargo/mutants.toml`); its
//! Windows tests read the runner's store and install a disabled copy of the
//! group with dante-leg.ps1.
//!
//! A non-elevated process reads it: `BUILTIN\Users` has ReadKey on the
//! rules' and the profiles' keys (checked on a PC, PR #625's review).

use std::net::Ipv4Addr;
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA};

// The pure side's code for "no such key" is Windows' own.
const _: () = assert!(store::NOT_FOUND == ERROR_FILE_NOT_FOUND);

use super::group::{self, GROUP, PROFILES, Profile, Read};
use super::store::{self, ReadError, Stamps, Store, Value};
use super::{Look, Verdict, with_allow};
use crate::host::leg_allow::{self, Leg};
use crate::winreg::{Buffers, HKEY_LOCAL_MACHINE, Key};

/// The local store's policy key.
const POLICY: &str = r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy";
/// A group policy's firewall key.
const GPO: &str = r"SOFTWARE\Policies\Microsoft\WindowsFirewall";

/// The process's last read of the store and the buffers it reads into
/// (every device of the process shares them: the store is the PC's).
struct State {
    store: Store,
    bufs: Buffers,
}

static STATE: Mutex<State> = Mutex::new(State {
    store: Store::new(),
    bufs: Buffers::new(),
});

/// The check of the leg holding `ip` ([`super::check`]).
pub fn check(ip: Ipv4Addr) -> Look {
    let (adapter, index) = match crate::host::windows::win_nic::of_with_index(ip) {
        Ok((_, _, guid, index, _)) => (guid, index),
        Err(e) => {
            return Look::new(
                Verdict::Unknown,
                format!("the Dante adapter could not be found: {e}"),
            )
            .confirmed_by_the_next();
        }
    };
    let mut state = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let State { store, bufs } = &mut *state;
    let read = store.read(stamps, || read(bufs, GROUP));
    let look = group::look(&read, &adapter);
    drop(state);
    let recorded = leg_allow::windows::recorded();
    if recorded == Ok(None) {
        return look;
    }
    match leg_allow::windows::luid_at(index) {
        Ok(luid) => with_allow(look, &recorded, Leg { ip, luid }),
        // Nothing to compare it with: not known, as one not readable.
        Err(e) => with_allow(look, &Err(e), Leg { ip, luid: 0 }),
    }
}

/// A key that may be absent: `None` for ERROR_FILE_NOT_FOUND only, every
/// other error the reason (a group policy key that cannot be read is no
/// "no policy").
fn maybe(opened: Result<Key, u32>, path: &str) -> Result<Option<Key>, String> {
    store::optional(opened).map_err(|e| format!("{path} cannot be opened ({e})"))
}

/// HKLM\\`path`.
fn hklm(path: &str) -> Result<Key, u32> {
    Key::open(HKEY_LOCAL_MACHINE, path)
}

/// The keys the check reads, in [`stamps`]' order.
fn keys() -> Vec<String> {
    let mut keys = vec![format!(r"{POLICY}\FirewallRules")];
    keys.extend(
        PROFILES
            .iter()
            .map(|p| format!(r"{POLICY}\{}", Profile::local_key(p))),
    );
    keys.push(GPO.to_string());
    keys.extend(PROFILES.iter().map(|p| format!(r"{GPO}\{p}Profile")));
    keys
}

/// The keys' last-write times ([`store::Stamps`]).
fn stamps() -> Result<Stamps, String> {
    keys()
        .iter()
        .map(|path| match maybe(hklm(path), path)? {
            Some(k) => k
                .info()
                .map(|i| Some(i.written))
                .map_err(|e| format!("{path} cannot be queried ({e})")),
            None => Ok(None),
        })
        .collect()
}

/// An enumeration error as a read error: a value that grew is a change.
fn enum_error(path: &str, e: u32) -> ReadError {
    if e == ERROR_MORE_DATA {
        ReadError::Changed
    } else {
        ReadError::Failed(format!("{path} cannot be enumerated ({e})"))
    }
}

/// Every value of `key` as (name, type, data).
fn all_values(key: &Key, path: &str, bufs: &mut Buffers) -> Result<Vec<Value>, ReadError> {
    let mut out = Vec::new();
    key.each_value(bufs, |name, kind, data| {
        out.push((String::from_utf16_lossy(name), kind, data.to_vec()));
    })
    .map_err(|e| enum_error(path, e))?;
    Ok(out)
}

/// The rules of `group` (the values holding its mark,
/// [`group::member_mark`]; no other value is parsed or kept) and the
/// profiles.
fn read(bufs: &mut Buffers, group: &str) -> Result<Read, ReadError> {
    let failed = ReadError::Failed;
    let rules_path = format!(r"{POLICY}\FirewallRules");
    let rules_key =
        hklm(&rules_path).map_err(|e| failed(format!("{rules_path} cannot be opened ({e})")))?;
    let mark = group::member_mark(group);
    let mut rules = Vec::new();
    rules_key
        .each_value(bufs, |_, kind, data| {
            if kind == store::REG_SZ {
                let text = store::text(data);
                if text.contains(&mark) {
                    rules.push(text);
                }
            }
        })
        .map_err(|e| enum_error(&rules_path, e))?;
    let gpo = maybe(hklm(GPO), GPO).map_err(failed)?;
    let mut profiles = Vec::with_capacity(PROFILES.len());
    for name in PROFILES {
        let local_path = format!(r"{POLICY}\{}", Profile::local_key(name));
        let local_key = hklm(&local_path)
            .map_err(|e| failed(format!("{local_path} cannot be opened ({e})")))?;
        let local = all_values(&local_key, &local_path, bufs)?;
        let policy = match &gpo {
            Some(g) => {
                let path = format!(r"{GPO}\{name}Profile");
                match maybe(g.sub(&format!("{name}Profile")), &path).map_err(failed)? {
                    Some(k) => Some(all_values(&k, &path, bufs)?),
                    None => None,
                }
            }
            None => None,
        };
        profiles.push(store::profile(name, &local, policy.as_deref()));
    }
    Ok(Read { rules, profiles })
}

#[cfg(test)]
mod tests;
