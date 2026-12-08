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
        grew: Counts {
            packets: 200,
            ..Counts::default()
        },
        waiting: None,
        overflows: 7,
        unix_ms: 1_765_000_000_123,
        dante_name: Some("nb-bridge"),
        outputs: OUTPUTS,
        current: Some(0),
        rename: None,
    }
}

/// The outputs of [`view`].
const OUTPUTS: &[String] = &[];

fn outputs() -> Vec<String> {
    vec![
        "Speakers\n(Realtek)".to_string(),
        "Speakers (dsend)".to_string(),
    ]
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
            packets: 200,
            send_errors: 1,
            ..Counts::default()
        }),
        "warn"
    );
    assert_eq!(
        grew(Counts {
            packets: 200,
            unavailable: 1,
            ..Counts::default()
        }),
        "warn"
    );
    // Capturing, yet nothing sent in the last second (the thread still on
    // a capture that stopped): a warning, never a green line.
    assert_eq!(grew(Counts::default()), "warn");
    assert_eq!(
        grew(Counts {
            packets: 1,
            ..Counts::default()
        }),
        "ok"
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
    let silent = FarView {
        grew: Counts::default(),
        ..view()
    };
    assert!(
        short_line(&silent).contains(": capturing, nothing sent, "),
        "{}",
        short_line(&silent)
    );
    // Not capturing wins over nothing sent.
    let both = FarView {
        capturing: false,
        ..silent
    };
    assert!(short_line(&both).contains(": no capture, "));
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
            "dante_name": "nb-bridge",
            "picker": { "outputs": [], "output": 0 },
            "rename": null,
        })
    );
    // The picker's list, by the names a status shows; while the start
    // waits none is captured.
    let list = outputs();
    let with = FarView {
        outputs: &list,
        current: Some(1),
        ..view()
    };
    let v: serde_json::Value = serde_json::from_str(&status_json(&with)).unwrap();
    assert_eq!(
        v["picker"]["outputs"],
        serde_json::json!(["Speakers (Realtek)", "Speakers (dsend)"])
    );
    assert_eq!(v["picker"]["output"], 1);
    // The captured output's name stays beside it.
    assert_eq!(v["output"], "Speakers (Realtek)");
    let waiting = FarView {
        outputs: &[],
        current: None,
        ..view()
    };
    let v: serde_json::Value = serde_json::from_str(&status_json(&waiting)).unwrap();
    assert_eq!(v["picker"]["output"], serde_json::Value::Null);
    assert_eq!(v["picker"]["outputs"], serde_json::json!([]));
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
    // No name from the bridge yet (or an older bridge): null.
    let unnamed = FarView {
        dante_name: None,
        ..view()
    };
    let v: serde_json::Value = serde_json::from_str(&status_json(&unnamed)).unwrap();
    assert_eq!(v["dante_name"], serde_json::Value::Null);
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
    // The objects inside too (dstack #543): `picker`, and `rename` as dsend
    // writes it once a request was made.
    assert_eq!(keys(&fixture["picker"]), keys(&ours["picker"]));
    let asked = RenameShown {
        id: 7,
        asked: "nb-choir".into(),
        state: RenameState::Sending,
    };
    let renamed: serde_json::Value = serde_json::from_str(&status_json(&FarView {
        rename: Some(&asked),
        ..view()
    }))
    .unwrap();
    assert_eq!(keys(&fixture["rename"]), keys(&renamed["rename"]));
}

#[test]
fn the_status_file_sits_beside_the_state_file() {
    assert_eq!(
        status_path(Path::new("/s/dstack/dsend/nb-dsend.toml")),
        PathBuf::from("/s/dstack/dsend/nb-dsend.far.json")
    );
    // dtray's pick beside it (`dtray::far::pick_for` of the status file).
    assert_eq!(
        pick_path(Path::new("/s/dstack/dsend/nb-dsend.toml")),
        PathBuf::from("/s/dstack/dsend/nb-dsend.far.pick")
    );
}

