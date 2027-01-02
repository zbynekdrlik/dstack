// SPDX-License-Identifier: MIT OR Apache-2.0
//! dstack #524: the links' runtime switch and their state, pure and on a
//! real device's state file.

use std::net::Ipv4Addr;
use std::sync::Arc;

use super::*;
use crate::daemon::media::tests::device_at;
use crate::info::sub_changes::Name;
use crate::resend::asking::AskStats;

fn ask(on: u8, source: Option<&str>) -> SwitchAsk {
    SwitchAsk {
        tag: 7,
        on,
        receiver: Name::new("test-device"),
        source: source.map(Name::new),
    }
}

fn names(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn the_codes_are_the_tables() {
    let abilities = [Ability::Asks, Ability::LowLatency, Ability::NoEndpoint];
    for (k, a) in abilities.into_iter().enumerate() {
        assert_eq!((a.code(), Ability::of(k as u8)), (k as u8, Some(a)));
    }
    assert_eq!(Ability::of(3), None);
    let states = [
        SlotState::Off,
        SlotState::Multicast,
        SlotState::NoDstack,
        SlotState::Asking,
        SlotState::Granted,
        SlotState::NoFlow,
        SlotState::TooWide,
        SlotState::Silent,
    ];
    for (k, s) in states.into_iter().enumerate() {
        assert_eq!((s.code(), SlotState::of(k as u8)), (k as u8, Some(s)));
    }
    assert_eq!(SlotState::of(8), None);
    let outcomes = [
        Outcome::Done,
        Outcome::Unchanged,
        Outcome::LowLatency,
        Outcome::NoEndpoint,
        Outcome::TooMany,
        Outcome::BadRequest,
        Outcome::NotSaved,
    ];
    for (k, o) in outcomes.into_iter().enumerate() {
        assert_eq!((o.code(), Outcome::of(k as u8)), (k as u8, Some(o)));
    }
    assert_eq!(Outcome::of(7), None);
}

#[test]
fn a_switch_keeps_the_links_switched_off_in_lower_case_and_sorted() {
    let off = decide(
        Ability::Asks,
        &names(&["zeta"]),
        &ask(0, Some("Stream-SND")),
    );
    assert_eq!(off, Decision::Change(names(&["stream-snd", "zeta"])));
    let on = decide(
        Ability::Asks,
        &names(&["Stream-Snd", "zeta"]),
        &ask(1, Some("STREAM-snd")),
    );
    assert_eq!(on, Decision::Change(names(&["zeta"])));
    // Already so, in any case: nothing written.
    for (stored, a) in [
        (names(&["Stream-Snd"]), ask(0, Some("stream-snd"))),
        (names(&["zeta"]), ask(1, Some("stream-snd"))),
        (Vec::new(), ask(1, Some("stream-snd"))),
    ] {
        assert_eq!(
            decide(Ability::Asks, &stored, &a),
            Decision::Keep(Outcome::Unchanged)
        );
    }
}

#[test]
fn a_switch_is_refused_with_its_reason() {
    let stored = names(&["a"]);
    let keep = |o| Decision::Keep(o);
    assert_eq!(
        decide(Ability::LowLatency, &stored, &ask(1, Some("b"))),
        keep(Outcome::LowLatency)
    );
    assert_eq!(
        decide(Ability::LowLatency, &stored, &ask(0, Some("a"))),
        keep(Outcome::LowLatency),
        "off too: a low_latency device's links are not the switch's"
    );
    assert_eq!(
        decide(Ability::NoEndpoint, &stored, &ask(1, Some("b"))),
        keep(Outcome::NoEndpoint)
    );
    for bad in [ask(2, Some("b")), ask(1, None), ask(1, Some(""))] {
        assert_eq!(
            decide(Ability::Asks, &stored, &bad),
            keep(Outcome::BadRequest),
            "{bad:?}"
        );
    }
    // A bad request is that whatever the device can do.
    assert_eq!(
        decide(Ability::LowLatency, &stored, &ask(9, Some("b"))),
        keep(Outcome::BadRequest)
    );
    let full: Vec<String> = (0..MAX_OFF).map(|k| format!("s{k}")).collect();
    assert_eq!(
        decide(Ability::Asks, &full, &ask(0, Some("one-more"))),
        keep(Outcome::TooMany)
    );
    assert_eq!(
        decide(Ability::Asks, &full, &ask(0, Some("S3"))),
        keep(Outcome::Unchanged),
        "a link already off is no new one"
    );
    assert!(matches!(
        decide(Ability::Asks, &full, &ask(1, Some("s3"))),
        Decision::Change(v) if v.len() == MAX_OFF - 1
    ));
    assert_eq!(
        decide(Ability::Asks, &full[1..], &ask(0, Some("one-more"))),
        Decision::Change({
            let mut v = full[1..].to_vec();
            v.push("one-more".to_string());
            v.sort();
            v
        }),
        "the last place is taken"
    );
}

#[test]
fn a_slot_s_state_follows_the_table() {
    use super::super::client::State;
    use super::super::wire::Status;
    assert_eq!(
        slot_state(false, true, true, Some(State::Granted)),
        SlotState::Off
    );
    assert_eq!(slot_state(true, true, false, None), SlotState::Multicast);
    assert_eq!(slot_state(true, false, false, None), SlotState::NoDstack);
    assert_eq!(
        slot_state(true, false, false, Some(State::Granted)),
        SlotState::NoDstack,
        "the endpoint's state of a target gone is not the slot's"
    );
    for (client, want) in [
        (None, SlotState::Asking),
        (Some(State::Asking), SlotState::Asking),
        (Some(State::Granted), SlotState::Granted),
        (Some(State::Refused(Status::NoFlow)), SlotState::NoFlow),
        (Some(State::Refused(Status::TooWide)), SlotState::TooWide),
        (Some(State::Silent), SlotState::Silent),
    ] {
        assert_eq!(slot_state(true, false, true, client), want, "{client:?}");
    }
}

#[test]
fn the_ability_follows_the_time_and_the_endpoint() {
    let low = Links::new(false, 5);
    low.set_endpoint(31849, true, true);
    assert_eq!(
        (low.ability(), low.serves(), low.port()),
        (Ability::LowLatency, true, 31849)
    );
    let normal = Links::new(true, 6);
    assert_eq!(
        (normal.ability(), normal.serves(), normal.port()),
        (Ability::NoEndpoint, false, 0)
    );
    normal.set_endpoint(31850, false, false);
    assert_eq!(normal.ability(), Ability::NoEndpoint);
    normal.set_endpoint(31850, true, true);
    assert_eq!(
        (normal.ability(), normal.serves(), normal.port()),
        (Ability::Asks, true, 31850)
    );
    assert_eq!(normal.started_unix_ms(), 6);
}

/// A `normal` device in `dir`: its manager and links ask.
fn rig(dir: &std::path::Path) -> (Mutex<Device>, Mutex<Manager>, Links) {
    let device = device_at(dir);
    let mut manager = Manager::new(
        &device.cfg,
        &device.state.name,
        Ipv4Addr::LOCALHOST,
        [0; MAX_FLOWS],
    );
    manager.set_resend_asks(true);
    let links = Links::new(true, 1);
    links.set_endpoint(31849, true, true);
    (Mutex::new(device), Mutex::new(manager), links)
}

fn asker() -> Option<SocketAddrV4> {
    Some(SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 9), 40000))
}

