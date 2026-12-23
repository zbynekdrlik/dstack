// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A strict, independent reader of dstack's resend-links replies (dstack
//! #524), for tests only, written from the layout tables of the design
//! note (issue #524, the build slice 3 note) and never from
//! `info::resend_links`' writer or reader, calling neither (dstack #349).
//! No hardware sends these packets: the tables are the contract dcontroller
//! reads.
//!
//! Both replies: a 32-byte header (start code 0xffff, the datagram's
//! length, a sequence, a process id, the device id, `Audinate`, the
//! opcode), then a big-endian body: the state reply's version 2 (dstack
//! #583, `given_up` appended to each entry), the switch reply's version 1.
//!
//! The state reply (`07 2a d5 b6 00 00 00 00`): a 288-byte head, then
//! `count` slot entries of 140 bytes.
//!
//! | head offset | width | key |
//! |---|---|---|
//! | 0 | 2 | version (2) |
//! | 2 | 2 | count (0 to 8) |
//! | 4 | 4 | sequence |
//! | 8 | 4 | tag |
//! | 12 | 4 | after |
//! | 16 | 8 | started_unix_ms |
//! | 24 | 1 | ability (0 to 2) |
//! | 25 | 1 | serves (0, 1) |
//! | 26 | 2 | resend_port |
//! | 28 | 1 | more (0, 1) |
//! | 29 | 1 | links (0 to 8) |
//! | 30 | 2 | links_total |
//! | 32 | 8 x 32 | link names (a length byte 0 to 31, then 31 bytes) |
//!
//! | entry offset | width | key |
//! |---|---|---|
//! | 0 | 1 | slot (1 to 32) |
//! | 1 | 1 | state (0 to 7) |
//! | 2 | 2 | target_port |
//! | 4 | 4 | target_ip |
//! | 8 | 4 | lease_left_ms |
//! | 12 | 32 | source (a name) |
//! | 44 | 8 each | asked, lost, recovered, duplicated, too_late, nacks, nack_errors, dropped, hellos, granted, refused |
//! | 132 | 8 | given_up |
//!
//! The switch reply (`07 2a d5 b8 00 00 00 00`), 48 bytes:
//!
//! | offset | width | key |
//! |---|---|---|
//! | 0 | 2 | version (1) |
//! | 2 | 1 | outcome (0 to 6) |
//! | 3 | 1 | on |
//! | 4 | 4 | sequence |
//! | 8 | 4 | tag |
//! | 12 | 1 | linked (0, 1) |
//! | 13 | 1 | 0 |
//! | 14 | 2 | links_total |
//! | 16 | 32 | source (a name) |
//!
//! A name's bytes past its length are 0, and so is every unused link room.
//! Shared by the unit tests (`info/tests/resend_links.rs`, in the mutation
//! gate) through `#[path]`.

#![allow(dead_code)]

/// The header's size.
pub const HEADER: usize = 32;
/// The state head's size.
pub const HEAD: usize = 288;
/// One slot entry's size.
pub const ENTRY: usize = 140;
/// The most entries in a page.
pub const MOST: usize = 8;
/// The switch reply's body.
pub const SWITCHED: usize = 48;

/// The state head's number fields, as `(key, offset, width)`.
pub const HEAD_FIELDS: [(&str, usize, usize); 11] = [
    ("version", 0, 2),
    ("count", 2, 2),
    ("sequence", 4, 4),
    ("tag", 8, 4),
    ("after", 12, 4),
    ("started_unix_ms", 16, 8),
    ("ability", 24, 1),
    ("serves", 25, 1),
    ("resend_port", 26, 2),
    ("more", 28, 1),
    ("links", 29, 1),
];

/// `links_total` and the link rooms.
const LINKS_TOTAL: (usize, usize) = (30, 2);
const LINK_NAMES: usize = 32;

/// An entry's number fields, as `(key, offset, width)`; its source name is
/// at 12.
pub const ENTRY_FIELDS: [(&str, usize, usize); 17] = [
    ("slot", 0, 1),
    ("state", 1, 1),
    ("target_port", 2, 2),
    ("target_ip", 4, 4),
    ("lease_left_ms", 8, 4),
    ("asked", 44, 8),
    ("lost", 52, 8),
    ("recovered", 60, 8),
    ("duplicated", 68, 8),
    ("too_late", 76, 8),
    ("nacks", 84, 8),
    ("nack_errors", 92, 8),
    ("dropped", 100, 8),
    ("hellos", 108, 8),
    ("granted", 116, 8),
    ("refused", 124, 8),
    ("given_up", 132, 8),
];
const SOURCE: usize = 12;

/// The switch reply's number fields; its source name is at 16.
pub const SWITCHED_FIELDS: [(&str, usize, usize); 8] = [
    ("version", 0, 2),
    ("outcome", 2, 1),
    ("on", 3, 1),
    ("sequence", 4, 4),
    ("tag", 8, 4),
    ("linked", 12, 1),
    ("zero", 13, 1),
    ("links_total", 14, 2),
];
const SWITCHED_SOURCE: usize = 16;

/// Walked fields and names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Walked {
    pub fields: Vec<(&'static str, u64)>,
    pub names: Vec<String>,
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
}

/// A walked state reply: the device id, the head and the entries (each
/// with its source as its one name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub device_id: [u8; 8],
    pub head: Walked,
    pub entries: Vec<Walked>,
}

/// A big-endian value, byte by byte.
fn value(b: &[u8]) -> u64 {
    let mut v = 0u64;
    for &x in b {
        v = v * 256 + u64::from(x);
    }
    v
}

