// SPDX-License-Identifier: MIT OR Apache-2.0

//! The rename's datagrams (dstack #543, dcontroller#217 shape v3): the
//! sender asks a PLAN, then a RENAME; the bridge answers each (PLANNED,
//! RENAMED). Numbers big-endian, strings UTF-8.
//!
//! PLAN and RENAME (the sender to the bridge), [`ASK_HEAD`] bytes and the
//! name: 0..4 magic, 4 version, 5 [`KIND_PLAN`] or [`KIND_RENAME`], 6 the
//! name's length in bytes (1 to [`MAX_NAME`]), 7 flags (RENAME: bit 0 =
//! re-route the planned receivers; PLAN: 0, ignored), 8..12 the request's
//! id, then the name.
//!
//! PLANNED and RENAMED (the bridge to the sender), [`ANSWER_HEAD`] bytes,
//! the name, the reason and a name list: 0..4 magic, 4 version, 5
//! [`KIND_PLANNED`] or [`KIND_RENAMED`], 6 flags (bit 0: ok), 7 the name's
//! length (0 to [`MAX_NAME`]: the device's name now), 8..12 the request's
//! id, 12..14 the reason's length (0: none, to [`MAX_REASON`]), 14 the
//! list's count (to [`MAX_NAMES`]: PLANNED the receivers the host would
//! re-route, RENAMED those it re-routed), 15 0, then the name, the reason,
//! and per list entry its length (1 to [`MAX_NAME`]) and its bytes.
//!
//! A bridge before them refuses the asks as malformed (no answer: the
//! sender gives up, [`crate::rename::NO_ANSWER`]); a sender before them
//! ignores the answers.

use super::{MAGIC, MAX_NAME, Packet, VERSION, WireError, cut, text, u16_at, u32_at};

/// A PLAN datagram.
pub const KIND_PLAN: u8 = 4;
/// A PLANNED datagram.
pub const KIND_PLANNED: u8 = 5;
/// A RENAME datagram.
pub const KIND_RENAME: u8 = 6;
/// A RENAMED datagram.
pub const KIND_RENAMED: u8 = 7;
/// A PLAN's or RENAME's head, bytes.
pub const ASK_HEAD: usize = 12;
/// A PLANNED's or RENAMED's head, bytes.
pub const ANSWER_HEAD: usize = 16;
/// The longest reason an answer carries, bytes.
pub const MAX_REASON: usize = 255;
/// The most names an answer's list carries.
pub const MAX_NAMES: usize = 16;
/// RENAME's flag: re-route the planned receivers.
const REROUTE: u8 = 1;

const _: () = assert!(
    ANSWER_HEAD + MAX_NAME + MAX_REASON + MAX_NAMES * (1 + MAX_NAME) <= super::MAX_DATAGRAM
);

/// An answer's list of names, checked when read ([`Names::iter`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Names<'a>(&'a [u8]);

impl<'a> Names<'a> {
    /// The names, in order.
    pub fn iter(self) -> impl Iterator<Item = &'a str> {
        let mut rest = self.0;
        std::iter::from_fn(move || {
            let (&len, tail) = rest.split_first()?;
            let (name, after) = tail.split_at(usize::from(len));
            rest = after;
            // Checked by `names`: every entry is UTF-8.
            std::str::from_utf8(name).ok()
        })
    }

    /// The names, owned.
    pub fn to_vec(self) -> Vec<String> {
        self.iter().map(str::to_string).collect()
    }
}

/// An answer read: PLANNED's or RENAMED's fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Answer<'a> {
    pub id: u32,
    pub ok: bool,
    /// The device's name now.
    pub name: &'a str,
    pub reason: Option<&'a str>,
    /// PLANNED: the receivers the host would re-route; RENAMED: those it
    /// re-routed.
    pub names: Names<'a>,
}

/// Writes a PLAN of request `id` for `name` into `out` (cleared first),
/// the name cut to [`MAX_NAME`] bytes at a character's edge.
pub fn write_plan(out: &mut Vec<u8>, id: u32, name: &str) {
    write_ask(out, KIND_PLAN, id, name, 0);
}

/// Writes a RENAME of request `id` for `name` into `out` (cleared first),
/// with `reroute` (re-route the receivers the plan of this id and name
/// returned).
pub fn write_rename(out: &mut Vec<u8>, id: u32, name: &str, reroute: bool) {
    write_ask(out, KIND_RENAME, id, name, u8::from(reroute));
}

fn write_ask(out: &mut Vec<u8>, kind: u8, id: u32, name: &str, flags: u8) {
    let name = cut(name, MAX_NAME);
    out.clear();
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&[VERSION, kind, name.len() as u8, flags]);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(name.as_bytes());
}