fn file_of(device: &Mutex<Device>) -> String {
    let path = device.lock().unwrap().cfg.state_file.clone();
    std::fs::read_to_string(path).unwrap_or_default()
}

#[test]
fn a_switch_is_saved_then_handed_to_the_manager_and_moves_no_latency() {
    let dir = tempfile::tempdir().unwrap();
    let (device, manager, links) = rig(dir.path());
    let latency = device.lock().unwrap().cfg.latency_ns;
    let to = |on, source| switch(&links, &device, &manager, &ask(on, Some(source)), asker());
    let log = crate::test_log::capture_at(tracing::Level::INFO, || {
        let s = to(0, "Stream-Snd").expect("our own name: answered");
        assert_eq!(
            (s.outcome, s.on, s.tag, s.linked, s.links_total, s.source),
            (Outcome::Done, 0, 7, false, 0, Name::new("stream-snd"))
        );
    });
    assert!(log.contains("a link switched over the info port"), "{log}");
    assert!(
        log.contains("127.0.0.9:40000") && log.contains("stream-snd"),
        "{log}"
    );
    assert!(log.contains("from=on") && log.contains("to=off"), "{log}");
    assert_eq!(
        device.lock().unwrap().state.resend_off,
        names(&["stream-snd"])
    );
    assert!(file_of(&device).contains("resend_from = [\"!stream-snd\"]"));
    assert!(!manager.lock().unwrap().resend_on("stream-snd"));
    assert_eq!(device.lock().unwrap().cfg.latency_ns, latency);
    assert_eq!(manager.lock().unwrap().latency_ns(), latency);

    // Asked again by another request: unchanged, nothing written.
    std::fs::remove_file(device.lock().unwrap().cfg.state_file.clone()).unwrap();
    let mut again = None;
    let log = crate::test_log::capture_at(tracing::Level::INFO, || {
        again = to(0, "STREAM-SND");
    });
    let again = again.unwrap();
    assert_eq!(
        (again.outcome, again.linked, again.links_total),
        (Outcome::Unchanged, false, 0)
    );
    assert!(
        log.contains("changed nothing") && log.contains("state=off"),
        "{log}"
    );
    assert!(!log.contains("WARN") && !log.contains("refused"), "{log}");
    assert_eq!(file_of(&device), "", "an unchanged link writes no file");

    let on = to(1, "stream-snd").unwrap();
    assert_eq!((on.outcome, on.linked), (Outcome::Done, true));
    let text = file_of(&device);
    assert!(!text.is_empty() && !text.contains("resend"), "{text}");
    assert!(manager.lock().unwrap().resend_on("stream-snd"));
}

