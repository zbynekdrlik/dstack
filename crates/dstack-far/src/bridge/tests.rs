// SPDX-License-Identifier: MIT OR Apache-2.0

use std::net::{Ipv4Addr, Ipv6Addr};

use super::*;
use dlink::bridge::TxPull;

use crate::wire::Audio;

const MS: i64 = 1_000_000;

fn audio(seq: u32, rate: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let pcm: Vec<i16> = (0..240 * 2).map(|i| (i / 2 + 1) as i16).collect();
    wire::write_audio(
        &mut out,
        &Audio {
            stream: 5,
            seq,
            first: u64::from(seq) * 240,
            rate,
            frames: 240,
            resend: false,
        },
        &pcm,
    );
    out
}

/// The far buffer these tests' times are written for: 300 ms, idle after
/// 1 s (the default before dstack #543's Wi-Fi stalls moved it), so they
/// test the mechanics, not the default's value.
const T300: Settings = Settings {
    buffer_ns: 300_000_000,
    max_buffer_ns: 300_000_000,
    nack_grace_ns: 10_000_000,
    nack_retry_ns: 15_000_000,
    idle_ns: 1_000_000_000,
};

fn sender() -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3))
}

fn shared() -> Shared {
    Shared::new(T300, Arc::default())
}

#[test]
fn only_the_sender_s_audio_is_taken_and_the_rest_counted() {
    let sh = shared();
    let from = SocketAddr::new(sender(), 40_000);
    let other = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 1, 2, 4)), 40_000);
    assert_eq!(
        sh.on_datagram(0, &audio(0, 48_000), other, sender()),
        Taken::Other
    );
    assert_eq!(lock(&sh.far).counters().read().received, 0);
    assert_eq!(
        sh.on_datagram(0, b"not ours", from, sender()),
        Taken::Malformed
    );
    let mut nack = Vec::new();
    wire::write_nack(&mut nack, 5, &[]);
    assert_eq!(sh.on_datagram(0, &nack, from, sender()), Taken::Malformed);
    // Any port of the sender's address.
    assert_eq!(
        sh.on_datagram(0, &audio(0, 48_000), from, sender()),
        Taken::Audio
    );
    assert_eq!(lock(&sh.far).counters().read().received, 1);
    let s = sh.status(0);
    assert_eq!((s.other_senders, s.malformed), (1, 2));
}

/// dstack #543: the sender's plan and rename go to the reader's renames;
/// another address's are dropped; an answer (which only a sender reads) is
/// malformed here. None of them touches the far buffer.
#[test]
fn only_the_sender_s_rename_steps_are_taken() {
    use crate::rename::{Ask, PlanRequest};
    let sh = shared();
    let from = SocketAddr::new(sender(), 40_000);
    let other = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 1, 2, 4)), 40_000);
    let mut ask = Vec::new();
    wire::write_plan(&mut ask, 9, "choir");
    assert_eq!(sh.on_datagram(0, &ask, other, sender()), Taken::Other);
    assert_eq!(
        sh.on_datagram(0, &ask, from, sender()),
        Taken::Ask(Ask::Plan(PlanRequest {
            id: 9,
            name: "choir".into()
        }))
    );
    wire::write_rename(&mut ask, 9, "choir", true);
    assert_eq!(
        sh.on_datagram(0, &ask, from, sender()),
        Taken::Ask(Ask::Rename(RenameRequest {
            id: 9,
            name: "choir".into(),
            reroute: true
        }))
    );
    let mut answer = Vec::new();
    wire::write_renamed(&mut answer, 9, true, "choir", None, &[]);
    assert_eq!(sh.on_datagram(0, &answer, from, sender()), Taken::Malformed);
    wire::write_planned(&mut answer, 9, true, "choir", None, &[]);
    assert_eq!(sh.on_datagram(0, &answer, from, sender()), Taken::Malformed);
    assert_eq!(lock(&sh.far).counters().read().received, 0);
    let s = sh.status(0);
    assert_eq!((s.other_senders, s.malformed), (1, 2));
}

struct NoReceivers;

impl crate::rename::Host for NoReceivers {
    fn plan(&self, _: &str, _: &str) -> Result<Vec<String>, crate::rename::HostError> {
        Ok(Vec::new())
    }
    fn reroute(
        &self,
        _: &str,
        _: &str,
        _: &[String],
    ) -> Result<crate::rename::Rerouted, crate::rename::HostError> {
        Ok(crate::rename::Rerouted::default())
    }
}

