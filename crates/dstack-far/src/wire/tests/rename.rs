// SPDX-License-Identifier: MIT OR Apache-2.0

//! dstack #543 (dcontroller#217 shape v3): PLAN, PLANNED, RENAME, RENAMED,
//! read with offsets of their own before `parse`.

use super::*;

fn list(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

#[test]
fn a_plan_and_a_rename_have_the_documented_layout_and_read_back() {
    let mut out = vec![9; 3];
    write_plan(&mut out, 0x0102_0304, "choir");
    assert_eq!(&out[0..4], b"DSFR");
    assert_eq!(out[4..8], [1, 4, 5, 0]);
    assert_eq!(out[8..12], [1, 2, 3, 4]);
    assert_eq!(&out[12..], b"choir");
    assert_eq!(out.len(), ASK_HEAD + 5);
    assert_eq!(
        parse(&out),
        Ok(Packet::Plan {
            id: 0x0102_0304,
            name: "choir"
        })
    );
    write_rename(&mut out, 7, "choir", true);
    assert_eq!(out[4..8], [1, 6, 5, 1]);
    assert_eq!(
        parse(&out),
        Ok(Packet::Rename {
            id: 7,
            name: "choir",
            reroute: true
        })
    );
    write_rename(&mut out, 7, "choir", false);
    assert_eq!(out[7], 0);
    assert_eq!(
        parse(&out),
        Ok(Packet::Rename {
            id: 7,
            name: "choir",
            reroute: false
        })
    );
    // A plan's flags byte is ignored; cut at a character's edge.
    let edge = format!("{}é", "b".repeat(MAX_NAME - 1));
    write_plan(&mut out, 1, &edge);
    out[7] = 1;
    assert_eq!(out[6] as usize, MAX_NAME - 1);
    assert_eq!(
        parse(&out),
        Ok(Packet::Plan {
            id: 1,
            name: &"b".repeat(MAX_NAME - 1)
        })
    );
}

#[test]
fn every_ask_refusal_fails_one_check() {
    for kind in [KIND_PLAN, KIND_RENAME] {
        let mut good = Vec::new();
        write_rename(&mut good, 7, "choir", false);
        good[5] = kind;
        assert!(parse(&good).is_ok());
        let with = |at: usize, v: u8| {
            let mut b = good.clone();
            b[at] = v;
            parse(&b).map(|_| ())
        };
        assert_eq!(with(6, 4), Err(WireError::Malformed));
        assert_eq!(with(6, 6), Err(WireError::Malformed));
        assert_eq!(with(12, 0xff), Err(WireError::Malformed));
        let mut empty = good[..ASK_HEAD].to_vec();
        empty[6] = 0;
        assert_eq!(parse(&empty), Err(WireError::Malformed));
        assert_eq!(parse(&good[..ASK_HEAD - 1]), Err(WireError::Malformed));
        let mut long = good[..ASK_HEAD].to_vec();
        long[6] = (MAX_NAME + 1) as u8;
        long.extend(std::iter::repeat_n(b'x', MAX_NAME + 1));
        assert_eq!(parse(&long), Err(WireError::Malformed));
        long.truncate(ASK_HEAD + MAX_NAME);
        long[6] = MAX_NAME as u8;
        assert!(parse(&long).is_ok());
    }
}

#[test]
fn an_answer_has_the_documented_layout_and_reads_back() {
    let mut out = vec![9; 3];
    write_planned(
        &mut out,
        0x0a0b_0c0d,
        true,
        "nb-bridge",
        Some("host"),
        &list(&["rx-a", "rx-bb"]),
    );
    assert_eq!(&out[0..4], b"DSFR");
    assert_eq!(out[4..8], [1, 5, 1, 9]);
    assert_eq!(out[8..12], [0x0a, 0x0b, 0x0c, 0x0d]);
    assert_eq!(out[12..16], [0, 4, 2, 0]);
    assert_eq!(&out[16..25], b"nb-bridge");
    assert_eq!(&out[25..29], b"host");
    assert_eq!(&out[29..], b"\x04rx-a\x05rx-bb");
    let Ok(Packet::Planned(a)) = parse(&out) else {
        panic!("a PLANNED");
    };
    assert_eq!(
        (a.id, a.ok, a.name, a.reason),
        (0x0a0b_0c0d, true, "nb-bridge", Some("host"))
    );
    assert_eq!(a.names.to_vec(), list(&["rx-a", "rx-bb"]));
    // RENAMED: its own kind; no reason, no list, not ok.
    write_renamed(&mut out, 3, false, "x", None, &[]);
    assert_eq!(out[4..8], [1, 7, 0, 1]);
    assert_eq!(out.len(), ANSWER_HEAD + 1);
    let Ok(Packet::Renamed(a)) = parse(&out) else {
        panic!("a RENAMED");
    };
    assert_eq!((a.id, a.ok, a.name, a.reason), (3, false, "x", None));
    assert_eq!(a.names.to_vec(), Vec::<String>::new());
    // An empty reason is none; an answer with no name at all reads.
    write_renamed(&mut out, 4, true, "", Some(""), &[]);
    assert_eq!(out.len(), ANSWER_HEAD);
    assert!(matches!(
        parse(&out),
        Ok(Packet::Renamed(Answer {
            id: 4,
            ok: true,
            name: "",
            reason: None,
            ..
        }))
    ));
}

#[test]
fn an_answer_s_parts_are_cut_to_their_bounds() {
    let mut out = Vec::new();
    let reason = format!("{}é", "r".repeat(MAX_REASON - 1));
    let names: Vec<String> = (0..MAX_NAMES + 3)
        .map(|i| format!("{i:02}{}", "n".repeat(MAX_NAME)))
        .chain([String::new()])
        .collect();
    write_renamed(
        &mut out,
        1,
        true,
        &"m".repeat(MAX_NAME + 1),
        Some(&reason),
        &names,
    );
    assert_eq!(out[7] as usize, MAX_NAME);
    assert_eq!(
        u16::from_be_bytes([out[12], out[13]]) as usize,
        MAX_REASON - 1
    );
    assert_eq!(out[14] as usize, MAX_NAMES);
    let Ok(Packet::Renamed(a)) = parse(&out) else {
        panic!("a RENAMED");
    };
    assert_eq!(a.reason, Some("r".repeat(MAX_REASON - 1).as_str()));
    let read = a.names.to_vec();
    assert_eq!(read.len(), MAX_NAMES);
    assert!(read.iter().all(|n| n.len() == MAX_NAME), "{read:?}");
    assert_eq!(read[1], format!("01{}", "n".repeat(MAX_NAME - 2)));
    // An empty name is left out of the list (a list entry is never empty).
    write_planned(&mut out, 1, true, "a", None, &list(&["", "rx", ""]));
    let Ok(Packet::Planned(a)) = parse(&out) else {
        panic!("a PLANNED");
    };
    assert_eq!(a.names.to_vec(), list(&["rx"]));
    // A reason of exactly the bound stays whole.
    let fits = "r".repeat(MAX_REASON);
    write_planned(&mut out, 1, true, "a", Some(&format!("{fits}x")), &[]);
    let Ok(Packet::Planned(a)) = parse(&out) else {
        panic!("a PLANNED");
    };
    assert_eq!(a.reason, Some(fits.as_str()));
}

#[test]
fn every_answer_refusal_fails_one_check() {
    let mut good = Vec::new();
    write_planned(&mut good, 7, true, "choir", Some("ok"), &list(&["rx"]));
    // 16 head, 5 name, 2 reason, then 1 + 2 list.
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
    // The list's count off, either way.
    assert_eq!(with(14, 0), Err(WireError::Malformed));
    assert_eq!(with(14, 2), Err(WireError::Malformed));
    // An entry's length off, either way, or 0.
    assert_eq!(with(23, 1), Err(WireError::Malformed));
    assert_eq!(with(23, 3), Err(WireError::Malformed));
    assert_eq!(with(23, 0), Err(WireError::Malformed));
    // The name, the reason or an entry not UTF-8.
    assert_eq!(with(16, 0xff), Err(WireError::Malformed));
    assert_eq!(with(21, 0xff), Err(WireError::Malformed));
    assert_eq!(with(24, 0xff), Err(WireError::Malformed));
    // Shorter than the head.
    assert_eq!(parse(&good[..ANSWER_HEAD - 1]), Err(WireError::Malformed));
    // Past each bound, though the lengths match.
    let mut long = Vec::new();
    write_renamed(&mut long, 7, true, "", None, &[]);
    long[7] = (MAX_NAME + 1) as u8;
    long.extend(std::iter::repeat_n(b'x', MAX_NAME + 1));
    assert_eq!(parse(&long), Err(WireError::Malformed));
    long.truncate(ANSWER_HEAD + MAX_NAME);
    long[7] = MAX_NAME as u8;
    assert!(parse(&long).is_ok());
    let mut long = Vec::new();
    write_renamed(&mut long, 7, true, "", None, &[]);
    long[12..14].copy_from_slice(&((MAX_REASON + 1) as u16).to_be_bytes());
    long.extend(std::iter::repeat_n(b'y', MAX_REASON + 1));
    assert_eq!(parse(&long), Err(WireError::Malformed));
    long.truncate(ANSWER_HEAD + MAX_REASON);
    long[12..14].copy_from_slice(&(MAX_REASON as u16).to_be_bytes());
    assert!(parse(&long).is_ok());
    let mut many = Vec::new();
    write_renamed(&mut many, 7, true, "", None, &[]);
    many[14] = (MAX_NAMES + 1) as u8;
    for _ in 0..=MAX_NAMES {
        many.extend([1, b'z']);
    }
    assert_eq!(parse(&many), Err(WireError::Malformed));
    many[14] = MAX_NAMES as u8;
    many.truncate(many.len() - 2);
    assert!(parse(&many).is_ok());
    let mut entry = Vec::new();
    write_renamed(&mut entry, 7, true, "", None, &[]);
    entry[14] = 1;
    entry.push((MAX_NAME + 1) as u8);
    entry.extend(std::iter::repeat_n(b'e', MAX_NAME + 1));
    assert_eq!(parse(&entry), Err(WireError::Malformed));
    entry[ANSWER_HEAD] = MAX_NAME as u8;
    entry.pop();
    assert!(parse(&entry).is_ok());
}
