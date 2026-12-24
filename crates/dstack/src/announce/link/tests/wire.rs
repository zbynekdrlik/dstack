// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The link's frames: each message's bytes, read back, and what a reader
//! refuses.

use super::super::wire::*;
use crate::announce::mdns::Datagram;
use crate::announce::{ARC_SERVICE, CHAN_SERVICE, CMC_SERVICE, DBC_SERVICE, ServiceRecord};
use std::net::{Ipv4Addr, SocketAddrV4};

/// A synthetic address (public repository).
const IP: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 10);

fn record() -> ServiceRecord {
    ServiceRecord {
        service: CMC_SERVICE,
        instance: "link-test".into(),
        host: "link-test.local.".into(),
        ip: IP,
        port: 8800,
        // The CMC record's two empty entries last, kept byte for byte.
        txt: vec![
            "id=0a".into(),
            "cmcp_vers=1.2.0".into(),
            String::new(),
            String::new(),
        ],
    }
}

#[test]
fn a_hello_s_bytes_are_its_fields_in_order() {
    let hello = ToHub::Hello {
        proto: 0x0102,
        version: "0.6".into(),
        app: "ob".into(),
        ip: IP,
    };
    let bytes = hello.encode().unwrap();
    assert_eq!(
        bytes,
        [
            0x01, 0x01, 0x02, 0, 3, b'0', b'.', b'6', 0, 2, b'o', b'b', 10, 0, 0, 10
        ]
    );
    assert_eq!(ToHub::decode(&bytes), Ok(hello));
}

#[test]
fn a_record_s_bytes_carry_every_field_and_txt_in_order() {
    let rec = record();
    let bytes = ToHub::Register(rec.clone()).encode().unwrap();
    assert_eq!(bytes[0], 0x02);
    // The service, then the instance.
    let service = CMC_SERVICE.as_bytes();
    assert_eq!(
        &bytes[1..3],
        &u16::try_from(service.len()).unwrap().to_be_bytes()
    );
    assert_eq!(&bytes[3..3 + service.len()], service);
    // The end: the port, four TXT strings, the last two empty.
    let tail = &bytes[bytes.len() - 4..];
    assert_eq!(tail, [0, 0, 0, 0]);
    assert_eq!(ToHub::decode(&bytes), Ok(ToHub::Register(rec)));
}

#[test]
fn every_message_reads_back_as_it_was() {
    for service in [ARC_SERVICE, CMC_SERVICE, CHAN_SERVICE, DBC_SERVICE] {
        let rec = ServiceRecord {
            service,
            ..record()
        };
        let m = ToHub::Register(rec);
        assert_eq!(ToHub::decode(&m.encode().unwrap()), Ok(m));
    }
    for m in [
        ToHub::Unregister {
            fullname: "a._netaudio-arc._udp.local.".into(),
        },
        ToHub::Listen,
        ToHub::Ping,
        ToHub::Sync { id: 0x0102_0304 },
    ] {
        assert_eq!(ToHub::decode(&m.encode().unwrap()), Ok(m));
    }
    for m in [
        ToDevice::Welcome {
            proto: PROTO,
            version: "x".into(),
        },
        ToDevice::Synced { id: u32::MAX },
        ToDevice::Heard(Datagram {
            bytes: vec![1, 2, 3],
            from: SocketAddrV4::new(IP, 5353),
        }),
        ToDevice::Heard(Datagram {
            bytes: Vec::new(),
            from: SocketAddrV4::new(IP, 1),
        }),
        ToDevice::Refused { why: "no".into() },
    ] {
        assert_eq!(ToDevice::decode(&m.encode().unwrap()), Ok(m));
    }
}

