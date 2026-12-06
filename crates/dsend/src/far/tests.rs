// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV6};

fn packed(block: &[f64], channels: usize, frames: usize) -> Vec<f32> {
    let mut out = vec![9.0];
    pack(block, channels, frames, &mut out);
    assert_eq!(out[0], 9.0, "pack appends, never clears");
    out.split_off(1)
}

#[test]
fn stereo_goes_as_it_is() {
    // Channel-major: L 0.1 0.2 0.3, R -0.1 -0.2 -0.3.
    let block = [0.1, 0.2, 0.3, -0.1, -0.2, -0.3];
    assert_eq!(packed(&block, 2, 3), [0.1f32, -0.1, 0.2, -0.2, 0.3, -0.3]);
}

#[test]
fn mono_is_copied_to_both() {
    assert_eq!(packed(&[0.5, -0.25], 1, 2), [0.5f32, 0.5, -0.25, -0.25]);
}

#[test]
fn six_channels_take_the_front_pair() {
    // 5.1: FL FR C LFE SL SR, two frames.
    let block = [1.0, 0.9, 2.0, 1.9, 3.0, 2.9, 4.0, 3.9, 5.0, 4.9, 6.0, 5.9];
    assert_eq!(packed(&block, 6, 2), [1.0f32, 2.0, 0.9, 1.9]);
}

#[test]
fn no_frames_append_nothing() {
    assert!(packed(&[], 2, 0).is_empty());
}

#[test]
fn a_pop_takes_what_is_held_up_to_a_chunk() {
    assert_eq!(next_pop(0), 0);
    assert_eq!(next_pop(1), 1);
    assert_eq!(next_pop(CHUNK - 1), CHUNK - 1);
    assert_eq!(next_pop(CHUNK), CHUNK);
    assert_eq!(next_pop(CHUNK + 1), CHUNK);
    assert_eq!(CHUNK, 480);
    // One wake at 48 kHz is one datagram.
    assert_eq!(WAKE.as_nanos(), 5_000_000);
}

#[test]
fn the_first_ipv4_address_is_the_bridge_s() {
    let v6 = SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::LOCALHOST, 7000, 0, 0));
    let a = SocketAddr::from((Ipv4Addr::new(192, 0, 2, 10), 7000));
    let b = SocketAddr::from((Ipv4Addr::new(192, 0, 2, 11), 7000));
    assert_eq!(first_v4([v6, a, b]), Some(a));
    assert_eq!(first_v4([v6]), None);
    assert_eq!(first_v4([]), None);
}

fn counts(n: u64) -> Counts {
    Counts {
        packets: n,
        resent: n + 1,
        unavailable: n + 2,
        nacks: n + 3,
        send_errors: n + 4,
    }
}

#[test]
fn counts_add_up_over_streams_and_grow_by_their_difference() {
    let s = SendStats::default();
    s.packets.store(10, Ordering::Relaxed);
    s.resent.store(11, Ordering::Relaxed);
    s.unavailable.store(12, Ordering::Relaxed);
    s.nacks.store(13, Ordering::Relaxed);
    s.send_errors.store(14, Ordering::Relaxed);
    assert_eq!(Counts::of(&s), counts(10));
    assert_eq!(
        counts(10).plus(counts(100)),
        Counts {
            packets: 110,
            resent: 112,
            unavailable: 114,
            nacks: 116,
            send_errors: 118,
        }
    );
    assert_eq!(
        counts(30).since(counts(10)),
        Counts {
            packets: 20,
            resent: 20,
            unavailable: 20,
            nacks: 20,
            send_errors: 20,
        }
    );
    // A count that went down grew by 0.
    assert_eq!(counts(10).since(counts(30)), Counts::default());
}

fn view<'a>() -> FarView<'a> {
    FarView {
        name: "nb-dsend",
        bridge: "bridge.lan:7000",
        to: Some(SocketAddr::from((Ipv4Addr::new(192, 0, 2, 10), 7000))),
        from: Some(SocketAddr::from((Ipv4Addr::new(192, 0, 2, 5), 50123))),
        output: "Speakers\n(Realtek)",
        in_rate: 48_000,
        capturing: true,
        stream: 0x00ab_cdef,
        streams: 2,
        counts: Counts {
            packets: 12_000,
            resent: 3,
            unavailable: 1,
            nacks: 2,
            send_errors: 0,
        },
        grew: Counts::default(),
        overflows: 7,
        unix_ms: 1_765_000_000_123,
    }
}