/// dstack #524: the client sends its request again when no reply came, so
/// a repeat is no new switch: it reads the first outcome, writes nothing.
#[test]
fn a_switch_asked_again_after_a_lost_reply_repeats_its_first_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let (device, manager, links) = rig(dir.path());
    let off = ask(0, Some("stream-snd"));
    let by = |a: &SwitchAsk, from| switch(&links, &device, &manager, a, from).unwrap();
    let first = by(&off, asker());
    assert_eq!((first.outcome, first.linked), (Outcome::Done, false));
    std::fs::remove_file(device.lock().unwrap().cfg.state_file.clone()).unwrap();
    let log = crate::test_log::capture_at(tracing::Level::INFO, || {
        assert_eq!(by(&off, asker()), first, "the whole reply again");
    });
    assert!(log.contains("asked again") && log.contains("Done"), "{log}");
    assert!(!log.contains("changed nothing"), "{log}");
    assert_eq!(file_of(&device), "", "a repeat writes no file");

    // The tag is the asker's own: another address, another port or an
    // unknown asker with the same tag asks for the first time.
    let port = Some(SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 9), 40001));
    let host = Some(SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 8), 40000));
    for from in [port, host, None] {
        assert_eq!(by(&off, from).outcome, Outcome::Unchanged, "{from:?}");
    }
    // The same asker's next request (a new tag) is decided anew, and its
    // repeat reads unchanged again.
    let next = SwitchAsk { tag: 8, ..off };
    assert_eq!(by(&next, asker()).outcome, Outcome::Unchanged);
    assert_eq!(by(&next, asker()).outcome, Outcome::Unchanged);
    // A tag used again for another request (an asker started again) is no
    // repeat.
    let on = by(&ask(1, Some("stream-snd")), asker());
    assert_eq!((on.outcome, on.linked), (Outcome::Done, true));
}