/// dstack #543: dtray's Output pick for a far dsend is a file it takes
/// once.
#[test]
fn a_pick_is_taken_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = pick_path(&dir.path().join("nb-dsend.toml"));
    assert_eq!(take_pick(&path).unwrap(), None);
    std::fs::write(&path, "output 1 Speakers (dsend)").unwrap();
    assert_eq!(
        take_pick(&path).unwrap().as_deref(),
        Some("output 1 Speakers (dsend)")
    );
    assert!(!path.exists(), "taken: removed");
    assert_eq!(take_pick(&path).unwrap(), None);
    // A take that was cut short (its file left): the next pick is taken
    // over it, and the left one alone is no pick.
    let taking = taking_path(&path);
    assert_eq!(taking, dir.path().join("nb-dsend.far.pick.taking"));
    std::fs::write(&taking, "output 0 old").unwrap();
    assert_eq!(take_pick(&path).unwrap(), None);
    std::fs::write(&path, "output 1 new").unwrap();
    assert_eq!(take_pick(&path).unwrap().as_deref(), Some("output 1 new"));
    assert!(!taking.exists() && !path.exists());
    // A folder in its place cannot be read: an error, never a pick.
    std::fs::create_dir(&path).unwrap();
    assert!(take_pick(&path).is_err());
}

/// dstack #543: the bridge's Dante name is logged when it first comes and
/// when it changes, never while it stays or is not heard.
#[test]
fn a_new_dante_name_replaces_the_shown_one() {
    let mut shown = None;
    assert_eq!(name_heard(&mut shown, None), None);
    assert_eq!(name_heard(&mut shown, Some("a".into())), Some(None));
    assert_eq!(shown.as_deref(), Some("a"));
    assert_eq!(name_heard(&mut shown, Some("a".into())), None);
    assert_eq!(name_heard(&mut shown, None), None);
    assert_eq!(shown.as_deref(), Some("a"), "not heard: kept");
    assert_eq!(
        name_heard(&mut shown, Some("b".into())),
        Some(Some("a".to_string()))
    );
    assert_eq!(shown.as_deref(), Some("b"));
}

#[test]
fn a_pick_names_an_output_of_the_list_and_never_another() {
    let list = outputs();
    assert_eq!(pick_of("output 1 Speakers (dsend)", &list, 0), Ok(Some(1)));
    // By the name a status shows (its newline flat).
    assert_eq!(
        pick_of("output 0 Speakers (Realtek)", &list, 1),
        Ok(Some(0))
    );
    assert_eq!(pick_of("output 1", &list, 0), Ok(Some(1)));
    // The one captured already: nothing to do.
    assert_eq!(pick_of("output 1 Speakers (dsend)", &list, 1), Ok(None));
    // A list that changed since: refused.
    let moved = pick_of("output 0 Speakers (dsend)", &list, 1).unwrap_err();
    assert!(moved.contains("the list changed"), "{moved}");
    assert!(pick_of("output 2", &list, 0).is_err());
    assert!(pick_of("volume 3", &list, 0).is_err());
    assert!(pick_of("", &list, 0).is_err());
    // A trailing newline (an editor's) is no part of the name.
    assert_eq!(
        pick_of("output 1 Speakers (dsend)\n", &list, 0),
        Ok(Some(1))
    );
}

#[test]
fn the_status_is_written_whole_and_removed() {
    let dir = tempfile::tempdir().unwrap();
    let path = status_path(&dir.path().join("nb-dsend.toml"));
    assert_eq!(
        tmp_path(&path),
        dir.path().join("nb-dsend.far.json.tmp"),
        "dtray's tests name this file as one to skip"
    );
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

#[test]
fn the_stream_moves_only_once_its_address_is_gone() {
    let now = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 5));
    let other = Ipv4Addr::new(198, 51, 100, 7);
    // Gone: to the place's new address.
    assert_eq!(rebind_to(now, false, Some(other)), Some(IpAddr::V4(other)));
    // Still held (a second network beside it, a VPN): it stays.
    assert_eq!(rebind_to(now, true, Some(other)), None);
    // Gone, yet the place's address is the same, or none (no network): no
    // change.
    assert_eq!(
        rebind_to(now, false, Some(Ipv4Addr::new(192, 0, 2, 5))),
        None
    );
    assert_eq!(rebind_to(now, false, None), None);
}

