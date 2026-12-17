// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! How the Windows leg check reads the firewall's store (dstack #609, the
//! review of PR #625): every dstack device on a PC reads it once a minute,
//! so a read is made only when the store changed, and a read the store
//! changed under is made again.
//!
//! - [`Stamps`]: the last-write times of the keys the check reads (the
//!   rules' key, the three local profile keys, the group policy's firewall
//!   key and its three profile keys; `None` for an absent key). Windows
//!   moves a key's time when one of its values changes.
//! - [`Store::read`]: the last read again while the stamps are the same;
//!   else a read, kept only when the stamps after it are those before it
//!   (a reinstall writes the new rules before it removes the old ones, and
//!   Windows can rewrite rules at any time: a read across such a change is
//!   neither the old store nor the new one), at most [`TRIES`] times.
//! - The value data as the registry gives it (UTF-16 strings, a DWORD, a
//!   multi-string) and a profile from its keys' values, pure, so the
//!   Windows glue (`leg_filter/windows.rs`) only reads bytes.

use super::group::{Profile, Read};

/// The keys' last-write times, in a fixed order; `None`: the key is not
/// there.
pub type Stamps = Vec<Option<u64>>;

/// A read that did not give the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// The store changed during the read (a key grew past the sizes asked
    /// at its start): read again.
    Changed,
    /// The store could not be read (the reason).
    Failed(String),
}

/// The reads made at most for one check while the store keeps changing.
pub const TRIES: usize = 3;

/// The last read of the store and its stamps.
#[derive(Debug, Default)]
pub struct Store {
    last: Option<(Stamps, Read)>,
}

impl Store {
    pub const fn new() -> Self {
        Store { last: None }
    }

    /// The store now: `stamps` read first; the last read when they are
    /// the same as its; else `read`, kept when `stamps` after it are those
    /// before it, tried again up to [`TRIES`] reads while the store
    /// changes. The reason when the stamps or a read fail, or the store
    /// kept changing.
    pub fn read(
        &mut self,
        mut stamps: impl FnMut() -> Result<Stamps, String>,
        mut read: impl FnMut() -> Result<Read, ReadError>,
    ) -> Result<Read, String> {
        let mut before = stamps()?;
        if let Some((s, r)) = &self.last
            && *s == before
        {
            return Ok(r.clone());
        }
        for _ in 0..TRIES {
            match read() {
                Ok(r) => {
                    let after = stamps()?;
                    if after == before {
                        self.last = Some((after, r.clone()));
                        return Ok(r);
                    }
                    before = after;
                }
                Err(ReadError::Changed) => before = stamps()?,
                Err(ReadError::Failed(e)) => return Err(e),
            }
        }
        Err(format!(
            "the firewall's store changed during each of {TRIES} reads"
        ))
    }
}

/// `ERROR_FILE_NOT_FOUND`: no such key.
pub const NOT_FOUND: u32 = 2;

/// A key that may be absent (a group policy's, a policy's profile key):
/// `None` only for [`NOT_FOUND`]; any other error (access denied, ...)
/// stays an error, never read as "no policy".
pub fn optional<T>(opened: Result<T, u32>) -> Result<Option<T>, u32> {
    match opened {
        Ok(k) => Ok(Some(k)),
        Err(NOT_FOUND) => Ok(None),
        Err(e) => Err(e),
    }
}

/// `REG_SZ`.
pub const REG_SZ: u32 = 1;
/// `REG_EXPAND_SZ`.
pub const REG_EXPAND_SZ: u32 = 2;
/// `REG_DWORD`.
pub const REG_DWORD: u32 = 4;
/// `REG_MULTI_SZ`.
pub const REG_MULTI_SZ: u32 = 7;

/// A value's name, its type and its data, as enumerated.
pub type Value = (String, u32, Vec<u8>);

/// UTF-16LE code units of `data` (an odd last byte is dropped).
fn units(data: &[u8]) -> Vec<u16> {
    data.as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect()
}

/// A string value's text: the UTF-16LE data up to its first NUL.
pub fn text(data: &[u8]) -> String {
    let u = units(data);
    let end = u.iter().position(|&c| c == 0).unwrap_or(u.len());
    String::from_utf16_lossy(&u[..end])
}

/// A multi-string value's strings, in order (empty ones left out).
pub fn multi(data: &[u8]) -> Vec<String> {
    units(data)
        .split(|&c| c == 0)
        .filter(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

/// A DWORD value's number; `None` for data of another length.
pub fn dword(data: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(data.try_into().ok()?))
}

/// The DWORD `name` among `values` (any case), `None` when absent or of
/// another type.
fn number(values: &[Value], name: &str) -> Option<u32> {
    values
        .iter()
        .find(|(n, kind, _)| *kind == REG_DWORD && n.eq_ignore_ascii_case(name))
        .and_then(|(_, _, data)| dword(data))
}

/// The profile `name` from its local key's values and its group policy
/// key's (`None`: no policy for it).
pub fn profile(name: &'static str, local: &[Value], policy: Option<&[Value]>) -> Profile {
    let disabled_interfaces = local
        .iter()
        .find(|(n, _, _)| n.eq_ignore_ascii_case("DisabledInterfaces"))
        .map(|(_, kind, data)| match *kind {
            REG_MULTI_SZ => multi(data),
            REG_SZ | REG_EXPAND_SZ => vec![text(data)],
            _ => Vec::new(),
        })
        .unwrap_or_default();
    Profile {
        name,
        enabled: number(local, "EnableFirewall"),
        disabled_interfaces,
        policy_enabled: policy.and_then(|p| number(p, "EnableFirewall")),
        policy_merge: policy.and_then(|p| number(p, "AllowLocalPolicyMerge")),
    }
}

#[cfg(test)]
mod tests;
