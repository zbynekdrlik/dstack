// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A strict, independent reader of dstack's losses-per-flow reply (dstack
//! #710), for tests only, written from the layout tables in
//! `info::flow_losses`' doc, never from its writer or reader, and calling
//! neither. No hardware sends this packet: the tables are the contract
//! dcontroller reads.
//!
//! The reply: a 32-byte header (start code 0xffff, the datagram's length,
//! a sequence, a process id, the device id, `Audinate`, opcode
//! `07 2a d5 bc 00 00 00 00`), a 24-byte head and `count` entries of 44
//! bytes, big-endian, version 1. The unit tests
//! (`info/tests/flow_losses.rs`) take it through `#[path]`.

#![allow(dead_code)]

/// The head's fields as `(key, offset, width)`, tiling 24 bytes.
const HEAD: [(&str, usize, usize); 5] = [
    ("version", 0, 2),
    ("count", 2, 2),
    ("sequence", 4, 4),
    ("run_start_unix_ms", 8, 8),
    ("read_unix_ms", 16, 8),
];

/// An entry's, tiling 44 bytes.
const ENTRY: [(&str, usize, usize); 11] = [
    ("slot", 0, 1),
    ("state", 1, 1),
    ("loss_asks", 2, 2),
    ("transmitter", 4, 4),
    ("number", 8, 4),
    ("began_s", 12, 4),
    ("packets", 16, 8),
    ("gaps", 24, 8),
    ("lost_frames", 32, 8),
    ("fpp", 40, 2),
    ("transmitter_port", 42, 2),
];

/// Fields by key.
pub type Fields = Vec<(&'static str, u64)>;

/// The value of `key`; panics for a key the table has not.
pub fn get(fields: &Fields, key: &str) -> u64 {
    let found = fields.iter().find(|(k, _)| *k == key);
    found.unwrap_or_else(|| panic!("no field {key}")).1
}

/// A walked reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub device_id: [u8; 8],
    pub head: Fields,
    pub flows: Vec<Fields>,
}

fn walk(b: &[u8], table: &[(&'static str, usize, usize)]) -> Fields {
    let value = |at: usize, width: usize| {
        b[at..at + width]
            .iter()
            .fold(0u64, |v, &x| v * 256 + u64::from(x))
    };
    table.iter().map(|&(k, at, w)| (k, value(at, w))).collect()
}

/// Walks `d` strictly: the header, the version, the count against the
/// length, each slot from 1 to 32 and above the one before, each state 0
/// to 2.
pub fn reply(d: &[u8]) -> Result<Reply, String> {
    if d.len() < 32 + 24 {
        return Err(format!("{} bytes", d.len()));
    }
    if d[0..2] != [0xff, 0xff] || usize::from(d[2]) * 256 + usize::from(d[3]) != d.len() {
        return Err(format!("header {:02x?} of {} bytes", &d[..4], d.len()));
    }
    if &d[16..24] != b"Audinate" || d[24..32] != [0x07, 0x2a, 0xd5, 0xbc, 0, 0, 0, 0] {
        return Err(format!("vendor or opcode {:02x?}", &d[16..32]));
    }
    let head = walk(&d[32..56], &HEAD);
    let entries = &d[56..];
    if get(&head, "version") != 1 || get(&head, "count") * 44 != entries.len() as u64 {
        return Err(format!("{head:?} over {} bytes", entries.len()));
    }
    let flows: Vec<Fields> = entries.chunks(44).map(|e| walk(e, &ENTRY)).collect();
    let mut last = 0;
    for f in &flows {
        let slot = get(f, "slot");
        if slot <= last || slot > 32 || get(f, "state") > 2 {
            return Err(format!("slot or state of {f:?} after {last}"));
        }
        last = slot;
    }
    let mut device_id = [0u8; 8];
    device_id.copy_from_slice(&d[8..16]);
    Ok(Reply {
        device_id,
        head,
        flows,
    })
}