#[test]
fn a_bridge_s_options_have_no_host_by_default() {
    let o = Options::new("/tmp/x.toml");
    assert!(o.host.is_none());
    let hosted = Options {
        host: Some(RenameHost::new(NoReceivers)),
        ..o
    };
    // Its options still print and clone (dcontroller keeps them).
    assert!(format!("{:?}", hosted.clone()).contains("RenameHost"));
}

#[test]
fn an_ipv4_sender_is_known_on_a_dual_stack_listener() {
    let mapped = IpAddr::V6(Ipv4Addr::new(10, 1, 2, 3).to_ipv6_mapped());
    assert!(is_sender(SocketAddr::new(mapped, 1), sender()));
    assert!(is_sender(SocketAddr::new(sender(), 1), mapped));
    assert!(!is_sender(
        SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 1),
        sender()
    ));
}

#[test]
fn a_nack_goes_to_where_the_sender_s_audio_came_from_only_when_due() {
    let sh = shared();
    let from = SocketAddr::new(sender(), 40_000);
    let (mut ranges, mut out) = (Vec::new(), Vec::new());
    sh.on_datagram(0, &audio(0, 48_000), from, sender());
    sh.on_datagram(MS, &audio(2, 48_000), from, sender());
    // Nothing due yet (the grace), and nowhere to send without a reply.
    assert_eq!(sh.nack(5 * MS, Some(from), &mut ranges, &mut out), None);
    assert_eq!(sh.nack(20 * MS, None, &mut ranges, &mut out), None);
    assert_eq!(lock(&sh.far).counters().read().asked, 0);
    assert_eq!(
        sh.nack(20 * MS, Some(from), &mut ranges, &mut out),
        Some(from)
    );
    let Ok(Packet::Nack { stream, ranges: r }) = wire::parse(&out) else {
        panic!("not a NACK: {out:?}");
    };
    assert_eq!(stream, 5);
    assert_eq!(
        wire::ranges(r).collect::<Vec<_>>(),
        [Range { first: 1, count: 1 }]
    );
}

#[test]
fn the_release_s_latest_wake_is_kept() {
    let sh = shared();
    sh.released(-5 * MS);
    assert_eq!(sh.status(0).release_late_max_ms, 0.0);
    sh.released(3_500_000);
    sh.released(MS);
    assert_eq!(sh.status(0).release_late_max_ms, 3.5);
}

#[test]
fn silence_keeps_the_nominal_rate_across_calls() {
    let mut carry = 0.0;
    // 10 ms at 44.1 kHz: 441 frames.
    assert_eq!(silence_frames(10 * MS, 44_100, &mut carry), 441);
    assert_eq!(carry, 0.0);
    // 1/3 ms at 48 kHz: 16 frames; three of them 48 less the rounding.
    let third = 1_000_000 / 3;
    let n: usize = (0..3)
        .map(|_| silence_frames(third, 48_000, &mut carry))
        .sum();
    assert_eq!(n, 47);
    assert!((carry - 0.999_856).abs() < 1e-3, "{carry}");
    assert_eq!(silence_frames(1, 48_000, &mut carry), 1);
    // A time that went back is none.
    let mut carry = 0.25;
    assert_eq!(silence_frames(-MS, 48_000, &mut carry), 0);
    assert_eq!(carry, 0.25);
}

#[test]
fn the_release_schedule_keeps_its_grid_and_starts_again_when_far_behind() {
    // On time: sleep to the next due time.
    assert_eq!(next_release(0, 4 * MS), (10 * MS, 6_000_000));
    // Exactly due: no sleep, the grid kept.
    assert_eq!(next_release(0, 10 * MS), (10 * MS, 0));
    // Late within the bound: the grid kept (the next release catches up).
    let bound = RESCHEDULE_NS;
    assert_eq!(next_release(0, 10 * MS + bound), (10 * MS, 0));
    // Past it: from now.
    assert_eq!(
        next_release(0, 10 * MS + bound + 1),
        (10 * MS + bound + 1, 0)
    );
    assert_eq!(RESCHEDULE_NS, 100 * MS);
}

#[test]
fn a_warning_comes_at_most_once_a_minute() {
    let mut last = None;
    assert!(warn_due(&mut last, 5));
    assert_eq!(last, Some(5));
    assert!(!warn_due(&mut last, 5 + WARN_EVERY_NS - 1));
    assert_eq!(last, Some(5));
    assert!(warn_due(&mut last, 5 + WARN_EVERY_NS));
    assert_eq!(last, Some(5 + WARN_EVERY_NS));
}