#[test]
fn the_state_warns_on_a_stopped_capture_a_failed_send_or_an_unkept_packet() {
    assert_eq!(state(&view()), "ok");
    let v = view();
    assert_eq!(
        state(&FarView {
            capturing: false,
            ..v
        }),
        "warn"
    );
    let grew = |c: Counts| state(&FarView { grew: c, ..view() });
    assert_eq!(
        grew(Counts {
            send_errors: 1,
            ..Counts::default()
        }),
        "warn"
    );
    assert_eq!(
        grew(Counts {
            unavailable: 1,
            ..Counts::default()
        }),
        "warn"
    );
    // Packets, resends and NACKs are the path working.
    assert_eq!(
        grew(Counts {
            packets: 200,
            resent: 5,
            nacks: 3,
            ..Counts::default()
        }),
        "ok"
    );
}

#[test]
fn the_lines_name_the_output_the_bridge_and_the_counts() {
    assert_eq!(
        short_line(&view()),
        "Speakers (Realtek) (48000 Hz) to bridge.lan:7000: capturing, resent 3, unavailable 1, send errors 0"
    );
    assert_eq!(
        line(&view()),
        "Speakers (Realtek) (48000 Hz) to bridge.lan:7000: capturing, resent 3, unavailable 1, send errors 0; stream 00abcdef (of 2), packets 12000, nacks 2, capture overflows 7"
    );
    let stopped = FarView {
        capturing: false,
        ..view()
    };
    assert!(short_line(&stopped).contains(": no capture, "));
}

#[test]
fn the_status_json_carries_every_field() {
    let v: serde_json::Value = serde_json::from_str(&status_json(&view())).unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "version": 1,
            "name": "nb-dsend",
            "bridge": "bridge.lan:7000",
            "to": "192.0.2.10:7000",
            "from": "192.0.2.5:50123",
            "output": "Speakers (Realtek)",
            "in_rate": 48000,
            "capturing": true,
            "state": "ok",
            "line": short_line(&view()),
            "stream": 0x00ab_cdef,
            "streams": 2,
            "packets": 12000,
            "resent": 3,
            "unavailable": 1,
            "nacks": 2,
            "send_errors": 0,
            "overflows": 7,
            "unix_ms": 1_765_000_000_123u64,
        })
    );
    let none = FarView {
        to: None,
        from: None,
        capturing: false,
        ..view()
    };
    let v: serde_json::Value = serde_json::from_str(&status_json(&none)).unwrap();
    assert_eq!(v["to"], serde_json::Value::Null);
    assert_eq!(v["from"], serde_json::Value::Null);
    assert_eq!(v["state"], "warn");
}

/// dtray reads the far status from this fixture (`dtray::far`): every key
/// it holds is one dsend writes, so the two never drift apart.
#[test]
fn dsend_writes_every_key_dtray_s_fixture_holds() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../../dtray/src/far/sender.far.json")).unwrap();
    let ours: serde_json::Value = serde_json::from_str(&status_json(&view())).unwrap();
    let keys = |v: &serde_json::Value| {
        let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    };
    assert_eq!(keys(&fixture), keys(&ours));
    assert_eq!(fixture["version"], ours["version"]);
}

#[test]
fn the_status_file_sits_beside_the_state_file() {
    assert_eq!(
        status_path(Path::new("/s/dstack/dsend/nb-dsend.toml")),
        PathBuf::from("/s/dstack/dsend/nb-dsend.far.json")
    );
}

#[test]
fn the_status_is_written_whole_and_removed() {
    let dir = tempfile::tempdir().unwrap();
    let path = status_path(&dir.path().join("nb-dsend.toml"));
    write_status(&path, "{\"a\":1}").unwrap();
    write_status(&path, "{\"a\":2}").unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"a\":2}");
    // Only the file: the temporary one was renamed over it.
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["nb-dsend.far.json"]);
    remove_status(&path).unwrap();
    assert!(!path.exists());
    // No file is no error; a folder in its place is.
    remove_status(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(remove_status(&path).is_err());
    assert!(write_status(&dir.path().join("no/such/x.far.json"), "{}").is_err());
}

#[test]
fn unix_ms_is_now() {
    let t = unix_ms_now();
    // After 2026-01-01 and before 2100.
    assert!((1_767_225_600_000..4_102_444_800_000).contains(&t), "{t}");
}