#[test]
fn a_lookup_error_is_logged_once_until_it_changes_or_clears() {
    let mut last = None;
    assert!(warn_new(&mut last, Some("no route")));
    assert!(!warn_new(&mut last, Some("no route")));
    assert!(!warn_new(&mut last, Some("no route")));
    assert!(warn_new(&mut last, Some("two addresses")));
    assert_eq!(last.as_deref(), Some("two addresses"));
    // A lookup that worked clears it: the same error is logged again.
    assert!(!warn_new(&mut last, None));
    assert_eq!(last, None);
    assert!(!warn_new(&mut last, None));
    assert!(warn_new(&mut last, Some("two addresses")));
}

#[test]
fn the_next_stream_takes_the_newest_capture_and_address() {
    let mut n: Next<u32> = Next::default();
    assert!(!n.due());
    assert_eq!(n.waiting(), (None, None));
    n.feed(1);
    n.feed(2);
    assert!(n.due());
    assert_eq!(n.waiting(), (Some(&2), None));
    let ip = |d| IpAddr::V4(Ipv4Addr::new(192, 0, 2, d));
    n.bind(ip(1));
    n.bind(ip(2));
    assert_eq!(n.waiting(), (Some(&2), Some(ip(2))));
    assert_eq!(n.made(), (Some(2), Some(ip(2))));
    assert!(!n.due());
    // An address alone is due too, and a capture alone.
    n.bind(ip(3));
    assert!(n.due());
    assert_eq!(n.made(), (None, Some(ip(3))));
    n.feed(4);
    assert!(n.due());
    assert_eq!(n.made(), (Some(4), None));
}

#[test]
fn a_refused_stream_waits_and_is_warned_once_until_one_is_made() {
    let mut n: Next<u32> = Next::default();
    n.feed(7);
    assert!(n.refused(), "the first refusal is warned");
    assert!(!n.refused());
    assert!(!n.refused());
    // What waits stays for the next try.
    assert_eq!(n.waiting(), (Some(&7), None));
    assert!(n.due());
    assert_eq!(n.made(), (Some(7), None));
    // A stream made: the next refusal is warned again.
    n.feed(8);
    assert!(n.refused());
    assert!(!n.refused());
}

/// dsend's state folder, as dtray finds it (`dtray::far::dir_for`): both
/// crates read this table, so the two rules cannot drift apart.
#[test]
fn the_state_folder_is_the_one_dtray_reads() {
    let table: serde_json::Value =
        serde_json::from_str(include_str!("../../../dtray/src/far/state_dirs.json")).unwrap();
    let cases = table.as_array().unwrap();
    assert!(cases.len() >= 5);
    let os = |v: &serde_json::Value| v.as_str().map(std::ffi::OsString::from);
    for c in cases {
        let path = dstack_endpoint::cli::state_path(
            c["windows"].as_bool().unwrap(),
            crate::cli::APP,
            "nb-dsend",
            os(&c["local_app_data"]),
            os(&c["xdg_state_home"]),
            os(&c["home"]),
            PathBuf::from(c["temp"].as_str().unwrap()),
        );
        let want: PathBuf = c["dir"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap())
            .collect();
        assert_eq!(path.parent(), Some(want.as_path()), "{c}");
    }
}

#[test]
fn a_waiting_start_says_what_it_waits_for_and_warns() {
    let v = FarView {
        waiting: Some("the default route"),
        ..view()
    };
    assert_eq!(state(&v), "warn");
    assert_eq!(short_line(&v), "waiting for the default route");
    let json: serde_json::Value = serde_json::from_str(&status_json(&v)).unwrap();
    assert_eq!(json["line"], "waiting for the default route");
    assert_eq!(json["state"], "warn");
}

#[test]
fn an_address_is_held_while_the_pc_lists_it() {
    let from = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 5));
    let addrs = [Ipv4Addr::new(198, 51, 100, 7), Ipv4Addr::new(192, 0, 2, 5)];
    assert!(held(from, &addrs));
    assert!(!held(from, &addrs[..1]));
    assert!(!held(from, &[]));
    assert!(!held(IpAddr::V6(Ipv6Addr::LOCALHOST), &addrs));
}

