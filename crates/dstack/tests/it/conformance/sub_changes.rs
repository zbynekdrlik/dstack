// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A strict, independent reader of dstack's subscription-changes reply
//! (dstack #533), for tests only, written from the layout table in the
//! issue's design and `info::sub_changes`' doc, never from its writer or
//! reader, and calling neither (dstack #349). No hardware sends this
//! packet: the table is the contract dcontroller reads.
//!
//! The reply: a 32-byte header (start code 0xffff, the datagram's length,
//! a sequence, a process id, the device id, `Audinate`, opcode
//! `07 2a d5 b4 00 00 00 00`), then a 32-byte head and `count` changes of
//! 152 bytes each, big-endian, version 1:
//!
//! | head offset | width | key |
//! |---|---|---|
//! | 0 | 2 | version (1) |
//! | 2 | 2 | count (0 to 8) |
//! | 4 | 4 | sequence |
//! | 8 | 4 | tag |
//! | 12 | 4 | after |
//! | 16 | 4 | newest |
//! | 20 | 4 | oldest |
//! | 24 | 8 | started_unix_ms |
//!
//! | change offset | width | key |
//! |---|---|---|
//! | 0 | 4 | serial |
//! | 4 | 8 | time_unix_ms |
//! | 12 | 4 | peer_ip |
//! | 16 | 2 | peer_port |
//! | 18 | 2 | op |
//! | 20 | 2 | rx_channel |
//! | 22 | 1 | from (0, 1) |
//! | 23 | 1 | to (0, 1) |
//! | 24 | 32 | from_tx_channel (a length byte 0 to 31, then 31 bytes) |
//! | 56 | 32 | from_tx_device |
//! | 88 | 32 | to_tx_channel |
//! | 120 | 32 | to_tx_device |
//!
//! A name's bytes past its length are 0; a source whose flag is 0 has its
//! two names all 0. Shared by the unit tests (`info/tests/sub_changes.rs`,
//! in the mutation gate) through `#[path]` and the whole-device test
//! (`tests/it/sub_changes.rs`).

#![allow(dead_code)]

/// The header's size.
pub const HEADER: usize = 32;
/// The head's size.
pub const HEAD: usize = 32;
/// One change's size.
pub const CHANGE: usize = 152;
/// The most changes in a page.
pub const MOST: usize = 8;

/// The head's fields, as `(key, offset, width)`.
pub const HEAD_FIELDS: [(&str, usize, usize); 8] = [
    ("version", 0, 2),
    ("count", 2, 2),
    ("sequence", 4, 4),
    ("tag", 8, 4),
    ("after", 12, 4),
    ("newest", 16, 4),
    ("oldest", 20, 4),
    ("started_unix_ms", 24, 8),
];

/// A change's number fields, as `(key, offset, width)`.
pub const CHANGE_FIELDS: [(&str, usize, usize); 8] = [
    ("serial", 0, 4),
    ("time_unix_ms", 4, 8),
    ("peer_ip", 12, 4),
    ("peer_port", 16, 2),
    ("op", 18, 2),
    ("rx_channel", 20, 2),
    ("from", 22, 1),
    ("to", 23, 1),
];

/// A change's names, as `(key, offset)`: each 32 bytes.
pub const NAMES: [(&str, usize); 4] = [
    ("from_tx_channel", 24),
    ("from_tx_device", 56),
    ("to_tx_channel", 88),
    ("to_tx_device", 120),
];

/// One walked change: its number fields and its names (empty for an
/// absent source).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Walked {
    pub fields: Vec<(&'static str, u64)>,
    pub names: Vec<(&'static str, String)>,
}

impl Walked {
    /// The value of `key`; panics for a key the table has not.
    pub fn get(&self, key: &str) -> u64 {
        self.fields
            .iter()
            .find(|(k, _)| *k == key)
            .map(|&(_, v)| v)
            .unwrap_or_else(|| panic!("no field {key}"))
    }

    /// The name `key`; panics for a key the table has not.
    pub fn name(&self, key: &str) -> &str {
        self.names
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_str())
            .unwrap_or_else(|| panic!("no name {key}"))
    }
}

/// A walked reply: the device id, the head's fields and the changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub device_id: [u8; 8],
    pub head: Vec<(&'static str, u64)>,
    pub changes: Vec<Walked>,
}

impl Reply {
    /// The head's `key`; panics for a key the table has not.
    pub fn get(&self, key: &str) -> u64 {
        self.head
            .iter()
            .find(|(k, _)| *k == key)
            .map(|&(_, v)| v)
            .unwrap_or_else(|| panic!("no field {key}"))
    }
}