/// Writes a PLANNED into `out` (cleared first): the answer to the plan
/// `id`, `ok`, the device's name now, the reason (none or empty: length
/// 0) and the receivers the host would re-route.
pub fn write_planned(
    out: &mut Vec<u8>,
    id: u32,
    ok: bool,
    name: &str,
    reason: Option<&str>,
    receivers: &[String],
) {
    write_answer(out, KIND_PLANNED, id, ok, name, reason, receivers);
}

/// Writes a RENAMED into `out` (cleared first): the answer to the rename
/// `id`, as [`write_planned`], with the receivers re-routed.
pub fn write_renamed(
    out: &mut Vec<u8>,
    id: u32,
    ok: bool,
    name: &str,
    reason: Option<&str>,
    rerouted: &[String],
) {
    write_answer(out, KIND_RENAMED, id, ok, name, reason, rerouted);
}

/// An answer of `kind`: the name cut to [`MAX_NAME`], the reason to
/// [`MAX_REASON`], the list to its first [`MAX_NAMES`] non-empty names,
/// each cut to [`MAX_NAME`] (all at a character's edge).
fn write_answer(
    out: &mut Vec<u8>,
    kind: u8,
    id: u32,
    ok: bool,
    name: &str,
    reason: Option<&str>,
    names: &[String],
) {
    let name = cut(name, MAX_NAME);
    let reason = cut(reason.unwrap_or(""), MAX_REASON);
    let names: Vec<&str> = names
        .iter()
        .map(|n| cut(n, MAX_NAME))
        .filter(|n| !n.is_empty())
        .take(MAX_NAMES)
        .collect();
    out.clear();
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&[VERSION, kind, u8::from(ok), name.len() as u8]);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&(reason.len() as u16).to_be_bytes());
    out.extend_from_slice(&[names.len() as u8, 0]);
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(reason.as_bytes());
    for n in names {
        out.push(n.len() as u8);
        out.extend_from_slice(n.as_bytes());
    }
}

/// Reads a PLAN or RENAME (`b[5]` is one of their kinds).
pub(super) fn parse_ask(b: &[u8]) -> Result<Packet<'_>, WireError> {
    // No comparison to mutate: a head alone is refused as an empty name.
    let Some(name) = b.get(ASK_HEAD..) else {
        return Err(WireError::Malformed);
    };
    if name.is_empty() || name.len() > MAX_NAME || name.len() != usize::from(b[6]) {
        return Err(WireError::Malformed);
    }
    let (id, name) = (u32_at(b, 8), text(name)?);
    Ok(if b[5] == KIND_PLAN {
        Packet::Plan { id, name }
    } else {
        Packet::Rename {
            id,
            name,
            reroute: b[7] & REROUTE != 0,
        }
    })
}

/// Reads a PLANNED or RENAMED (`b[5]` is one of their kinds).
pub(super) fn parse_answer(b: &[u8]) -> Result<Packet<'_>, WireError> {
    let Some(rest) = b.get(ANSWER_HEAD..) else {
        return Err(WireError::Malformed);
    };
    let (name_len, reason_len) = (usize::from(b[7]), usize::from(u16_at(b, 12)));
    let count = usize::from(b[14]);
    if name_len > MAX_NAME || reason_len > MAX_REASON || count > MAX_NAMES {
        return Err(WireError::Malformed);
    }
    let (Some(name), Some(reason), Some(list)) = (
        rest.get(..name_len),
        rest.get(name_len..name_len + reason_len),
        rest.get(name_len + reason_len..),
    ) else {
        return Err(WireError::Malformed);
    };
    let reason = text(reason)?;
    let answer = Answer {
        id: u32_at(b, 8),
        ok: b[6] & 1 != 0,
        name: text(name)?,
        reason: (!reason.is_empty()).then_some(reason),
        names: names(list, count)?,
    };
    Ok(if b[5] == KIND_PLANNED {
        Packet::Planned(answer)
    } else {
        Packet::Renamed(answer)
    })
}

/// `list` as exactly `count` entries (each a length 1 to [`MAX_NAME`] and
/// that many UTF-8 bytes), nothing after them.
fn names(list: &[u8], count: usize) -> Result<Names<'_>, WireError> {
    let mut rest = list;
    for _ in 0..count {
        let Some((&len, tail)) = rest.split_first() else {
            return Err(WireError::Malformed);
        };
        let len = usize::from(len);
        let Some(name) = tail
            .get(..len)
            .filter(|n| !n.is_empty() && n.len() <= MAX_NAME)
        else {
            return Err(WireError::Malformed);
        };
        text(name)?;
        rest = &tail[len..];
    }
    if rest.is_empty() {
        Ok(Names(list))
    } else {
        Err(WireError::Malformed)
    }
}