/// The fields of `table` read from `b`, marking `covered` with no overlap.
fn fields(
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

/// The name at `at`: a length byte up to 31, UTF-8 text, zeros after it;
/// its 32 bytes marked in `covered`.
fn name(b: &[u8], at: usize, covered: &mut [bool]) -> Result<String, String> {
    for c in &mut covered[at..at + 32] {
        if *c {
            return Err(format!("a name overlaps at {at}"));
        }
        *c = true;
    }
    let len = usize::from(b[at]);
    if len > 31 {
        return Err(format!("a name's length {len} at {at}"));
    }
    let room = &b[at + 1..at + 32];
    if room[len..].iter().any(|&x| x != 0) {
        return Err(format!("the name at {at} has bytes past its length"));
    }
    String::from_utf8(room[..len].to_vec()).map_err(|_| format!("the name at {at} is no UTF-8"))
}

/// Every byte of `covered` is a field's.
fn tiled(covered: &[bool], what: &str) -> Result<(), String> {
    match covered.iter().position(|c| !c) {
        Some(gap) => Err(format!("{what} byte {gap} is no field's")),
        None => Ok(()),
    }
}

/// The header: the start code, its length field the datagram's, `opcode`;
/// the device id and the body.
fn header(datagram: &[u8], opcode: [u8; 8]) -> Result<([u8; 8], &[u8]), String> {
    if datagram.len() < HEADER {
        return Err("shorter than the header".to_string());
    }
    if datagram[0..2] != [0xff, 0xff] {
        return Err("no info start code".to_string());
    }
    if value(&datagram[2..4]) as usize != datagram.len() {
        return Err("the length field is not the datagram's".to_string());
    }
    if datagram[16..24] != *b"Audinate" || datagram[24..32] != opcode {
        return Err("not this reply".to_string());
    }
    let mut id = [0u8; 8];
    id.copy_from_slice(&datagram[8..16]);
    Ok((id, &datagram[HEADER..]))
}

/// The state reply in `datagram` (module doc).
pub fn state(datagram: &[u8]) -> Result<State, String> {
    let (device_id, body) = header(datagram, [0x07, 0x2a, 0xd5, 0xb6, 0, 0, 0, 0])?;
    if body.len() < HEAD {
        return Err(format!("a body of {} bytes", body.len()));
    }
    let mut covered = vec![false; HEAD];
    let mut f = fields(body, &HEAD_FIELDS, &mut covered)?;
    f.extend(fields(
        body,
        &[("links_total", LINKS_TOTAL.0, LINKS_TOTAL.1)],
        &mut covered,
    )?);
    let mut head = Walked {
        fields: f,
        names: Vec::new(),
    };
    if head.get("version") != 2 {
        return Err("not version 2".to_string());
    }
    for (key, most) in [("ability", 2), ("serves", 1), ("more", 1), ("links", 8)] {
        if head.get(key) > most {
            return Err(format!("{key} {}", head.get(key)));
        }
    }
    let links = head.get("links") as usize;
    for k in 0..8 {
        let at = LINK_NAMES + k * 32;
        let n = name(body, at, &mut covered)?;
        if k >= links && body[at..at + 32].iter().any(|&x| x != 0) {
            return Err(format!("unused link room {k} is not zero"));
        }
        if k < links {
            head.names.push(n);
        }
    }
    tiled(&covered, "head")?;
    let count = head.get("count") as usize;
    if count > MOST || body.len() != HEAD + count * ENTRY {
        return Err(format!("count {count} in {} bytes", body.len()));
    }
    let mut entries = Vec::new();
    for k in 0..count {
        let e = &body[HEAD + k * ENTRY..HEAD + (k + 1) * ENTRY];
        let mut covered = vec![false; ENTRY];
        let f = fields(e, &ENTRY_FIELDS, &mut covered)?;
        let source = name(e, SOURCE, &mut covered)?;
        tiled(&covered, "entry")?;
        let w = Walked {
            fields: f,
            names: vec![source],
        };
        if !(1..=32).contains(&w.get("slot")) || w.get("state") > 7 {
            return Err(format!(
                "entry {k}: slot {} state {}",
                w.get("slot"),
                w.get("state")
            ));
        }
        entries.push(w);
    }
    Ok(State {
        device_id,
        head,
        entries,
    })
}

/// The switch reply in `datagram` (module doc): the device id and its
/// fields, its source as its one name.
pub fn switched(datagram: &[u8]) -> Result<([u8; 8], Walked), String> {
    let (device_id, body) = header(datagram, [0x07, 0x2a, 0xd5, 0xb8, 0, 0, 0, 0])?;
    if body.len() != SWITCHED {
        return Err(format!("a body of {} bytes", body.len()));
    }
    let mut covered = vec![false; SWITCHED];
    let f = fields(body, &SWITCHED_FIELDS, &mut covered)?;
    let source = name(body, SWITCHED_SOURCE, &mut covered)?;
    tiled(&covered, "switch reply")?;
    let w = Walked {
        fields: f,
        names: vec![source],
    };
    if w.get("version") != 1 || w.get("outcome") > 6 || w.get("linked") > 1 || w.get("zero") != 0 {
        return Err(format!("{w:?}"));
    }
    Ok((device_id, w))
}

/// A switch request's body for the device `receiver`, written from the
/// table: `tag`, `on`, three zeros, the two names.
pub fn switch_request(tag: u32, on: u8, receiver: &str, source: &str) -> Vec<u8> {
    let mut b = vec![0u8; 0x48];
    b[0..4].copy_from_slice(&tag.to_be_bytes());
    b[4] = on;
    for (at, n) in [(0x08, receiver), (0x28, source)] {
        b[at] = n.len() as u8;
        b[at + 1..at + 1 + n.len()].copy_from_slice(n.as_bytes());
    }
    b
}