#[test]
fn a_move_is_asked_once_while_the_thread_tries_it() {
    let ip = |d| IpAddr::V4(Ipv4Addr::new(192, 0, 2, d));
    let mut requested = None;
    // Nothing to move: nothing asked.
    assert_eq!(request(&mut requested, ip(1), None), None);
    assert_eq!(requested, None);
    // Asked once; the same answer while the thread still sends from the
    // old address is not asked again.
    assert_eq!(request(&mut requested, ip(1), Some(ip(2))), Some(ip(2)));
    assert_eq!(requested, Some(ip(2)));
    assert_eq!(request(&mut requested, ip(1), Some(ip(2))), None);
    assert_eq!(request(&mut requested, ip(1), Some(ip(2))), None);
    // Another address: asked.
    assert_eq!(request(&mut requested, ip(1), Some(ip(3))), Some(ip(3)));
    // The thread moved: the request is done, and a later move to the
    // same address is asked again.
    assert_eq!(request(&mut requested, ip(3), None), None);
    assert_eq!(requested, None);
    assert_eq!(request(&mut requested, ip(4), Some(ip(3))), Some(ip(3)));
}

#[test]
fn the_log_line_reads_the_second_the_status_was_written_with() {
    let mut s = Second::default();
    assert_eq!(s.grew(), Counts::default());
    assert_eq!(s.tick(counts(10)), counts(10));
    // Read again (the 10 s line, right after the status): the same second,
    // never a recount of 0.
    assert_eq!(s.grew(), counts(10));
    assert_eq!(s.grew(), counts(10));
    assert_eq!(
        s.tick(counts(30)),
        Counts {
            packets: 20,
            resent: 20,
            unavailable: 20,
            nacks: 20,
            send_errors: 20,
        }
    );
    assert_eq!(s.grew().packets, 20);
    assert_eq!(s.tick(counts(30)), Counts::default());
}

/// #543 (a far notebook, 8.12.2026): the far stream goes from the address the
/// OS sends to the BRIDGE from, not the default route's: a bridge reached
/// over another interface (Tailscale) refuses the default route's address.
/// Loopback is routed through `lo`, never the default route.
#[test]
fn the_stream_goes_from_the_route_to_the_bridge() {
    let bridge = SocketAddr::from((Ipv4Addr::LOCALHOST, 4791));
    assert_eq!(route_for(bridge), Ok(Some(Ipv4Addr::LOCALHOST)));
}

/// #543: while the PC holds the address the stream goes from, a route to
/// the bridge that now leaves from another address is said, never
/// followed (`rebind_to`); the same route, or none, says nothing.
#[test]
fn a_moved_route_to_the_bridge_is_said_while_the_address_is_held() {
    let from = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5));
    assert_eq!(route_moved(from, Some(Ipv4Addr::new(10, 0, 0, 5))), None);
    assert_eq!(route_moved(from, None), None);
    assert_eq!(
        route_moved(from, Some(Ipv4Addr::new(100, 64, 0, 9))).as_deref(),
        Some(
            "the route to the bridge now leaves from 100.64.0.9; the far stream stays on 10.0.0.5 while the PC holds it (restart dsend to move it)"
        )
    );
    // Said, not followed: the held address keeps the stream.
    assert_eq!(
        rebind_to(from, true, Some(Ipv4Addr::new(100, 64, 0, 9))),
        None
    );
}

/// dstack #543: a far start's `--ip`/`--iface` wait names the far stream,
/// never a device (far mode makes none).
#[test]
fn a_far_place_s_wait_names_the_far_stream() {
    assert_eq!(
        place_words(&Place::Ip(Ipv4Addr::new(10, 0, 0, 5))),
        "the address the far stream is sent from"
    );
    assert_eq!(
        place_words(&Place::Iface("Tailscale".into())),
        "the interface the far stream is sent from"
    );
}

/// dstack #543: dtray's rename request sits beside the status, as its
/// pick (`dtray` writes it there, dsend takes it at its next wake).
#[test]
fn the_rename_file_sits_beside_the_state_file() {
    assert_eq!(
        rename_path(Path::new("/s/dstack/dsend/nb-dsend.toml")),
        PathBuf::from("/s/dstack/dsend/nb-dsend.far.rename")
    );
}