/// dstack #524: a late copy of a request does not undo the switch made
/// after it: the first outcome, and the link as it is now.
#[test]
fn a_late_copy_of_a_switch_does_not_undo_a_later_one() {
    let dir = tempfile::tempdir().unwrap();
    let (device, manager, links) = rig(dir.path());
    let off = ask(0, Some("stream-snd"));
    let on = SwitchAsk {
        tag: 8,
        on: 1,
        ..off
    };
    let by = |a: &SwitchAsk| {
        let s = switch(&links, &device, &manager, a, asker()).unwrap();
        (s.outcome, s.on, s.tag, s.linked)
    };
    assert_eq!(by(&off), (Outcome::Done, 0, 7, false));
    assert_eq!(by(&on), (Outcome::Done, 1, 8, true));
    assert_eq!(by(&off), (Outcome::Done, 0, 7, true));
    assert!(manager.lock().unwrap().resend_on("stream-snd"));
    assert!(device.lock().unwrap().state.resend_off.is_empty());
}

/// dstack #524: a refusal is repeated as well, also when what refused it
/// is over: the asker reads one outcome per request.
#[test]
fn a_refused_switch_asked_again_repeats_its_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let (device, manager, links) = rig(dir.path());
    let file = device.lock().unwrap().cfg.state_file.clone();
    device.lock().unwrap().cfg.state_file = dir.path().join("gone").join("state.toml");
    let off = ask(0, Some("stream-snd"));
    let by = |a: &SwitchAsk| {
        let s = switch(&links, &device, &manager, a, asker()).unwrap();
        (s.outcome, s.linked)
    };
    assert_eq!(by(&off), (Outcome::NotSaved, true));
    device.lock().unwrap().cfg.state_file = file;
    assert_eq!(by(&off), (Outcome::NotSaved, true));
    let next = SwitchAsk { tag: 8, ..off };
    assert_eq!(by(&next), (Outcome::Done, false));
}

#[test]
fn a_switch_for_another_device_is_not_answered() {
    let dir = tempfile::tempdir().unwrap();
    let (device, manager, links) = rig(dir.path());
    let mut other = ask(0, Some("stream-snd"));
    other.receiver = Name::new("someone-else");
    assert_eq!(switch(&links, &device, &manager, &other, asker()), None);
    assert!(device.lock().unwrap().state.resend_off.is_empty());
    assert!(manager.lock().unwrap().resend_on("stream-snd"));
    // The receiver's name in any case is ours.
    let mut ours = ask(0, Some("stream-snd"));
    ours.receiver = Name::new("TEST-Device");
    assert_eq!(
        switch(&links, &device, &manager, &ours, asker()).map(|s| s.outcome),
        Some(Outcome::Done)
    );
}

#[test]
fn a_switch_that_cannot_be_saved_is_undone_and_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (device, manager, links) = rig(dir.path());
    device.lock().unwrap().cfg.state_file = dir.path().join("gone").join("state.toml");
    let log = crate::test_log::capture_at(tracing::Level::INFO, || {
        let s = switch(
            &links,
            &device,
            &manager,
            &ask(0, Some("stream-snd")),
            asker(),
        )
        .unwrap();
        assert_eq!((s.outcome, s.linked), (Outcome::NotSaved, true));
    });
    assert!(log.contains("could not be saved"), "{log}");
    assert!(
        !log.contains("WARN") && !log.contains("switched over"),
        "{log}"
    );
    assert!(device.lock().unwrap().state.resend_off.is_empty());
    assert!(manager.lock().unwrap().resend_on("stream-snd"));
}

#[test]
fn a_refused_switch_changes_nothing_and_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let (device, manager, _) = rig(dir.path());
    manager.lock().unwrap().set_resend_asks(false);
    let low = Links::new(false, 1);
    let log = crate::test_log::capture_warnings(|| {
        let s = switch(
            &low,
            &device,
            &manager,
            &ask(1, Some("stream-snd")),
            asker(),
        )
        .unwrap();
        assert_eq!(
            (s.outcome, s.linked, s.source),
            (Outcome::LowLatency, false, Name::new("stream-snd"))
        );
    });
    assert!(
        log.contains("refused") && log.contains("LowLatency"),
        "{log}"
    );
    assert_eq!(file_of(&device), "", "nothing written");
    let bad = switch(&low, &device, &manager, &ask(1, None), asker()).unwrap();
    assert_eq!(
        (bad.outcome, bad.source),
        (Outcome::BadRequest, Name::new(""))
    );
    // A bad request names no source back, even one that read.
    let bad = switch(
        &low,
        &device,
        &manager,
        &ask(2, Some("Stream-Snd")),
        asker(),
    )
    .unwrap();
    assert_eq!(
        (bad.outcome, bad.source),
        (Outcome::BadRequest, Name::new(""))
    );
}

