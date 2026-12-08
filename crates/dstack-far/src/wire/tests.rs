// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

fn head() -> Audio {
    Audio {
        stream: 0x0102_0304,
        seq: 0xfffe_fffd,
        first: 0x1122_3344_5566_7788,
        rate: 48_000,
        frames: 3,
        resend: false,
    }
}

const PCM: [i16; 6] = [1, -1, 32767, -32768, 256, -257];

#[test]
fn an_audio_datagram_has_the_documented_layout() {
    let mut out = Vec::new();
    write_audio(&mut out, &head(), &PCM);
    // Read with offsets of its own, not with `parse`.
    assert_eq!(&out[0..4], b"DSFR");
    assert_eq!(out[4..8], [1, 1, 0, 2]);
    assert_eq!(out[8..12], [1, 2, 3, 4]);
    assert_eq!(out[12..16], [0xff, 0xfe, 0xff, 0xfd]);
    assert_eq!(
        out[16..24],
        [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]
    );
    assert_eq!(out[24..28], [0, 0, 0xbb, 0x80]);
    assert_eq!(out[28..32], [0, 3, 0, 0]);
    assert_eq!(out[32..36], [1, 0, 0xff, 0xff]);
    assert_eq!(out[36..40], [0xff, 0x7f, 0x00, 0x80]);
    assert_eq!(out.len(), AUDIO_HEAD + 12);
}

#[test]
fn an_audio_datagram_reads_back() {
    let mut out = Vec::new();
    let h = Audio {
        resend: true,
        ..head()
    };
    write_audio(&mut out, &h, &PCM);
    assert_eq!(out[6], 1);
    let Ok(Packet::Audio(read, pcm)) = parse(&out) else {
        panic!("not read: {:?}", parse(&out));
    };
    assert_eq!(read, h);
    let samples: Vec<i16> = (0..6).map(|i| sample(pcm, i)).collect();
    assert_eq!(samples, PCM);
    mark_resend(&mut out, false);
    assert_eq!(out[6], 0);
    let Ok(Packet::Audio(read, _)) = parse(&out) else {
        panic!("not read");
    };
    assert!(!read.resend);
    mark_resend(&mut out, true);
    assert_eq!(out[6], 1);
}

#[test]
fn a_nack_has_the_documented_layout_and_reads_back() {
    let mut out = Vec::new();
    let rs = [
        Range { first: 7, count: 1 },
        Range {
            first: 0xffff_fff0,
            count: 0x0102,
        },
    ];
    write_nack(&mut out, 0x0a0b_0c0d, &rs);
    assert_eq!(&out[0..4], b"DSFR");
    assert_eq!(out[4..12], [1, 2, 0, 2, 0x0a, 0x0b, 0x0c, 0x0d]);
    assert_eq!(out[12..18], [0, 0, 0, 7, 0, 1]);
    assert_eq!(out[18..24], [0xff, 0xff, 0xff, 0xf0, 1, 2]);
    let Ok(Packet::Nack {
        stream,
        ranges: bytes,
    }) = parse(&out)
    else {
        panic!("not read");
    };
    assert_eq!(stream, 0x0a0b_0c0d);
    assert_eq!(ranges(bytes).collect::<Vec<_>>(), rs);
}