#[test]
fn the_device_config_names_l_and_r_and_the_release_s_chunk() {
    let o = Options {
        ports: Some(Ports {
            arc: 4441,
            cmc: 8801,
            flows: 4456,
        }),
        process_id: Some(3),
        ..Options::new("/tmp/far-test.toml")
    };
    // The Dante side runs at the network's rate, as dsend's Dante mode
    // (dstack #543: a 48 kHz bridge could not be subscribed to a 96 kHz
    // receiver); the far stream starts for the sender's 48 kHz.
    assert_eq!((o.dante_rate, o.far_rate), (DANTE_RATE, 48_000));
    assert_eq!(DANTE_RATE, 96_000);
    assert_eq!(o.far, Settings::default());
    let c = o.link_config("far-test");
    let d = c.device().expect("a valid device");
    assert_eq!(d.tx, ["L", "R"]);
    assert_eq!(d.sample_rate, 96_000);
    assert_eq!((d.arc_port, d.cmc_port, d.flows_port), (4441, 8801, 4456));
    assert_eq!(d.process_id, 3);
    let b = c.bridge_buffer().expect("an app buffer");
    assert_eq!(b.chunk_ns(), RELEASE_NS);
    // The target is set: 40 ms.
    assert_eq!(b.target_ns(), APP_BUFFER_NS);
    assert_eq!(APP_BUFFER_NS, 40_000_000);
    let plain = Options::new("/tmp/far-test.toml").link_config("far-test");
    let d = plain.device().expect("a valid device");
    assert_ne!(d.arc_port, 4441);
    assert_ne!(d.process_id, 3);
}

#[test]
fn the_status_carries_the_fill_and_every_counter() {
    let mut far = FarBuffer::new(T300);
    far.on_packet(0, &head0(), &pcm0());
    let s = BridgeStatus {
        far: far.status(0),
        other_senders: 2,
        malformed: 3,
        read_errors: 6,
        nacks_sent: 4,
        release_late_max_ms: 7.04,
        underruns: 5,
        player_ppm: 1.26,
    };
    let j = s.json();
    assert_eq!(j["far"]["fill_ms"], 305.0);
    assert_eq!(j["far"]["received"], 1);
    assert_eq!(j["far"]["stream"], 5);
    assert_eq!(j["far"]["buffer_ms"], 300.0);
    for k in [
        "lost",
        "asked",
        "recovered",
        "too_late",
        "concealed",
        "duplicates",
        "refused",
        "restarts",
        "idles",
        "holds",
        "pending",
        "playing",
        "rate",
        "ppm",
    ] {
        assert!(j["far"].get(k).is_some(), "{k}");
    }
    let top = |k: &str| j[k].clone();
    assert_eq!(
        [
            top("other_senders"),
            top("malformed"),
            top("read_errors"),
            top("nacks_sent"),
            top("release_late_max_ms"),
            top("underruns"),
            top("player_ppm")
        ],
        [
            serde_json::json!(2),
            serde_json::json!(3),
            serde_json::json!(6),
            serde_json::json!(4),
            serde_json::json!(7.0),
            serde_json::json!(5),
            serde_json::json!(1.3)
        ]
    );
    assert!(dstack::ctl::app_object(&j.to_string()).is_some());
    assert_eq!(
        s.line(),
        "playing=false fill_ms=305.0 ppm=0.0 received=1 lost=0 asked=0 recovered=0 too_late=0 concealed=0 restarts=0 other_senders=2 release_late_max_ms=7.0 underruns=5"
    );
}

fn head0() -> Audio {
    Audio {
        stream: 5,
        seq: 0,
        first: 0,
        rate: 48_000,
        frames: 240,
        resend: false,
    }
}

fn pcm0() -> Vec<u8> {
    match wire::parse(&audio(0, 48_000)) {
        Ok(Packet::Audio(_, pcm)) => pcm.to_vec(),
        other => panic!("{other:?}"),
    }
}

fn release_at(far_rate: u32) -> (Release, dlink::bridge::TxPull) {
    let stats: Arc<Stats> = Arc::default();
    let options = Options {
        far_rate,
        ..Options::new("/tmp/x.toml")
    };
    let buffer = options
        .link_config("far-test")
        .bridge_buffer()
        .expect("an app buffer");
    let fifo = Arc::new(fifo_for(CHANNELS, far_rate));
    let player = player_for(&fifo, far_rate, 48_000, buffer, &stats).expect("a player");
    let (pull, switch) = TxPull::switched(player, CHANNELS);
    let shared = Arc::new(Shared::new(T300, stats));
    let r = Release::new(shared, switch, fifo, &options, buffer, 0);
    (r, pull)
}

