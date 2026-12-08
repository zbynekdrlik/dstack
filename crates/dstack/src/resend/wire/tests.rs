// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

/// The head's bytes, written by hand (never by the code under test).
fn head_bytes(kind: u8, port: u16) -> Vec<u8> {
    let mut b = b"DSRS".to_vec();
    b.push(1);
    b.push(kind);
    b.extend_from_slice(&port.to_be_bytes());
    b
}

#[test]
fn a_hello_is_the_head_alone() {
    let mut out = vec![9; 40];
    write_hello(&mut out, 0x7468);
    assert_eq!(out, head_bytes(1, 0x7468));
    assert_eq!(parse(&out), Ok(Datagram::Hello { flow_port: 0x7468 }));
    // One byte more or less is no HELLO.
    let mut long = out.clone();
    long.push(0);
    assert_eq!(parse(&long), Err(WireError::Malformed));
    assert_eq!(parse(&out[..7]), Err(WireError::NotOurs));
}

#[test]
fn a_welcome_carries_the_status_the_history_and_the_lease() {
    let w = Welcome {
        flow_port: 29_801,
        status: Status::NoFlow,
        history: 0x0102,
        lease_ms: 0x0304_0506,
    };
    let mut out = Vec::new();
    write_welcome(&mut out, &w);
    let mut want = head_bytes(2, 29_801);
    want.extend_from_slice(&[1, 0, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06]);
    assert_eq!(out, want);
    assert_eq!(parse(&out), Ok(Datagram::Welcome(w)));
    let granted = Welcome {
        status: Status::Granted,
        ..w
    };
    write_welcome(&mut out, &granted);
    assert_eq!(out[8], 0);
    assert_eq!(parse(&out), Ok(Datagram::Welcome(granted)));
    let wide = Welcome {
        status: Status::TooWide,
        ..w
    };
    write_welcome(&mut out, &wide);
    assert_eq!(out[8], 2);
    assert_eq!(parse(&out), Ok(Datagram::Welcome(wide)));
    // An unknown status, or another length, is refused.
    out[8] = 3;
    assert_eq!(parse(&out), Err(WireError::Malformed));
    out[8] = 0;
    assert_eq!(parse(&out[..15]), Err(WireError::Malformed));
}

#[test]
fn a_nack_lists_its_ranges_by_stamp() {
    let rs = [
        Range {
            secs: 0x0a0b_0c0d,
            sub: 95_968,
            count: 3,
        },
        Range {
            secs: 7,
            sub: 0,
            count: 0xfffe,
        },
        Range {
            secs: u32::MAX,
            sub: 1,
            count: 1,
        },
    ];
    let mut out = Vec::new();
    write_nack(&mut out, 31_000, &rs);
    let mut want = head_bytes(3, 31_000);
    want.extend_from_slice(&[0, 3]);
    for r in &rs {
        want.extend_from_slice(&r.secs.to_be_bytes());
        want.extend_from_slice(&r.sub.to_be_bytes());
        want.extend_from_slice(&r.count.to_be_bytes());
    }
    assert_eq!(out, want);
    let Ok(Datagram::Nack {
        flow_port,
        ranges: bytes,
    }) = parse(&out)
    else {
        panic!("not a NACK: {:?}", parse(&out));
    };
    assert_eq!(flow_port, 31_000);
    assert_eq!(ranges(bytes).collect::<Vec<_>>(), rs);
}

#[test]
fn a_nack_s_length_must_match_its_count() {
    let r = Range {
        secs: 1,
        sub: 2,
        count: 3,
    };
    let mut out = Vec::new();
    write_nack(&mut out, 1, &[r, r]);
    assert_eq!(out.len(), NACK_HEAD + 2 * RANGE_BYTES);
    assert!(parse(&out).is_ok());
    assert_eq!(parse(&out[..out.len() - 1]), Err(WireError::Malformed));
    let mut long = out.clone();
    long.push(0);
    assert_eq!(parse(&long), Err(WireError::Malformed));
    // No range is a NACK of nothing (well-formed); a head without the count
    // is refused.
    write_nack(&mut out, 1, &[]);
    assert_eq!(
        parse(&out),
        Ok(Datagram::Nack {
            flow_port: 1,
            ranges: &[]
        })
    );
    assert_eq!(parse(&out[..9]), Err(WireError::Malformed));
}

#[test]
fn a_nack_holds_at_most_sixteen_ranges() {
    let r = Range {
        secs: 1,
        sub: 0,
        count: 1,
    };
    let mut out = Vec::new();
    write_nack(&mut out, 5, &[r; MAX_RANGES]);
    assert!(parse(&out).is_ok(), "16 ranges");
    // 17 ranges, written by hand with a matching length.
    let mut seventeen = head_bytes(3, 5);
    seventeen.extend_from_slice(&17u16.to_be_bytes());
    for _ in 0..17 {
        seventeen.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 0, 0, 1]);
    }
    assert_eq!(parse(&seventeen), Err(WireError::Malformed));
}

#[test]
fn a_resend_carries_the_dante_packet_byte_for_byte() {
    let packet: Vec<u8> = (0..201u32).map(|i| (i * 7) as u8).collect();
    let mut out = Vec::new();
    write_resend(&mut out, 29_802, &packet);
    let mut want = head_bytes(4, 29_802);
    want.extend_from_slice(&packet);
    assert_eq!(out, want);
    assert_eq!(
        parse(&out),
        Ok(Datagram::Resend {
            flow_port: 29_802,
            packet: &packet
        })
    );
    // At least a Dante packet's header: 9 bytes pass, 8 do not.
    write_resend(&mut out, 1, &packet[..MEDIA_HEADER]);
    assert!(parse(&out).is_ok());
    assert_eq!(parse(&out[..out.len() - 1]), Err(WireError::Malformed));
}

#[test]
fn another_magic_version_or_kind_is_refused() {
    let mut out = Vec::new();
    write_hello(&mut out, 1);
    for at in 0..4 {
        let mut b = out.clone();
        b[at] ^= 0x20;
        assert_eq!(parse(&b), Err(WireError::NotOurs), "magic byte {at}");
    }
    let mut b = out.clone();
    b[4] = 2;
    assert_eq!(parse(&b), Err(WireError::NotOurs), "version 2");
    for kind in [0, 5, 0xff] {
        let mut b = out.clone();
        b[5] = kind;
        assert_eq!(parse(&b), Err(WireError::Malformed), "kind {kind}");
    }
    assert_eq!(parse(&[]), Err(WireError::NotOurs));
    // A far datagram (DSFR) is not ours.
    assert_eq!(parse(b"DSFR\x01\x02\x00\x00"), Err(WireError::NotOurs));
}

#[test]
fn the_largest_resent_packet_fills_one_datagram() {
    assert_eq!(MAX_RESENT_PACKET, 1464);
    let packet = vec![0x55; MAX_RESENT_PACKET];
    let mut out = Vec::new();
    write_resend(&mut out, 1, &packet);
    assert_eq!(out.len(), crate::wire::MAX_DATAGRAM);
}