#[test]
fn every_refusal_fails_one_check() {
    let mut good = Vec::new();
    write_audio(&mut good, &head(), &PCM);
    assert!(parse(&good).is_ok());
    let with = |at: usize, v: u8| {
        let mut b = good.clone();
        b[at] = v;
        parse(&b).map(|_| ())
    };
    assert_eq!(with(0, b'X'), Err(WireError::NotOurs));
    assert_eq!(with(3, b'X'), Err(WireError::NotOurs));
    assert_eq!(with(4, 2), Err(WireError::NotOurs));
    assert_eq!(with(5, 3), Err(WireError::Malformed));
    assert_eq!(with(7, 1), Err(WireError::Malformed));
    assert_eq!(with(29, 4), Err(WireError::Malformed));
    assert_eq!(with(29, 2), Err(WireError::Malformed));
    let mut zero = good.clone();
    zero[29] = 0;
    zero.truncate(AUDIO_HEAD);
    assert_eq!(parse(&zero), Err(WireError::Malformed));
    assert_eq!(parse(&good[..AUDIO_HEAD - 1]), Err(WireError::Malformed));
    assert_eq!(parse(&good[..5]), Err(WireError::NotOurs));
    assert_eq!(parse(&good[..6]), Err(WireError::Malformed));
    let mut nack = Vec::new();
    write_nack(&mut nack, 1, &[Range { first: 1, count: 1 }]);
    assert!(parse(&nack).is_ok());
    assert_eq!(parse(&nack[..NACK_HEAD - 1]), Err(WireError::Malformed));
    assert_eq!(parse(&nack[..nack.len() - 1]), Err(WireError::Malformed));
    let mut empty = Vec::new();
    write_nack(&mut empty, 1, &[]);
    assert_eq!(empty.len(), NACK_HEAD);
    assert!(matches!(parse(&empty), Ok(Packet::Nack { .. })));
    // The most ranges a NACK holds.
    let most: Vec<Range> = (0..MAX_RANGES as u32)
        .map(|k| Range { first: k, count: 1 })
        .collect();
    write_nack(&mut nack, 1, &most);
    assert_eq!(nack.len(), NACK_HEAD + MAX_RANGES * RANGE_BYTES);
}

const _: () = assert!(NACK_HEAD + MAX_RANGES * RANGE_BYTES <= 1472);
const _: () = assert!(NACK_HEAD + (MAX_RANGES + 1) * RANGE_BYTES > 1472);

#[test]
fn the_bounds_fit_one_datagram() {
    assert_eq!(MAX_FRAMES, 360);
    assert_eq!(MAX_RANGES, 243);
    assert_eq!(AUDIO_HEAD + MAX_FRAMES * 4, 1472);
}

#[test]
fn samples_round_and_clamp() {
    assert_eq!(to_i16(0.0), 0);
    assert_eq!(to_i16(1.0), 32767);
    assert_eq!(to_i16(2.0), 32767);
    assert_eq!(to_i16(-1.0), -32767);
    assert_eq!(to_i16(-3.0), -32767);
    assert_eq!(to_i16(0.5), 16384);
    assert_eq!(to_i16(0.25 / 32767.0), 0);
    assert_eq!(to_i16(0.75 / 32767.0), 1);
    assert_eq!(from_i16(32767), 1.0);
    assert_eq!(from_i16(-32767), -1.0);
    assert!((from_i16(16384) - 0.500_015).abs() < 1e-6);
}

/// dstack #543: the bridge tells the sender its Dante name.
#[test]
fn a_name_has_the_documented_layout_and_reads_back() {
    let mut out = vec![9; 3];
    write_name(&mut out, "zbynek-nb-bridge");
    // Read with offsets of its own, not with `parse`.
    assert_eq!(&out[0..4], b"DSFR");
    assert_eq!(out[4..8], [1, 3, 16, 0]);
    assert_eq!(&out[8..], b"zbynek-nb-bridge");
    assert_eq!(out.len(), NAME_HEAD + 16);
    assert_eq!(parse(&out), Ok(Packet::Name("zbynek-nb-bridge")));
}

#[test]
fn a_long_name_is_cut_at_a_character_s_edge() {
    let mut out = Vec::new();
    write_name(&mut out, &"a".repeat(MAX_NAME + 7));
    assert_eq!(out[6] as usize, MAX_NAME);
    assert_eq!(parse(&out), Ok(Packet::Name(&"a".repeat(MAX_NAME))));
    // A two-byte character across the bound is left out whole.
    let edge = format!("{}é", "b".repeat(MAX_NAME - 1));
    write_name(&mut out, &edge);
    assert_eq!(out[6] as usize, MAX_NAME - 1);
    assert_eq!(parse(&out), Ok(Packet::Name(&"b".repeat(MAX_NAME - 1))));
    // One that ends on the bound stays.
    let fits = format!("{}é", "c".repeat(MAX_NAME - 2));
    write_name(&mut out, &fits);
    assert_eq!(parse(&out), Ok(Packet::Name(fits.as_str())));
}