#[test]
fn the_release_writes_silence_until_the_stream_plays_then_the_stream() {
    let (mut r, _pull) = release_at(48_000);
    r.tick(10 * MS);
    assert_eq!(r.fifo.arrived(), 480);
    r.tick(20 * MS);
    assert_eq!(r.fifo.arrived(), 960);
    lock(&r.shared.far).on_packet(20 * MS, &head0(), &pcm0());
    // Before its time (20 + 300 ms) still silence at the nominal rate.
    r.tick(30 * MS);
    assert_eq!(r.fifo.arrived(), 1440);
    // At 325 ms: the line is 5 ms (240 frames) into the stream.
    r.tick(325 * MS);
    assert_eq!(r.fifo.arrived(), 1440 + 240);
    let mut out = vec![0.0; 1680 * 2];
    assert!(r.fifo.pop_planar(&mut out, 1680));
    // Planar: L's 1680 frames, then R's; the stream's L is its index + 1.
    // (The FIFO keeps f32.)
    assert!((out[1440] - wire::from_i16(1)).abs() < 1e-9);
    assert!((out[1679] - wire::from_i16(240)).abs() < 1e-9);
    assert_eq!(out[1439], 0.0);
    assert_eq!(lock(&r.shared.far).counters().read().concealed, 0);
    // Up to 1 s after the datagram the stream plays (concealed); then it is
    // idle: silence by the time since the last release.
    for k in 4..=10 {
        r.tick(k * 100 * MS);
        r.fifo.skip(r.fifo.len());
    }
    let before = r.fifo.arrived();
    r.tick(1_100 * MS);
    assert_eq!(r.fifo.arrived() - before, 4800);
    assert!(lock(&r.shared.far).counters().read().concealed > 0);
}

#[test]
fn a_stream_at_another_rate_gets_a_player_for_it_and_silence_till_then() {
    let (mut r, mut pull) = release_at(44_100);
    assert_eq!(r.fifo_rate, 44_100);
    let old = Arc::clone(&r.fifo);
    lock(&r.shared.far).on_packet(0, &head0(), &pcm0());
    // The first tick hands a 48 kHz player over and releases into its FIFO.
    r.tick(301 * MS);
    assert_eq!(r.fifo_rate, 48_000);
    assert!(!Arc::ptr_eq(&old, &r.fifo));
    assert_eq!(r.fifo.arrived(), 48);
    let mut out = vec![0.0; 96];
    assert!(r.fifo.pop_planar(&mut out, 48));
    assert!((out[0] - wire::from_i16(1)).abs() < 1e-9);
    // Another rate while the TX thread has not taken the last player: the
    // switch waits and the stream's frames go out as silence.
    lock(&r.shared.far).on_packet(
        302 * MS,
        &Audio {
            stream: 6,
            rate: 32_000,
            ..head0()
        },
        &pcm0(),
    );
    r.tick(603 * MS);
    assert_eq!(r.fifo_rate, 48_000);
    let before = r.fifo.arrived();
    r.tick(605 * MS);
    let n = (r.fifo.arrived() - before) as usize;
    assert!(n > 0);
    let mut out = vec![1.0; 2 * n];
    assert!(r.fifo.pop_planar(&mut out, n));
    assert!(out.iter().all(|&x| x == 0.0), "{out:?}");
    let _ = &mut pull;
}

/// dstack #543: the bridge's Dante name goes to the sender's address once
/// a second, and at once to an address the audio moved to.
#[test]
fn the_name_goes_to_the_sender_once_a_second() {
    let a: SocketAddr = "192.0.2.5:50123".parse().unwrap();
    let b: SocketAddr = "192.0.2.6:50123".parse().unwrap();
    let mut last = None;
    // No audio yet: nowhere to send it.
    assert_eq!(name_due(&mut last, 0, None), None);
    assert_eq!(last, None);
    assert_eq!(name_due(&mut last, 5, Some(a)), Some(a));
    assert_eq!(name_due(&mut last, 6, Some(a)), None);
    assert_eq!(name_due(&mut last, 5 + NAME_EVERY_NS - 1, Some(a)), None);
    assert_eq!(name_due(&mut last, 5 + NAME_EVERY_NS, Some(a)), Some(a));
    // The audio came from elsewhere (a rebind): at once.
    let t = 5 + NAME_EVERY_NS + 1;
    assert_eq!(name_due(&mut last, t, Some(b)), Some(b));
    assert_eq!(name_due(&mut last, t + 1, Some(b)), None);
    assert_eq!(last, Some((t, b)));
}

/// dstack #543 (review): the name goes only while a stream is there,
/// never to a sender that left.
#[test]
fn a_stream_is_there_only_once_its_audio_came() {
    let s = shared();
    assert!(!s.streaming());
    let from = SocketAddr::new(sender(), 40_000);
    assert_eq!(
        s.on_datagram(0, &audio(0, 48_000), from, sender()),
        Taken::Audio
    );
    assert!(s.streaming());
}
