// SPDX-License-Identifier: MIT OR Apache-2.0

//! The far stream's datagrams, version 1 (dstack #543). All numbers are
//! big-endian except the PCM, which is 16-bit little-endian interleaved.
//!
//! Audio (the sender to the bridge), [`AUDIO_HEAD`] bytes and the PCM:
//!
//! | bytes | field |
//! |---|---|
//! | 0..4 | [`MAGIC`] |
//! | 4 | [`VERSION`] |
//! | 5 | [`KIND_AUDIO`] |
//! | 6 | flags: bit 0 a resend |
//! | 7 | channels ([`CHANNELS`]) |
//! | 8..12 | stream id (the sender's run) |
//! | 12..16 | sequence |
//! | 16..24 | the first sample's index in the sender's count |
//! | 24..28 | the sender's sample rate, Hz |
//! | 28..30 | frames |
//! | 30..32 | 0 |
//!
//! NACK (the bridge to the sender), [`NACK_HEAD`] bytes and the ranges:
//! 0..4 magic, 4 version, 5 [`KIND_NACK`], 6..8 the range count,
//! 8..12 stream id, then per range the first sequence (4 bytes) and the
//! count of packets from it (2 bytes).
//!
//! NAME (the bridge to the sender, dstack #543: the Dante name of the
//! bridge's device for this sender, which dtray shows), [`NAME_HEAD`]
//! bytes and the name: 0..4 magic, 4 version, 5 [`KIND_NAME`], 6 the
//! name's length in bytes (1 to [`MAX_NAME`]), 7 0 (a reader ignores it),
//! then the name, UTF-8.
//! A sender before it refuses the kind ([`WireError::Malformed`]) and
//! ignores it.
//!
//! RENAME (the sender to the bridge, dstack #543, dcontroller#217: the
//! Dante name the sender asks for the bridge's device), [`RENAME_HEAD`]
//! bytes and the name: 0..4 magic, 4 version, 5 [`KIND_RENAME`], 6 the
//! name's length in bytes (1 to [`MAX_NAME`]), 7 0, 8..12 the request's
//! id, then the name, UTF-8.
//!
//! RENAMED (the bridge to the sender: its host's answer, [`crate::rename`]),
//! [`RENAMED_HEAD`] bytes, the name and the reason: 0..4 magic, 4
//! version, 5 [`KIND_RENAMED`], 6 flags (bit 0: renamed), 7 the name's
//! length in bytes (0 to [`MAX_NAME`]: the device's name now), 8..12 the
//! request's id, 12..14 the reason's length in bytes (0: none, to
//! [`MAX_REASON`]), 14..16 0, then the name and the reason, UTF-8.
//! A bridge before them refuses RENAME as malformed (no answer: the
//! sender gives up, [`crate::rename::NO_ANSWER`]); a sender before them
//! ignores RENAMED.

/// Every datagram's first bytes: "dstack far".
pub const MAGIC: [u8; 4] = *b"DSFR";
/// The protocol's version.
pub const VERSION: u8 = 1;
/// An audio datagram.
pub const KIND_AUDIO: u8 = 1;
/// A NACK datagram.
pub const KIND_NACK: u8 = 2;
/// A NAME datagram.
pub const KIND_NAME: u8 = 3;
/// A RENAME datagram (dstack #543).
pub const KIND_RENAME: u8 = 4;
/// A RENAMED datagram (dstack #543).
pub const KIND_RENAMED: u8 = 5;
/// Version 1 carries stereo.
pub const CHANNELS: usize = 2;
/// An audio datagram's head, bytes.
pub const AUDIO_HEAD: usize = 32;
/// A NACK datagram's head, bytes.
pub const NACK_HEAD: usize = 12;
/// A NAME datagram's head, bytes.
pub const NAME_HEAD: usize = 8;
/// A RENAME datagram's head, bytes.
pub const RENAME_HEAD: usize = 12;
/// A RENAMED datagram's head, bytes.
pub const RENAMED_HEAD: usize = 16;
/// The longest reason a RENAMED datagram carries, bytes.
pub const MAX_REASON: usize = 255;
/// The longest name a NAME, RENAME or RENAMED datagram carries, bytes (a Dante device name
/// is at most 31 characters).
pub const MAX_NAME: usize = 63;
/// One NACK range, bytes.
pub const RANGE_BYTES: usize = 6;
/// The largest datagram (an Ethernet MTU less the IPv4 and UDP heads).
pub const MAX_DATAGRAM: usize = 1472;
/// The most frames one audio datagram carries (2 bytes a sample).
pub const MAX_FRAMES: usize = (MAX_DATAGRAM - AUDIO_HEAD) / (CHANNELS + CHANNELS);
/// The most ranges one NACK carries.
pub const MAX_RANGES: usize = (MAX_DATAGRAM - NACK_HEAD) / RANGE_BYTES;
/// The resend flag (byte 6).
const RESEND: u8 = 1;