#[test]
fn every_name_refusal_fails_one_check() {
    let mut good = Vec::new();
    write_name(&mut good, "nb-bridge");
    assert!(parse(&good).is_ok());
    let with = |at: usize, v: u8| {
        let mut b = good.clone();
        b[at] = v;
        parse(&b).map(|_| ())
    };
    // The length byte off the bytes that follow, either way.
    assert_eq!(with(6, 8), Err(WireError::Malformed));
    assert_eq!(with(6, 10), Err(WireError::Malformed));
    // Not UTF-8.
    assert_eq!(with(8, 0xff), Err(WireError::Malformed));
    // No name.
    let mut empty = good[..NAME_HEAD].to_vec();
    empty[6] = 0;
    assert_eq!(parse(&empty), Err(WireError::Malformed));
    // Shorter than the head.
    assert_eq!(parse(&good[..NAME_HEAD - 1]), Err(WireError::Malformed));
    // Past the bound, though the length matches.
    let mut long = good[..NAME_HEAD].to_vec();
    long[6] = (MAX_NAME + 1) as u8;
    long.extend(std::iter::repeat_n(b'x', MAX_NAME + 1));
    assert_eq!(parse(&long), Err(WireError::Malformed));
    long.truncate(NAME_HEAD + MAX_NAME);
    long[6] = MAX_NAME as u8;
    assert!(parse(&long).is_ok());
    // Another kind past RENAMED is still refused.
    assert_eq!(with(5, KIND_RENAMED + 1), Err(WireError::Malformed));
}

/// dstack #543 (dcontroller#217): the sender asks the bridge's device for
/// a name.
#[test]
fn a_rename_has_the_documented_layout_and_reads_back() {
    let mut out = vec![9; 3];
    write_rename(&mut out, 0x0102_0304, "choir");
    assert_eq!(&out[0..4], b"DSFR");
    assert_eq!(out[4..8], [1, 4, 5, 0]);
    assert_eq!(out[8..12], [1, 2, 3, 4]);
    assert_eq!(&out[12..], b"choir");
    assert_eq!(out.len(), RENAME_HEAD + 5);
    assert_eq!(
        parse(&out),
        Ok(Packet::Rename {
            id: 0x0102_0304,
            name: "choir"
        })
    );
    // Cut at a character's edge, as NAME.
    let edge = format!("{}é", "b".repeat(MAX_NAME - 1));
    write_rename(&mut out, 1, &edge);
    assert_eq!(out[6] as usize, MAX_NAME - 1);
    assert_eq!(
        parse(&out),
        Ok(Packet::Rename {
            id: 1,
            name: &"b".repeat(MAX_NAME - 1)
        })
    );
}

#[test]
fn every_rename_refusal_fails_one_check() {
    let mut good = Vec::new();
    write_rename(&mut good, 7, "choir");
    assert!(parse(&good).is_ok());
    let with = |at: usize, v: u8| {
        let mut b = good.clone();
        b[at] = v;
        parse(&b).map(|_| ())
    };
    // The length byte off the bytes that follow, either way.
    assert_eq!(with(6, 4), Err(WireError::Malformed));
    assert_eq!(with(6, 6), Err(WireError::Malformed));
    // Not UTF-8.
    assert_eq!(with(12, 0xff), Err(WireError::Malformed));
    // No name.
    let mut empty = good[..RENAME_HEAD].to_vec();
    empty[6] = 0;
    assert_eq!(parse(&empty), Err(WireError::Malformed));
    // Shorter than the head.
    assert_eq!(parse(&good[..RENAME_HEAD - 1]), Err(WireError::Malformed));
    // Past the bound, though the length matches.
    let mut long = good[..RENAME_HEAD].to_vec();
    long[6] = (MAX_NAME + 1) as u8;
    long.extend(std::iter::repeat_n(b'x', MAX_NAME + 1));
    assert_eq!(parse(&long), Err(WireError::Malformed));
    long.truncate(RENAME_HEAD + MAX_NAME);
    long[6] = MAX_NAME as u8;
    assert!(parse(&long).is_ok());
}

