// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A strict, independent reader of dstack's loss-figures reply (dstack
//! #673), for tests only, written from the layout table in
//! `info::loss_figures`' doc, never from its writer or reader, and calling
//! neither (dstack #349). No hardware sends this packet: the table is the
//! contract dcontroller reads.
//!
//! The reply: a 32-byte header (start code 0xffff, the datagram's length,
//! a sequence, a process id, the device id, `Audinate`, opcode
//! `07 2a d5 ba 00 00 00 00`), then 144 bytes, big-endian, version 1:
//!
//! | offset | width | key |
//! |---|---|---|
//! | 0 | 2 | version |
//! | 2 | 1 | engine |
//! | 3 | 1 | app |
//! | 4 | 4 | sequence |
//! | 8 | 8 | run_start_unix_ms |
//! | 16 | 8 | read_unix_ms |
//! | 24 | 8 | rx_packets |
//! | 32 | 8 | rx_gaps |
//! | 40 | 8 | rx_lost_frames |
//! | 48 | 8 | rx_last_lost_unix_ms |
//! | 56 | 8 | rx_unicast_drops |
//! | 64 | 8 | rx_late_packets |
//! | 72 | 8 | tx_packets |
//! | 80 | 8 | tx_restarts |
//! | 88 | 8 | tx_send_errors |
//! | 96 | 8 | tx_silent_samples |
//! | 104 | 8 | engine_missed |
//! | 112 | 8 | engine_restarts |
//! | 120 | 8 | app_missed |
//! | 128 | 8 | app_late |
//! | 136 | 8 | app_startup_missed |
//!
//! `engine` and `app` are 0 or 1; at 0 every field of that part is 0.
//! `rx_last_lost_unix_ms` 0 is no loss yet, `rx_unicast_drops` u64::MAX not
//! known. Shared by the unit tests (`info/tests/loss_figures.rs`, in the
//! mutation gate) through `#[path]` and the whole-device test
//! (`tests/it/loss_figures.rs`).

#![allow(dead_code)]

/// The header's size.
pub const HEADER: usize = 32;
/// The body's size.
pub const BODY: usize = 144;

/// Every field of the body, by key, as `(key, offset, width)`.
pub const FIELDS: [(&str, usize, usize); 21] = [
    ("version", 0, 2),
    ("engine", 2, 1),
    ("app", 3, 1),
    ("sequence", 4, 4),
    ("run_start_unix_ms", 8, 8),
    ("read_unix_ms", 16, 8),
    ("rx_packets", 24, 8),
    ("rx_gaps", 32, 8),
    ("rx_lost_frames", 40, 8),
    ("rx_last_lost_unix_ms", 48, 8),
    ("rx_unicast_drops", 56, 8),
    ("rx_late_packets", 64, 8),
    ("tx_packets", 72, 8),
    ("tx_restarts", 80, 8),
    ("tx_send_errors", 88, 8),
    ("tx_silent_samples", 96, 8),
    ("engine_missed", 104, 8),
    ("engine_restarts", 112, 8),
    ("app_missed", 120, 8),
    ("app_late", 128, 8),
    ("app_startup_missed", 136, 8),
];

/// A walked reply: the device id and each field's big-endian value, by
/// key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub device_id: [u8; 8],
    pub fields: Vec<(&'static str, u64)>,
}

impl Reply {
    /// The value of `key`; panics for a key the table has not.
    pub fn get(&self, key: &str) -> u64 {
        self.fields
            .iter()
            .find(|(k, _)| *k == key)
            .map(|&(_, v)| v)
            .unwrap_or_else(|| panic!("no field {key}"))
    }
}

/// A big-endian value of `width` bytes, byte by byte.
fn value(b: &[u8]) -> u64 {
    let mut v = 0u64;
    for &x in b {
        v = v * 256 + u64::from(x);
    }
    v
}

/// Walks `d` strictly: the header as the table says, the body exactly
/// [`BODY`] bytes, version 1, the fields tiling the body with no gap and
/// no overlap, each flag 0 or 1, and an absent part's fields all 0.
pub fn reply(d: &[u8]) -> Result<Reply, String> {
    if d.len() < HEADER {
        return Err(format!("{} bytes: shorter than the header", d.len()));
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
    if d[24..32] != [0x07, 0x2a, 0xd5, 0xba, 0, 0, 0, 0] {
        return Err(format!("opcode {:02x?}", &d[24..32]));
    }
    let body = &d[HEADER..];
    if body.len() != BODY {
        return Err(format!("body {} bytes, not {BODY}", body.len()));
    }
    let mut covered = [false; BODY];
    let mut fields = Vec::new();
    for &(key, at, width) in &FIELDS {
        for c in &mut covered[at..at + width] {
            if *c {
                return Err(format!("{key} overlaps at {at}"));
            }
            *c = true;
        }
        fields.push((key, value(&body[at..at + width])));
    }
    if let Some(gap) = covered.iter().position(|c| !c) {
        return Err(format!("byte {gap} is no field's"));
    }
    let r = Reply {
        device_id: d[8..16].try_into().expect("8 bytes"),
        fields,
    };
    if r.get("version") != 1 {
        return Err(format!("version {}", r.get("version")));
    }
    for (part, present) in [("engine_", "engine"), ("app_", "app")] {
        if r.get(present) > 1 {
            return Err(format!("{present} {}", r.get(present)));
        }
        for &(key, _, _) in &FIELDS {
            if key.starts_with(part) && r.get(present) == 0 && r.get(key) != 0 {
                return Err(format!("{key} set while {present} is 0"));
            }
        }
    }
    Ok(r)
}