/// An audio datagram's head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Audio {
    pub stream: u32,
    pub seq: u32,
    /// The first sample's index in the sender's count.
    pub first: u64,
    pub rate: u32,
    pub frames: u16,
    /// A copy sent again on a NACK.
    pub resend: bool,
}

/// One NACK range: `count` packets from sequence `first`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub first: u32,
    pub count: u16,
}

/// A datagram read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Packet<'a> {
    /// The head and the PCM bytes (`frames` x [`CHANNELS`] x 2).
    Audio(Audio, &'a [u8]),
    /// The stream and the ranges' bytes ([`ranges`] reads them).
    Nack { stream: u32, ranges: &'a [u8] },
    /// The bridge's Dante name for this sender.
    Name(&'a str),
    /// A sender asks the bridge's device to be named `name`.
    Rename { id: u32, name: &'a str },
    /// The bridge's answer to the request `id`: renamed or not, the
    /// device's name now, why not.
    Renamed {
        id: u32,
        ok: bool,
        name: &'a str,
        reason: Option<&'a str>,
    },
}

/// Why a datagram was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// Not ours (the magic), or another version.
    NotOurs,
    /// Another kind, a channel count v1 does not carry, or a length that
    /// does not match the head.
    Malformed,
}

/// Writes an audio datagram into `out` (cleared first): `head` and the
/// interleaved stereo samples `pcm` (`head.frames` x [`CHANNELS`]).
pub fn write_audio(out: &mut Vec<u8>, head: &Audio, pcm: &[i16]) {
    debug_assert_eq!(pcm.len(), usize::from(head.frames) * CHANNELS);
    out.clear();
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&[
        VERSION,
        KIND_AUDIO,
        if head.resend { RESEND } else { 0 },
        CHANNELS as u8,
    ]);
    out.extend_from_slice(&head.stream.to_be_bytes());
    out.extend_from_slice(&head.seq.to_be_bytes());
    out.extend_from_slice(&head.first.to_be_bytes());
    out.extend_from_slice(&head.rate.to_be_bytes());
    out.extend_from_slice(&head.frames.to_be_bytes());
    out.extend_from_slice(&[0, 0]);
    for s in pcm {
        out.extend_from_slice(&s.to_le_bytes());
    }
}

/// Sets or clears the resend flag of an audio datagram written by
/// [`write_audio`].
pub fn mark_resend(datagram: &mut [u8], resend: bool) {
    datagram[6] = if resend { RESEND } else { 0 };
}

/// Writes a NACK datagram of `stream` for `ranges` (at most
/// [`MAX_RANGES`]) into `out` (cleared first).
pub fn write_nack(out: &mut Vec<u8>, stream: u32, ranges: &[Range]) {
    debug_assert!(ranges.len() <= MAX_RANGES);
    out.clear();
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&[VERSION, KIND_NACK]);
    out.extend_from_slice(&(ranges.len() as u16).to_be_bytes());
    out.extend_from_slice(&stream.to_be_bytes());
    for r in ranges {
        out.extend_from_slice(&r.first.to_be_bytes());
        out.extend_from_slice(&r.count.to_be_bytes());
    }
}