/// The bridge's answer: renamed or not, the name now, the reason.
#[test]
fn a_renamed_has_the_documented_layout_and_reads_back() {
    let mut out = vec![9; 3];
    write_renamed(&mut out, 0x0a0b_0c0d, false, "nb-bridge", Some("taken"));
    assert_eq!(&out[0..4], b"DSFR");
    assert_eq!(out[4..8], [1, 5, 0, 9]);
    assert_eq!(out[8..12], [0x0a, 0x0b, 0x0c, 0x0d]);
    assert_eq!(out[12..16], [0, 5, 0, 0]);
    assert_eq!(&out[16..25], b"nb-bridge");
    assert_eq!(&out[25..], b"taken");
    assert_eq!(out.len(), RENAMED_HEAD + 9 + 5);
    assert_eq!(
        parse(&out),
        Ok(Packet::Renamed {
            id: 0x0a0b_0c0d,
            ok: false,
            name: "nb-bridge",
            reason: Some("taken")
        })
    );
    // Renamed, no reason.
    write_renamed(&mut out, 3, true, "choir", None);
    assert_eq!(out[6], 1);
    assert_eq!(
        parse(&out),
        Ok(Packet::Renamed {
            id: 3,
            ok: true,
            name: "choir",
            reason: None
        })
    );
    // No name, and an empty reason is none.
    write_renamed(&mut out, 4, false, "", Some(""));
    assert_eq!(out.len(), RENAMED_HEAD);
    assert_eq!(
        parse(&out),
        Ok(Packet::Renamed {
            id: 4,
            ok: false,
            name: "",
            reason: None
        })
    );
}

#[test]
fn a_long_reason_and_a_long_name_are_cut_at_a_character_s_edge() {
    let mut out = Vec::new();
    let reason = format!("{}é", "r".repeat(MAX_REASON - 1));
    let name = "n".repeat(MAX_NAME + 3);
    write_renamed(&mut out, 1, false, &name, Some(&reason));
    assert_eq!(out[7] as usize, MAX_NAME);
    assert_eq!(
        u16::from_be_bytes([out[12], out[13]]) as usize,
        MAX_REASON - 1
    );
    let cut = "r".repeat(MAX_REASON - 1);
    assert_eq!(
        parse(&out),
        Ok(Packet::Renamed {
            id: 1,
            ok: false,
            name: &"n".repeat(MAX_NAME),
            reason: Some(cut.as_str())
        })
    );
    // A reason of exactly the bound stays whole.
    let fits = "r".repeat(MAX_REASON);
    write_renamed(&mut out, 1, false, "a", Some(&format!("{fits}x")));
    assert_eq!(
        parse(&out),
        Ok(Packet::Renamed {
            id: 1,
            ok: false,
            name: "a",
            reason: Some(fits.as_str())
        })
    );
}

#[test]
fn every_renamed_refusal_fails_one_check() {
    let mut good = Vec::new();
    write_renamed(&mut good, 7, true, "choir", Some("ok"));
    assert!(parse(&good).is_ok());
    let with = |at: usize, v: u8| {
        let mut b = good.clone();
        b[at] = v;
        parse(&b).map(|_| ())
    };
    // The name's length off, either way.
    assert_eq!(with(7, 4), Err(WireError::Malformed));
    assert_eq!(with(7, 6), Err(WireError::Malformed));
    // The reason's length off, either way (its high byte too).
    assert_eq!(with(13, 1), Err(WireError::Malformed));
    assert_eq!(with(13, 3), Err(WireError::Malformed));
    assert_eq!(with(12, 1), Err(WireError::Malformed));
    // The name or the reason not UTF-8.
    assert_eq!(with(16, 0xff), Err(WireError::Malformed));
    assert_eq!(with(21, 0xff), Err(WireError::Malformed));
    // Shorter than the head.
    assert_eq!(parse(&good[..RENAMED_HEAD - 1]), Err(WireError::Malformed));
    // A name past the bound, though the lengths match.
    let mut long = Vec::new();
    write_renamed(&mut long, 7, true, "", None);
    long[7] = (MAX_NAME + 1) as u8;
    long.extend(std::iter::repeat_n(b'x', MAX_NAME + 1));
    assert_eq!(parse(&long), Err(WireError::Malformed));
    long.truncate(RENAMED_HEAD + MAX_NAME);
    long[7] = MAX_NAME as u8;
    assert!(parse(&long).is_ok());
    // A reason past the bound.
    let mut long = Vec::new();
    write_renamed(&mut long, 7, true, "", None);
    long[12..14].copy_from_slice(&((MAX_REASON + 1) as u16).to_be_bytes());
    long.extend(std::iter::repeat_n(b'y', MAX_REASON + 1));
    assert_eq!(parse(&long), Err(WireError::Malformed));
    long.truncate(RENAMED_HEAD + MAX_REASON);
    long[12..14].copy_from_slice(&(MAX_REASON as u16).to_be_bytes());
    assert!(parse(&long).is_ok());
}