/// A resolver with the peer's TX 1 at 10.0.0.11, whose resend port is this
/// (`None`: Dante hardware).
struct Peer(Option<u16>);

impl crate::subscribe::resolve::Resolver for Peer {
    fn lookup(&self, tx_device: &str, _: &str) -> Option<crate::subscribe::resolve::Advertised> {
        tx_device.eq_ignore_ascii_case("peer-device").then_some(
            crate::subscribe::resolve::Advertised {
                control: SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 11), 4455),
                tx_channel_id: 1,
                nchan: 4,
                bits: 24,
                rate: 96_000,
                dbcp1: 0x1102,
                fpp_min: 4,
                fpp_max: 16,
                latency_ns: 2_000_000,
            },
        )
    }

    fn resend_port(&self, _: &str, _: Ipv4Addr) -> Option<u16> {
        self.0
    }
}

#[test]
fn the_state_lists_each_dstack_source_s_slot_and_each_slot_with_counts() {
    use crate::daemon::media::tests::{Unready, media_on};
    let dir = tempfile::tempdir().unwrap();
    let media = media_on(&device_at(dir.path()), Arc::new(Unready));
    let links = Links::new(true, 77);
    links.set_endpoint(31850, true, true);
    let sub = crate::device::Subscription {
        tx_channel: "TX 1".to_string(),
        tx_device: "Peer-Device".to_string(),
    };
    {
        let mut m = media.manager.lock().unwrap();
        m.set_resend_asks(true);
        m.set_resend_floor(0);
        // Before any flow, nothing is listed.
        let none = state_of(&links, &m, &media.rx);
        assert_eq!(
            (none.slots.len(), none.links_total, none.started_unix_ms),
            (0, 0, 77)
        );
        assert_eq!(
            (none.ability, none.serves, none.resend_port),
            (Ability::Asks, true, 31850)
        );
        m.set(0, Some(sub));
        // Dante hardware: no link, not listed.
        m.tick(0, &[0; MAX_FLOWS], &Peer(None));
        let hardware = state_of(&links, &m, &media.rx);
        assert_eq!((hardware.slots.len(), hardware.links_total), (0, 0));
        m.tick(0, &[0; MAX_FLOWS], &Peer(Some(31849)));
        let target = m.resend_target(0).expect("a target");
        media.rx.publish_resend(|slot| m.resend_target(slot));
        let asking = media.rx.asking().expect("made at the first target");
        asking.set_state(0, Some(State::Granted));
        let now = media.rx.now_ns();
        asking.set_lease(0, Some(target), now + 2_500_000_000);
        AskStats::add(&asking.stats(0).lost, 3);
        AskStats::add(&asking.stats(0).recovered, 2);
        // Another slot: no flow, counts left from an earlier one.
        AskStats::add(&asking.stats(5).too_late, 4);
    }
    let mut m = media.manager.lock().unwrap();
    let s = state_of(&links, &m, &media.rx);
    assert_eq!(s.links, vec![Name::new("peer-device")]);
    assert_eq!(s.links_total, 1);
    assert_eq!(s.slots.len(), 2, "{s:?}");
    let first = &s.slots[0];
    assert_eq!(
        (first.slot, first.state, first.target, first.source),
        (
            1,
            SlotState::Granted,
            Some(SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 11), 31849)),
            Name::new("Peer-Device")
        )
    );
    assert!(
        (2000..=2500).contains(&first.lease_left_ms),
        "{}",
        first.lease_left_ms
    );
    assert_eq!((first.counts.lost, first.counts.recovered), (3, 2));
    let sixth = &s.slots[1];
    assert_eq!(
        (sixth.slot, sixth.state, sixth.target, sixth.lease_left_ms),
        (6, SlotState::Off, None, 0)
    );
    assert_eq!((sixth.source, sixth.counts.too_late), (Name::new(""), 4));
    // The link switched off: no linked source, its slot listed as off.
    m.set_resend_off(&names(&["peer-device"]));
    let off = state_of(&links, &m, &media.rx);
    assert_eq!((off.links.len(), off.links_total), (0, 0));
    assert_eq!(
        (off.slots[0].slot, off.slots[0].state, off.slots[0].source),
        (1, SlotState::Off, Name::new("Peer-Device"))
    );
}

