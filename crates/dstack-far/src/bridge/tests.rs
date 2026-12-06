// SPDX-License-Identifier: MIT OR Apache-2.0

use std::net::Ipv4Addr;

use super::*;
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

fn sender() -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3))
}

#[test]
fn only_the_sender_s_audio_is_taken() {
    let mut far = FarBuffer::new(Settings::default());
    let from = SocketAddr::new(sender(), 40_000);
    let other = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 1, 2, 4)), 40_000);
    assert_eq!(
        take_datagram(&mut far, 0, &audio(0, 48_000), other, sender()),
        Taken::Other
    );
    assert_eq!(far.counters().read().received, 0);
    assert_eq!(
        take_datagram(&mut far, 0, b"not ours", from, sender()),
        Taken::Malformed
    );
    let mut nack = Vec::new();
    wire::write_nack(&mut nack, 5, &[]);
    assert_eq!(
        take_datagram(&mut far, 0, &nack, from, sender()),
        Taken::Malformed
    );
    // Any port of the sender's address.
    assert_eq!(
        take_datagram(&mut far, 0, &audio(0, 48_000), from, sender()),
        Taken::Audio
    );
    assert_eq!(far.counters().read().received, 1);
}

#[test]
fn silence_keeps_the_nominal_rate_across_calls() {
    let mut carry = 0.0;
    // 10 ms at 44.1 kHz: 441 frames.
    assert_eq!(silence_frames(10 * MS, 44_100, &mut carry), 441);
    assert_eq!(carry, 0.0);
    // 1/3 ms at 48 kHz: 16 frames; three of them 48.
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
    assert_eq!((o.dante_rate, o.far_rate), (48_000, 48_000));
    assert_eq!(o.far, Settings::default());
    let c = o.link_config("far-test");
    let d = c.device().expect("a valid device");
    assert_eq!(d.tx, ["L", "R"]);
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
    let mut far = FarBuffer::new(Settings::default());
    far.on_packet(0, &head0(), &pcm0());
    let s = BridgeStatus {
        far: far.status(0),
        other_senders: 2,
        malformed: 3,
        nacks_sent: 4,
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
        "pending",
        "playing",
        "rate",
        "ppm",
    ] {
        assert!(j["far"].get(k).is_some(), "{k}");
    }
    assert_eq!(
        (
            &j["other_senders"],
            &j["malformed"],
            &j["nacks_sent"],
            &j["underruns"],
            &j["player_ppm"]
        ),
        (
            &serde_json::json!(2),
            &serde_json::json!(3),
            &serde_json::json!(4),
            &serde_json::json!(5),
            &serde_json::json!(1.3)
        )
    );
    assert!(dstack::ctl::app_object(&j.to_string()).is_some());
    assert_eq!(
        s.line(),
        "playing=false fill_ms=305.0 ppm=0.0 received=1 lost=0 asked=0 recovered=0 too_late=0 concealed=0 restarts=0 other_senders=2 underruns=5"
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
    let buffer = Options::new("/tmp/x.toml")
        .link_config("far-test")
        .bridge_buffer()
        .expect("an app buffer");
    let fifo = Arc::new(fifo_for(CHANNELS, far_rate));
    let player = player_for(&fifo, far_rate, 48_000, buffer, &stats).expect("a player");
    let (pull, switch) = TxPull::switched(player, CHANNELS);
    let shared = Arc::new(Shared {
        far: Mutex::new(FarBuffer::new(Settings::default())),
        stop: AtomicBool::new(false),
        other_senders: AtomicU64::new(0),
        malformed: AtomicU64::new(0),
        nacks_sent: AtomicU64::new(0),
        stats,
    });
    let r = Release {
        shared,
        switch,
        fifo,
        fifo_rate: far_rate,
        dante_rate: 48_000,
        buffer,
        scratch: Vec::new(),
        last_ns: 0,
        carry: 0.0,
    };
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
}

#[test]
fn a_stream_at_another_rate_gets_a_player_for_it() {
    let (mut r, mut pull) = release_at(44_100);
    assert_eq!(r.fifo_rate, 44_100);
    let old = Arc::clone(&r.fifo);
    lock(&r.shared.far).on_packet(0, &head0(), &pcm0());
    // Not playing yet: the rate stays until the stream plays.
    r.tick(10 * MS);
    assert_eq!(r.fifo_rate, 44_100);
    r.tick(301 * MS);
    assert_eq!(r.fifo_rate, 48_000);
    assert!(!Arc::ptr_eq(&old, &r.fifo));
    // The frames went to the new FIFO.
    assert_eq!(r.fifo.arrived(), 48);
    // The TX thread has not taken it yet: a second switch waits.
    r.follow_rate(32_000);
    assert_eq!(r.fifo_rate, 48_000);
    let _ = &mut pull;
}