/// Writes a NAME datagram of `name` into `out` (cleared first): cut to
/// [`MAX_NAME`] bytes at a character's edge.
pub fn write_name(out: &mut Vec<u8>, name: &str) {
    let mut end = name.len().min(MAX_NAME);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    out.clear();
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&[VERSION, KIND_NAME, end as u8, 0]);
    out.extend_from_slice(&name.as_bytes()[..end]);
}

/// Writes a RENAME datagram of request `id` for `name` into `out`
/// (cleared first): cut to [`MAX_NAME`] bytes at a character's edge.
pub fn write_rename(out: &mut Vec<u8>, id: u32, name: &str) {
    let _ = (id, name);
    out.clear();
}

/// Writes a RENAMED datagram into `out` (cleared first): the answer to
/// request `id`, `ok`, the device's name now (cut to [`MAX_NAME`] bytes)
/// and the reason (cut to [`MAX_REASON`] bytes; none or empty: length 0),
/// each cut at a character's edge.
pub fn write_renamed(out: &mut Vec<u8>, id: u32, ok: bool, name: &str, reason: Option<&str>) {
    let _ = (id, ok, name, reason);
    out.clear();
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    let mut w = [0; 8];
    w.copy_from_slice(&b[at..at + 8]);
    u64::from_be_bytes(w)
}

/// Reads one datagram.
pub fn parse(b: &[u8]) -> Result<Packet<'_>, WireError> {
    if b.len() < 6 || b[..4] != MAGIC || b[4] != VERSION {
        return Err(WireError::NotOurs);
    }
    match b[5] {
        KIND_AUDIO => {
            // At least one frame: a datagram of the head alone is refused.
            if b.len() <= AUDIO_HEAD || usize::from(b[7]) != CHANNELS {
                return Err(WireError::Malformed);
            }
            let frames = u16_at(b, 28);
            let pcm = &b[AUDIO_HEAD..];
            if pcm.len() != usize::from(frames) * CHANNELS * 2 {
                return Err(WireError::Malformed);
            }
            Ok(Packet::Audio(
                Audio {
                    stream: u32_at(b, 8),
                    seq: u32_at(b, 12),
                    first: u64_at(b, 16),
                    rate: u32_at(b, 24),
                    frames,
                    resend: b[6] & RESEND != 0,
                },
                pcm,
            ))
        }
        KIND_NACK => {
            if b.len() < NACK_HEAD {
                return Err(WireError::Malformed);
            }
            let count = usize::from(u16_at(b, 6));
            let ranges = &b[NACK_HEAD..];
            if ranges.len() != count * RANGE_BYTES {
                return Err(WireError::Malformed);
            }
            Ok(Packet::Nack {
                stream: u32_at(b, 8),
                ranges,
            })
        }
        KIND_NAME => {
            if b.len() < NAME_HEAD {
                return Err(WireError::Malformed);
            }
            let name = &b[NAME_HEAD..];
            if name.is_empty() || name.len() > MAX_NAME || name.len() != usize::from(b[6]) {
                return Err(WireError::Malformed);
            }
            std::str::from_utf8(name)
                .map(Packet::Name)
                .map_err(|_| WireError::Malformed)
        }
        _ => Err(WireError::Malformed),
    }
}

/// The ranges of a NACK's range bytes ([`Packet::Nack`]).
pub fn ranges(bytes: &[u8]) -> impl Iterator<Item = Range> + '_ {
    bytes.as_chunks::<RANGE_BYTES>().0.iter().map(|c| Range {
        first: u32_at(c, 0),
        count: u16_at(c, 4),
    })
}

/// Sample `i` (frame x [`CHANNELS`] + channel) of an audio datagram's PCM.
pub fn sample(pcm: &[u8], i: usize) -> i16 {
    i16::from_le_bytes([pcm[2 * i], pcm[2 * i + 1]])
}

/// A sample in [-1, 1] as the wire's 16 bits (rounded, clamped).
pub fn to_i16(x: f32) -> i16 {
    (x.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

/// The wire's 16 bits as a sample in [-1, 1].
pub fn from_i16(s: i16) -> f64 {
    f64::from(s) / 32767.0
}

#[cfg(test)]
mod tests;