#[test]
fn a_lease_of_another_target_or_ended_reads_no_time_left() {
    use crate::daemon::media::tests::{Unready, media_on};
    let dir = tempfile::tempdir().unwrap();
    let media = media_on(&device_at(dir.path()), Arc::new(Unready));
    let links = Links::new(true, 1);
    let to = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 11), 31849);
    media.rx.publish_resend(|slot| (slot == 2).then_some(to));
    let asking = media.rx.asking().unwrap();
    AskStats::add(&asking.stats(2).asked, 1);
    let now = media.rx.now_ns();
    let m = media.manager.lock().unwrap();
    asking.set_lease(2, Some(to), now + 2_000_000_000);
    let live = state_of(&links, &m, &media.rx).slots[0].lease_left_ms;
    assert!((1000..=2000).contains(&live), "{live}");
    // Ended.
    asking.set_lease(2, Some(to), now.saturating_sub(1));
    assert_eq!(state_of(&links, &m, &media.rx).slots[0].lease_left_ms, 0);
    // Granted by another target.
    let other = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 12), 31849);
    asking.set_lease(2, Some(other), now + 2_000_000_000);
    assert_eq!(state_of(&links, &m, &media.rx).slots[0].lease_left_ms, 0);
}

/// The reply's `linked` is the link in effect (the manager's), as the state
/// read says: a `low_latency` device has none on, whatever its state file
/// says; a state file naming one source twice counts it once.
#[test]
fn a_switch_reads_back_the_links_in_effect() {
    let dir = tempfile::tempdir().unwrap();
    let (device, manager, _) = rig(dir.path());
    manager.lock().unwrap().set_resend_asks(false);
    let low = Links::new(false, 1);
    let on = ask(1, Some("stream-snd"));
    let s = switch(&low, &device, &manager, &on, asker()).unwrap();
    assert_eq!(
        (s.outcome, s.linked, s.links_total),
        (Outcome::LowLatency, false, 0)
    );
    let dir = tempfile::tempdir().unwrap();
    let (device, manager, links) = rig(dir.path());
    let twice = names(&["Stream-Snd", "stream-snd"]);
    device.lock().unwrap().state.resend_off = twice.clone();
    manager.lock().unwrap().set_resend_off(&twice);
    let off = ask(0, Some("stream-snd"));
    let s = switch(&links, &device, &manager, &off, asker()).unwrap();
    assert_eq!((s.outcome, s.linked), (Outcome::Unchanged, false));
    let s = switch(&links, &device, &manager, &on, asker()).unwrap();
    assert_eq!((s.outcome, s.linked), (Outcome::Done, true));
    assert!(device.lock().unwrap().state.resend_off.is_empty());
}

/// dstack #753: a device that asks and whose latency a controller lowers
/// under the floor while it runs reads and answers as one with no time for
/// a reply, and asks again once the latency is back.
#[test]
fn a_latency_lowered_under_the_floor_ends_the_asking_and_back_up_returns_it() {
    let dir = tempfile::tempdir().unwrap();
    let (device, manager, links) = rig(dir.path());
    links.set_endpoint(31849, true, true);
    let set = |ns| {
        let mut m = manager.lock().unwrap();
        m.set_resend_floor(3_000_000);
        m.set_latency(ns);
    };
    let off = |tag| SwitchAsk {
        tag,
        ..ask(0, Some("another-snd"))
    };
    set(2_999_999);
    let s = switch(&links, &device, &manager, &off(20), asker()).unwrap();
    assert_eq!((s.outcome, s.links_total), (Outcome::LowLatency, 0));
    assert!(device.lock().unwrap().state.resend_off.is_empty());
    set(3_000_000);
    let s = switch(&links, &device, &manager, &off(21), asker()).unwrap();
    assert_eq!(s.outcome, Outcome::Done);
}