#[test]
fn a_rename_request_is_rename_an_id_and_one_name() {
    let req = |id: u32, name: &str| RenameRequest {
        id,
        name: name.to_string(),
    };
    assert_eq!(rename_of("rename 7 choir"), Ok(req(7, "choir")));
    assert_eq!(rename_of("rename 7 choir\r\n"), Ok(req(7, "choir")));
    assert_eq!(rename_of("rename 4294967295 x"), Ok(req(u32::MAX, "x")));
    for bad in [
        "",
        "rename",
        "rename 7",
        "rename choir",
        "rename x choir",
        "rename -1 choir",
        "rename 4294967296 choir",
        "rename 7 a b",
        "output 7 choir",
    ] {
        assert!(rename_of(bad).is_err(), "{bad:?}");
    }
    // The error names the words (the log's line).
    assert!(
        rename_of("rename x choir")
            .unwrap_err()
            .contains("rename x choir")
    );
}

#[test]
fn a_name_that_is_no_dante_device_name_is_refused_before_a_send() {
    assert_eq!(name_refusal("choir-2"), None);
    assert_eq!(name_refusal(&"a".repeat(31)), None);
    for bad in ["-a", "a-", "a_b", "ž", &"a".repeat(32)] {
        assert_eq!(
            name_refusal(bad),
            Some(dstack_far::rename::NOT_A_NAME),
            "{bad:?}"
        );
    }
}

#[test]
fn a_rename_s_answer_is_renamed_or_refused_with_why() {
    let renamed = RenameResult {
        id: 7,
        ok: true,
        name: "choir".into(),
        reason: Some("moved 2 receivers".into()),
    };
    assert_eq!(
        RenameShown::answered(7, "choir", &renamed),
        RenameShown {
            id: 7,
            asked: "choir".into(),
            state: RenameState::Renamed {
                name: "choir".into()
            },
        }
    );
    let refused = RenameResult::refused(8, "nb-bridge", "taken");
    assert_eq!(
        RenameShown::answered(8, "band", &refused).state,
        RenameState::Refused {
            name: Some("nb-bridge".into()),
            reason: "taken".into()
        }
    );
    // A refusal with no name and no reason (a host's bare `false`).
    let bare = RenameResult {
        id: 9,
        ok: false,
        name: String::new(),
        reason: None,
    };
    assert_eq!(
        RenameShown::answered(9, "band", &bare).state,
        RenameState::Refused {
            name: None,
            reason: "refused by the bridge".into()
        }
    );
}

#[test]
fn a_rename_shows_its_state_in_the_status() {
    let shown = |state| RenameShown {
        id: 7,
        asked: "choir".into(),
        state,
    };
    assert_eq!(
        shown(RenameState::Sending).json(),
        serde_json::json!({"id": 7, "asked": "choir", "state": "sending", "name": null, "reason": null})
    );
    assert_eq!(
        shown(RenameState::Renamed {
            name: "choir".into()
        })
        .json(),
        serde_json::json!({"id": 7, "asked": "choir", "state": "renamed", "name": "choir", "reason": null})
    );
    assert_eq!(
        shown(RenameState::Refused {
            name: Some("nb-bridge".into()),
            reason: "taken".into()
        })
        .json(),
        serde_json::json!({"id": 7, "asked": "choir", "state": "refused", "name": "nb-bridge", "reason": "taken"})
    );
    assert_eq!(
        shown(RenameState::Refused {
            name: None,
            reason: "taken".into()
        })
        .json(),
        serde_json::json!({"id": 7, "asked": "choir", "state": "refused", "name": null, "reason": "taken"})
    );
    assert_eq!(
        shown(RenameState::NoAnswer).json(),
        serde_json::json!({"id": 7, "asked": "choir", "state": "no answer", "name": null, "reason": dstack_far::rename::NO_ANSWER})
    );
    // In the far status: null before the first request, then the object.
    let none: serde_json::Value = serde_json::from_str(&status_json(&view())).unwrap();
    assert_eq!(none["rename"], serde_json::Value::Null);
    assert!(none.as_object().unwrap().contains_key("rename"));
    let r = shown(RenameState::Sending);
    let with: serde_json::Value = serde_json::from_str(&status_json(&FarView {
        rename: Some(&r),
        ..view()
    }))
    .unwrap();
    assert_eq!(with["rename"], r.json());
}