/// A big-endian value, byte by byte.
fn value(b: &[u8]) -> u64 {
    let mut v = 0u64;
    for &x in b {
        v = v * 256 + u64::from(x);
    }
    v
}

/// The fields of `table` read from `b`, tiling `covered` with no overlap.
fn walk_fields(
    b: &[u8],
    table: &[(&'static str, usize, usize)],
    covered: &mut [bool],
) -> Result<Vec<(&'static str, u64)>, String> {
    let mut out = Vec::new();
    for &(key, at, width) in table {
        for c in &mut covered[at..at + width] {
            if *c {
                return Err(format!("{key} overlaps at {at}"));
            }
            *c = true;
        }
        out.push((key, value(&b[at..at + width])));
    }
    Ok(out)
}

/// The name at `at` of `e`: a length byte up to 31, UTF-8 text, zeros
/// after it.
fn name_at(e: &[u8], key: &str, at: usize) -> Result<String, String> {
    let len = usize::from(e[at]);
    if len > 31 {
        return Err(format!("{key} length {len}"));
    }
    let room = &e[at + 1..at + 32];
    if room[len..].iter().any(|&b| b != 0) {
        return Err(format!("{key} has bytes past its length"));
    }
    String::from_utf8(room[..len].to_vec()).map_err(|_| format!("{key} is no UTF-8"))
}

/// One change at `e`: the fields and names tiling its 152 bytes, the
/// flags 0 or 1, an absent source's names all 0.
fn change(e: &[u8]) -> Result<Walked, String> {
    let mut covered = [false; CHANGE];
    let fields = walk_fields(e, &CHANGE_FIELDS, &mut covered)?;
    for &(key, at) in &NAMES {
        for c in &mut covered[at..at + 32] {
            if *c {
                return Err(format!("{key} overlaps at {at}"));
            }
            *c = true;
        }
    }
    if let Some(gap) = covered.iter().position(|c| !c) {
        return Err(format!("change byte {gap} is no field's"));
    }
    let mut w = Walked {
        fields,
        names: Vec::new(),
    };
    for (flag, side) in [("from", "from_"), ("to", "to_")] {
        let present = w.get(flag);
        if present > 1 {
            return Err(format!("{flag} {present}"));
        }
        for &(key, at) in NAMES.iter().filter(|(k, _)| k.starts_with(side)) {
            if present == 0 {
                if e[at..at + 32].iter().any(|&b| b != 0) {
                    return Err(format!("{key} set while {flag} is 0"));
                }
                w.names.push((key, String::new()));
            } else {
                w.names.push((key, name_at(e, key, at)?));
            }
        }
    }
    Ok(w)
}

/// Walks `d` strictly: the header as the table says, the head's fields
/// tiling its 32 bytes, version 1, a count up to 8, the body exactly the
/// head and `count` changes, each change as [`change`] reads it.
pub fn reply(d: &[u8]) -> Result<Reply, String> {
    if d.len() < HEADER + HEAD {
        return Err(format!("{} bytes: shorter than header and head", d.len()));
    }
    if d[0] != 0xff || d[1] != 0xff {
        return Err(format!("start code {:02x}{:02x}", d[0], d[1]));
    }
    let stated = usize::from(d[2]) * 256 + usize::from(d[3]);
    if stated != d.len() {
        return Err(format!("length {stated}, datagram {}", d.len()));
    }
    if &d[16..24] != b"Audinate" {
        return Err("vendor".into());
    }
    if d[24..32] != [0x07, 0x2a, 0xd5, 0xb4, 0, 0, 0, 0] {
        return Err(format!("opcode {:02x?}", &d[24..32]));
    }
    let body = &d[HEADER..];
    let mut covered = [false; HEAD];
    let head = walk_fields(body, &HEAD_FIELDS, &mut covered)?;
    if let Some(gap) = covered.iter().position(|c| !c) {
        return Err(format!("head byte {gap} is no field's"));
    }
    let mut r = Reply {
        device_id: d[8..16].try_into().expect("8 bytes"),
        head,
        changes: Vec::new(),
    };
    if r.get("version") != 1 {
        return Err(format!("version {}", r.get("version")));
    }
    let count = r.get("count") as usize;
    if count > MOST {
        return Err(format!("count {count}"));
    }
    if body.len() != HEAD + count * CHANGE {
        return Err(format!("body {} bytes for {count} changes", body.len()));
    }
    for k in 0..count {
        let at = HEAD + k * CHANGE;
        r.changes.push(change(&body[at..at + CHANGE])?);
    }
    Ok(r)
}