#[test]
fn the_fixed_frames_have_their_tags_and_ids() {
    assert_eq!(ToHub::Listen.encode().unwrap(), [0x04]);
    assert_eq!(ToHub::Ping.encode().unwrap(), [0x05]);
    assert_eq!(
        ToHub::Sync { id: 0x0102_0304 }.encode().unwrap(),
        [0x06, 1, 2, 3, 4]
    );
    assert_eq!(
        ToDevice::Synced { id: 7 }.encode().unwrap(),
        [0x82, 0, 0, 0, 7]
    );
    let heard = ToDevice::Heard(Datagram {
        bytes: vec![9],
        from: SocketAddrV4::new(IP, 0x14e9),
    });
    assert_eq!(heard.encode().unwrap(), [0x83, 10, 0, 0, 10, 0x14, 0xe9, 9]);
    let welcome = ToDevice::Welcome {
        proto: 1,
        version: "v".into(),
    };
    assert_eq!(welcome.encode().unwrap(), [0x81, 0, 1, 0, 1, b'v']);
    let refused = ToDevice::Refused { why: "n".into() };
    assert_eq!(refused.encode().unwrap(), [0x84, 0, 1, b'n']);
    let gone = ToHub::Unregister {
        fullname: "a".into(),
    };
    assert_eq!(gone.encode().unwrap(), [0x03, 0, 1, b'a']);
}

#[test]
fn a_record_of_another_service_type_is_refused() {
    let mut bytes = ToHub::Register(record()).encode().unwrap();
    // `_netaudio-cmc` becomes `_netaudio-xmc`: same length, not ours.
    let at = bytes.windows(4).position(|w| w == b"-cmc").unwrap();
    bytes[at + 1] = b'x';
    assert_eq!(
        ToHub::decode(&bytes),
        Err(WireError::Service("_netaudio-xmc._udp.local.".into()))
    );
    assert_eq!(service_of(CHAN_SERVICE), Some(CHAN_SERVICE));
    assert_eq!(service_of("_http._tcp.local."), None);
    assert_eq!(
        service_of("_NETAUDIO-ARC._udp.local."),
        None,
        "exactly ours"
    );
}

#[test]
fn a_short_frame_an_unknown_tag_and_trailing_bytes_are_refused() {
    let bytes = ToHub::Register(record()).encode().unwrap();
    for cut in 1..bytes.len() {
        assert_eq!(ToHub::decode(&bytes[..cut]), Err(WireError::Short), "{cut}");
    }
    assert_eq!(ToHub::decode(&[]), Err(WireError::Empty));
    assert_eq!(ToDevice::decode(&[]), Err(WireError::Empty));
    assert_eq!(ToHub::decode(&[0x7f]), Err(WireError::Tag(0x7f)));
    assert_eq!(ToDevice::decode(&[0x01]), Err(WireError::Tag(0x01)));
    assert_eq!(ToHub::decode(&[0x05, 0]), Err(WireError::Trailing(1)));
    assert_eq!(
        ToDevice::decode(&[0x82, 0, 0, 0, 1, 2, 3]),
        Err(WireError::Trailing(2))
    );
    assert_eq!(ToDevice::decode(&[0x82, 0, 0, 1]), Err(WireError::Short));
    assert_eq!(
        ToHub::decode(&[0x03, 0, 2, 0xff, 0xfe]),
        Err(WireError::Utf8)
    );
}

#[test]
fn a_frame_past_its_length_s_limit_is_refused() {
    let long = "x".repeat(MAX_FRAME);
    let m = ToHub::Unregister { fullname: long };
    assert_eq!(m.encode(), Err(WireError::TooLong));
    // The longest frame that fits: tag, length, string.
    let fits = "x".repeat(MAX_FRAME - 3);
    let m = ToHub::Unregister { fullname: fits };
    assert_eq!(m.encode().unwrap().len(), MAX_FRAME);
    let mut many = record();
    many.txt = vec![String::new(); usize::from(u16::MAX) + 1];
    assert_eq!(ToHub::Register(many).encode(), Err(WireError::TooLong));
    let mut out = Vec::new();
    let refused = write_frame(&mut out, &vec![0; MAX_FRAME + 1]).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::InvalidInput);
    assert!(out.is_empty());
}

#[test]
fn frames_come_whole_however_the_stream_cuts_them() {
    let mut stream = Vec::new();
    write_frame(&mut stream, &ToHub::Ping.encode().unwrap()).unwrap();
    write_frame(&mut stream, &ToHub::Sync { id: 9 }.encode().unwrap()).unwrap();
    assert_eq!(stream[..3], [0, 1, 0x05]);
    for step in 1..stream.len() {
        let mut frames = Frames::default();
        let mut got = Vec::new();
        for chunk in stream.chunks(step) {
            frames.push(chunk);
            while let Some(f) = frames.take().unwrap() {
                got.push(ToHub::decode(&f).unwrap());
            }
        }
        assert_eq!(got, [ToHub::Ping, ToHub::Sync { id: 9 }], "{step}");
        assert_eq!(frames.take(), Ok(None));
    }
    let mut frames = Frames::default();
    frames.push(&[0, 0, 5]);
    assert_eq!(frames.take(), Err(WireError::Empty));
}

#[test]
fn a_read_adds_what_came_and_says_how_much() {
    let mut frames = Frames::default();
    let mut src: &[u8] = &[0, 1, 0x05];
    assert_eq!(read_into(&mut src, &mut frames).unwrap(), 3);
    assert_eq!(frames.take(), Ok(Some(vec![0x05])));
    assert_eq!(read_into(&mut src, &mut frames).unwrap(), 0, "the end");
}

#[test]
fn a_query_and_its_answer_carry_the_tag_and_the_dns_bytes_whole() {
    let dns = vec![0x12, 0x34, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 9];
    let q = ToHub::Query {
        tag: 0x0102_0304,
        dns: dns.clone(),
    };
    let bytes = q.encode().unwrap();
    assert_eq!(&bytes[..5], [0x07, 1, 2, 3, 4]);
    assert_eq!(&bytes[5..], &dns[..]);
    assert_eq!(ToHub::decode(&bytes), Ok(q));
    let a = ToDevice::Answer {
        tag: 7,
        from: SocketAddrV4::new(IP, 5353),
        dns: dns.clone(),
    };
    let bytes = a.encode().unwrap();
    assert_eq!(&bytes[..11], [0x85, 0, 0, 0, 7, 10, 0, 0, 10, 0x14, 0xe9]);
    assert_eq!(&bytes[11..], &dns[..]);
    assert_eq!(ToDevice::decode(&bytes), Ok(a));
    // A query or an answer cut inside its fixed fields is refused.
    assert_eq!(ToHub::decode(&[0x07, 0, 0]), Err(WireError::Short));
    assert_eq!(
        ToDevice::decode(&[0x85, 0, 0, 0, 7, 10, 0]),
        Err(WireError::Short)
    );
    // A query past a frame is not encoded.
    let long = ToHub::Query {
        tag: 1,
        dns: vec![0; MAX_FRAME],
    };
    assert_eq!(long.encode(), Err(WireError::TooLong));
}

#[test]
fn the_protocol_with_the_relay_is_2_and_the_hub_serves_1_too() {
    assert_eq!(PROTO, 2);
    assert_eq!(MIN_PROTO, 1);
}

#[test]
fn the_renamed_records_are_read_back_and_only_a_device_that_knows_them_is_told() {
    use crate::announce::names::Renamed;
    let one = |n: u8| Renamed {
        record: format!("a{n}"),
        now: format!("a{n} (2)"),
        by: "x".into(),
    };
    let msg = ToDevice::Renamed(vec![one(1)]);
    let bytes = msg.encode().unwrap();
    assert_eq!(
        bytes,
        [
            0x87, 0, 1, 0, 2, b'a', b'1', 0, 6, b'a', b'1', b' ', b'(', b'2', b')', 0, 1, b'x'
        ]
    );
    assert_eq!(ToDevice::decode(&bytes), Ok(msg));
    for all in [Vec::new(), vec![one(1), one(2)]] {
        let msg = ToDevice::Renamed(all);
        assert_eq!(ToDevice::decode(&msg.encode().unwrap()), Ok(msg));
    }
    assert_eq!(ToDevice::decode(&bytes[..9]), Err(WireError::Short));
    assert!(takes_renamed("1.0.1") && takes_renamed("1.1.0"));
    assert!(!takes_renamed("1.0.0") && !takes_renamed("0.6.333") && !takes_renamed("x"));
}

/// The longest names a link can hold, as many as the hub tells: one frame.
#[test]
fn the_most_renamed_records_fit_a_frame() {
    use crate::announce::names::Renamed;
    let r = Renamed {
        record: "a".repeat(255),
        now: "a".repeat(255),
        by: "é".repeat(170),
    };
    let msg = ToDevice::Renamed(vec![r; RENAMED_MOST]);
    assert!(msg.encode().is_ok_and(|f| f.len() <= MAX_FRAME));
}
