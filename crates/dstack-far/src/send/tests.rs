// SPDX-License-Identifier: MIT OR Apache-2.0

use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::Duration;

use super::*;

fn frames(n: usize, from: usize) -> Vec<f32> {
    (from..from + n)
        .flat_map(|i| {
            let v = i as f32 / 32767.0;
            [v, -v]
        })
        .collect()
}

fn heads(datagrams: &[Vec<u8>]) -> Vec<Audio> {
    datagrams
        .iter()
        .map(|d| match wire::parse(d) {
            Ok(Packet::Audio(h, _)) => h,
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn the_history_holds_a_second() {
    assert_eq!(history_len(48_000, 240), 200);
    assert_eq!(history_len(44_100, 240), 184);
    assert_eq!(history_len(48_000, 7), 6858);
    assert_eq!(history_len(1, 240), 1);
}

#[test]
fn whole_datagrams_go_out_in_order_and_the_rest_waits() {
    let mut p = Packets::new(9, 48_000, 4);
    let mut sent = Vec::new();
    p.push(&frames(10, 0), |d| sent.push(d.to_vec()));
    assert_eq!(sent.len(), 2);
    assert_eq!(p.written(), 10);
    p.push(&frames(2, 10), |d| sent.push(d.to_vec()));
    assert_eq!(p.written(), 12);
    let h = heads(&sent);
    assert_eq!(h.len(), 3);
    for (k, h) in h.iter().enumerate() {
        assert_eq!(
            *h,
            Audio {
                stream: 9,
                seq: k as u32,
                first: 4 * k as u64,
                rate: 48_000,
                frames: 4,
                resend: false,
            }
        );
    }
    let Ok(Packet::Audio(_, pcm)) = wire::parse(&sent[2]) else {
        panic!()
    };
    let s: Vec<i16> = (0..8).map(|i| wire::sample(pcm, i)).collect();
    assert_eq!(s, [8, -8, 9, -9, 10, -10, 11, -11]);
    assert_eq!(p.stats().packets.load(Ordering::Relaxed), 3);
    assert_eq!(p.stream(), 9);
}

#[test]
fn a_nack_is_answered_from_the_history_marked_as_a_resend() {
    // 4 frames a datagram at 8 Hz: a history of 2.
    let mut p = Packets::new(9, 8, 4);
    let mut sent = Vec::new();
    p.push(&frames(12, 0), |d| sent.push(d.to_vec()));
    assert_eq!(sent.len(), 3);
    let mut again = Vec::new();
    let n = p.resend(
        [
            Range { first: 1, count: 2 },
            Range { first: 0, count: 1 },
            Range { first: 3, count: 1 },
        ]
        .into_iter(),
        |d| again.push(d.to_vec()),
    );
    // 1 and 2 kept; 0 aged out (its slot holds 2); 3 not sent yet.
    assert_eq!(n, 2);
    let h = heads(&again);
    assert_eq!((h[0].seq, h[1].seq), (1, 2));
    assert!(h.iter().all(|h| h.resend));
    assert_eq!(again[0][wire::AUDIO_HEAD..], sent[1][wire::AUDIO_HEAD..]);
    let st = p.stats();
    assert_eq!(st.resent.load(Ordering::Relaxed), 2);
    assert_eq!(st.unavailable.load(Ordering::Relaxed), 2);
    // The history's copy is a first send again afterwards.
    p.push(&frames(4, 12), |_| {});
    let mut later = Vec::new();
    p.resend([Range { first: 2, count: 2 }].into_iter(), |d| {
        later.push(d.to_vec())
    });
    assert_eq!(
        heads(&later).iter().map(|h| h.seq).collect::<Vec<_>>(),
        [2, 3]
    );
    let j = st.json();
    assert_eq!(j["packets"], 4);
    assert_eq!(j["resent"], 4);
    assert_eq!(j["unavailable"], 2);
    assert_eq!(j["nacks"], 0);
    assert_eq!(j["send_errors"], 0);
}

#[test]
fn a_run_s_stream_id_is_never_zero_and_differs() {
    let a = stream_id();
    std::thread::sleep(Duration::from_millis(1));
    let b = stream_id();
    assert_ne!(a, 0);
    assert_ne!(a, b);
}

#[test]
fn ids_a_millisecond_apart_differ_when_both_clocks_step_alike() {
    // windows-2025, main CI 48410361445: two runs 1 ms apart got one id.
    // Both of Windows' clocks count in 100 ns steps; when their low bits
    // agree, XOR-ing them cancels a step both made.
    let (t, mono) = (
        1_796_842_800_000_000_000u64 & !0x3f_ffff,
        123_400_000_000u64 & !0x3f_ffff,
    );
    for step in [100u64, 1_000_000, 1_000_100, 2_000_000] {
        assert_ne!(
            stream_id_of(t, 4242, mono),
            stream_id_of(t + step, 4242, mono + step),
            "a step of {step} ns"
        );
    }
}

#[test]
fn ids_of_one_process_differ_with_its_count_even_on_frozen_clocks() {
    let mut seen = std::collections::HashSet::new();
    for n in 0..10_000 {
        assert!(seen.insert(stream_id_counted(7, 1, 9, n)), "count {n}");
    }
    // Each input moves the id.
    let base = stream_id_counted(1_000, 2, 3, 4);
    assert_ne!(base, stream_id_counted(1_001, 2, 3, 4));
    assert_ne!(base, stream_id_counted(1_000, 5, 3, 4));
    assert_ne!(base, stream_id_counted(1_000, 2, 6, 4));
    assert_ne!(stream_id_counted(0, 0, 0, 0), 0);
}

#[test]
fn only_the_bridge_s_datagrams_count() {
    let bridge: SocketAddr = "10.0.0.1:5000".parse().unwrap();
    assert!(from_bridge("10.0.0.1:5000".parse().unwrap(), bridge));
    assert!(!from_bridge("10.0.0.1:5001".parse().unwrap(), bridge));
    assert!(!from_bridge("10.0.0.2:5000".parse().unwrap(), bridge));
    // An IPv4 bridge's reply on a dual-stack socket.
    assert!(from_bridge(
        "[::ffff:10.0.0.1]:5000".parse().unwrap(),
        bridge
    ));
    let any_port: SocketAddr = "10.0.0.1:0".parse().unwrap();
    assert!(from_bridge("10.0.0.1:5001".parse().unwrap(), any_port));
}

#[test]
fn a_sender_resends_what_its_bridge_asks_on_the_wire() {
    let bridge = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    bridge
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let to = bridge.local_addr().unwrap();
    let mut s = Sender::new(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0), to, 48_000).unwrap();
    let from = s.local_addr().unwrap();
    s.send(&frames(2 * FRAMES, 0));
    let mut buf = [0u8; 2048];
    let mut firsts = Vec::new();
    for _ in 0..2 {
        let (n, src) = bridge.recv_from(&mut buf).unwrap();
        assert_eq!(src, from);
        let Ok(Packet::Audio(h, _)) = wire::parse(&buf[..n]) else {
            panic!()
        };
        assert_eq!(h.stream, s.stream());
        firsts.push(h);
    }
    // A NACK of another stream, and one from another socket, are ignored.
    let mut nack = Vec::new();
    wire::write_nack(&mut nack, s.stream() ^ 1, &[Range { first: 0, count: 1 }]);
    bridge.send_to(&nack, from).unwrap();
    let stranger = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    wire::write_nack(&mut nack, s.stream(), &[Range { first: 0, count: 1 }]);
    stranger.send_to(&nack, from).unwrap();
    bridge.send_to(b"junk", from).unwrap();
    wire::write_nack(&mut nack, s.stream(), &[Range { first: 1, count: 1 }]);
    bridge.send_to(&nack, from).unwrap();
    // Served at the next send (a whole datagram less a frame: nothing new).
    let end = std::time::Instant::now() + Duration::from_secs(5);
    while s.stats().nacks.load(Ordering::Relaxed) == 0 && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
        s.send(&frames(0, 0));
    }
    let (n, _) = bridge.recv_from(&mut buf).unwrap();
    let Ok(Packet::Audio(h, _)) = wire::parse(&buf[..n]) else {
        panic!()
    };
    assert_eq!(
        h,
        Audio {
            resend: true,
            ..firsts[1]
        }
    );
    let st = s.stats();
    assert_eq!(st.nacks.load(Ordering::Relaxed), 1);
    assert_eq!(st.resent.load(Ordering::Relaxed), 1);
    assert_eq!(st.packets.load(Ordering::Relaxed), 2);
}

#[test]
fn a_flood_never_holds_the_sender_past_its_read_bound() {
    let bridge = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    bridge
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let to = bridge.local_addr().unwrap();
    let mut s = Sender::new(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0), to, 48_000).unwrap();
    let from = s.local_addr().unwrap();
    s.send(&frames(FRAMES, 0));
    let mut buf = [0u8; 2048];
    bridge.recv_from(&mut buf).unwrap();
    // MAX_NACK_READS of junk from the bridge, then a NACK.
    for _ in 0..MAX_NACK_READS {
        bridge.send_to(b"junk", from).unwrap();
    }
    let mut nack = Vec::new();
    wire::write_nack(&mut nack, s.stream(), &[Range { first: 0, count: 1 }]);
    bridge.send_to(&nack, from).unwrap();
    // Loopback delivers in order: wait until the NACK is queued.
    std::thread::sleep(Duration::from_millis(50));
    s.serve_nacks();
    assert_eq!(s.stats().nacks.load(Ordering::Relaxed), 0);
    s.serve_nacks();
    assert_eq!(s.stats().nacks.load(Ordering::Relaxed), 1);
    assert_eq!(s.stats().resent.load(Ordering::Relaxed), 1);
}

#[test]
fn a_range_past_the_history_is_counted_never_walked() {
    let mut p = Packets::new(9, 8, 4);
    p.push(&frames(8, 0), |_| {});
    let mut again = 0;
    let n = p.resend(
        [Range {
            first: 0,
            count: u16::MAX,
        }]
        .into_iter(),
        |_| again += 1,
    );
    // History 2: 0 and 1 resent, the other 65533 unavailable.
    assert_eq!((n, again), (2, 2));
    assert_eq!(p.stats().unavailable.load(Ordering::Relaxed), 65_533);
}

#[test]
fn a_history_of_32_frames_keeps_what_its_send_drops_and_answer_resends_it() {
    // The SNV trial's shape (dstack #524): 32 frames at 96 kHz, every 2nd
    // new datagram kept but not sent.
    let mut p = Packets::new(7, 96_000, 32);
    let mut n = 0;
    let mut sent = Vec::new();
    p.push(&frames(4 * 32, 0), |b| {
        n += 1;
        if n % 2 == 1 {
            sent.push(b.to_vec());
        }
    });
    assert_eq!(
        heads(&sent)
            .iter()
            .map(|h| (h.seq, h.first, h.frames, h.rate))
            .collect::<Vec<_>>(),
        [(0, 0, 32, 96_000), (2, 64, 32, 96_000)]
    );
    // Every datagram counts as new (the drop is the network's, as far as
    // the sender's counts go).
    assert_eq!(p.stats().packets.load(Ordering::Relaxed), 4);
    let bridge: SocketAddr = "10.0.0.1:5000".parse().unwrap();
    let mut nack = Vec::new();
    wire::write_nack(&mut nack, 7, &[Range { first: 1, count: 3 }]);
    let mut again = Vec::new();
    assert!(answer(&mut p, &nack, bridge, bridge, |b| again.push(b.to_vec())));
    assert_eq!(
        heads(&again)
            .iter()
            .map(|h| (h.seq, h.resend))
            .collect::<Vec<_>>(),
        [(1, true), (2, true), (3, true)]
    );
    let st = p.stats();
    assert_eq!(st.nacks.load(Ordering::Relaxed), 1);
    assert_eq!(st.resent.load(Ordering::Relaxed), 3);
}

#[test]
fn answer_ignores_another_address_another_stream_and_no_nack() {
    let mut p = Packets::new(7, 96_000, 32);
    p.push(&frames(2 * 32, 0), |_| {});
    let bridge: SocketAddr = "10.0.0.1:5000".parse().unwrap();
    let mut nack = Vec::new();
    wire::write_nack(&mut nack, 7, &[Range { first: 0, count: 1 }]);
    let mut other_stream = Vec::new();
    wire::write_nack(&mut other_stream, 8, &[Range { first: 0, count: 1 }]);
    let mut sent = 0;
    let other: SocketAddr = "10.0.0.2:5000".parse().unwrap();
    assert!(!answer(&mut p, &nack, other, bridge, |_| sent += 1));
    assert!(!answer(&mut p, &other_stream, bridge, bridge, |_| sent += 1));
    assert!(!answer(&mut p, b"junk", bridge, bridge, |_| sent += 1));
    assert_eq!(sent, 0);
    assert_eq!(p.stats().nacks.load(Ordering::Relaxed), 0);
    assert!(answer(&mut p, &nack, bridge, bridge, |_| sent += 1));
    assert_eq!(sent, 1);
    assert_eq!(p.stats().nacks.load(Ordering::Relaxed), 1);
}

#[test]
fn a_skip_passes_its_sequences_and_frames_and_keeps_none_of_them() {
    let mut p = Packets::new(9, 48_000, 2);
    let mut out = Vec::new();
    p.push(&frames(4, 0), |b| out.push(b.to_vec()));
    p.skip(3);
    p.push(&frames(2, 10), |b| out.push(b.to_vec()));
    let h = heads(&out);
    assert_eq!(
        h.iter().map(|a| (a.seq, a.first)).collect::<Vec<_>>(),
        [(0, 0), (1, 2), (5, 10)]
    );
    assert_eq!(p.written(), 12);
    assert_eq!(p.stats().packets.load(Ordering::Relaxed), 3);
    // A skipped sequence is unavailable; a sent one is resent.
    let ranges = [Range { first: 1, count: 4 }];
    let mut again = Vec::new();
    assert_eq!(p.resend(ranges.into_iter(), |b| again.push(b.to_vec())), 1);
    assert_eq!(heads(&again)[0].seq, 1);
    assert_eq!(p.stats().unavailable.load(Ordering::Relaxed), 3);
}

#[test]
#[should_panic(expected = "skip only between whole datagrams")]
fn a_skip_within_a_datagram_is_refused() {
    let mut p = Packets::new(9, 48_000, 2);
    p.push(&frames(1, 0), |_| {});
    p.skip(1);
}

/// dstack #543: the sender keeps the Dante name its bridge sends, and only
/// its bridge's.
#[test]
fn the_bridge_s_name_is_kept_and_no_nack() {
    let mut p = Packets::new(7, 96_000, 32);
    let bridge: SocketAddr = "10.0.0.1:5000".parse().unwrap();
    let other: SocketAddr = "10.0.0.2:5000".parse().unwrap();
    let mut name = Vec::new();
    wire::write_name(&mut name, "nb-bridge");
    assert_eq!(p.stats().dante_name(), None);
    let mut sent = 0;
    assert!(!answer(&mut p, &name, other, bridge, |_| sent += 1));
    assert_eq!(p.stats().dante_name(), None, "another address's");
    assert!(!answer(&mut p, &name, bridge, bridge, |_| sent += 1));
    assert_eq!(p.stats().dante_name().as_deref(), Some("nb-bridge"));
    assert_eq!(sent, 0);
    assert_eq!(p.stats().nacks.load(Ordering::Relaxed), 0);
    // A rename: the newest wins.
    wire::write_name(&mut name, "renamed");
    answer(&mut p, &name, bridge, bridge, |_| sent += 1);
    assert_eq!(p.stats().dante_name().as_deref(), Some("renamed"));
}

/// dstack #543: the sender keeps its bridge's answers to a plan and a
/// rename, and only its bridge's; they are no NACK; a new request forgets
/// them.
#[test]
fn the_bridge_s_rename_answers_are_kept_and_no_nack() {
    let mut p = Packets::new(7, 96_000, 32);
    let bridge: SocketAddr = "10.0.0.1:5000".parse().unwrap();
    let other: SocketAddr = "10.0.0.2:5000".parse().unwrap();
    let rx = vec!["rx-a".to_string()];
    let mut planned = Vec::new();
    wire::write_planned(&mut planned, 4, true, "nb-bridge", Some("why"), &rx);
    let mut sent = 0;
    assert!(!answer(&mut p, &planned, other, bridge, |_| sent += 1));
    assert_eq!(p.stats().plan_result(), None, "another address's");
    assert!(!answer(&mut p, &planned, bridge, bridge, |_| sent += 1));
    assert_eq!(
        p.stats().plan_result(),
        Some(PlanResult {
            id: 4,
            ok: true,
            name: "nb-bridge".into(),
            receivers: rx.clone(),
            reason: Some("why".into()),
        })
    );
    assert_eq!(p.stats().rename_result(), None, "a plan is no rename");
    let mut renamed = Vec::new();
    wire::write_renamed(&mut renamed, 5, true, "choir", None, &rx);
    answer(&mut p, &renamed, bridge, bridge, |_| sent += 1);
    assert_eq!(
        p.stats().rename_result(),
        Some(RenameResult {
            id: 5,
            ok: true,
            name: "choir".into(),
            rerouted: rx.clone(),
            reason: None,
        })
    );
    assert_eq!(p.stats().plan_result().map(|r| r.id), Some(4));
    assert_eq!(sent, 0);
    assert_eq!(p.stats().nacks.load(Ordering::Relaxed), 0);
    // A request (which only a bridge reads) is nothing to a sender.
    let mut ask = Vec::new();
    wire::write_rename(&mut ask, 6, "band", false);
    assert!(!answer(&mut p, &ask, bridge, bridge, |_| sent += 1));
    assert_eq!(p.stats().rename_result().map(|r| r.id), Some(5));
    // A new request forgets both; the next answers are kept again.
    p.stats().forget_rename();
    assert_eq!(
        (p.stats().plan_result(), p.stats().rename_result()),
        (None, None)
    );
    answer(&mut p, &renamed, bridge, bridge, |_| sent += 1);
    answer(&mut p, &planned, bridge, bridge, |_| sent += 1);
    assert_eq!(p.stats().rename_result().map(|r| r.id), Some(5));
    assert_eq!(p.stats().plan_result().map(|r| r.id), Some(4));
}

#[test]
fn a_sender_s_rename_steps_go_to_its_bridge_on_the_wire() {
    let bridge = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    bridge
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let to = bridge.local_addr().unwrap();
    let mut s = Sender::new(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0), to, 48_000).unwrap();
    let from = s.local_addr().unwrap();
    let mut buf = [0u8; 2048];
    s.plan(11, "choir");
    let (n, src) = bridge.recv_from(&mut buf).unwrap();
    assert_eq!(src, from);
    assert_eq!(
        wire::parse(&buf[..n]),
        Ok(Packet::Plan {
            id: 11,
            name: "choir"
        })
    );
    s.rename(11, "choir", true);
    let (n, _) = bridge.recv_from(&mut buf).unwrap();
    assert_eq!(
        wire::parse(&buf[..n]),
        Ok(Packet::Rename {
            id: 11,
            name: "choir",
            reroute: true
        })
    );
    // Its answer is kept once the sender reads.
    let mut answered = Vec::new();
    wire::write_renamed(&mut answered, 11, true, "choir", None, &[]);
    bridge.send_to(&answered, from).unwrap();
    let end = std::time::Instant::now() + Duration::from_secs(5);
    while s.stats().rename_result().is_none() && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
        s.serve_nacks();
    }
    assert_eq!(
        s.stats().rename_result().map(|r| (r.id, r.ok)),
        Some((11, true))
    );
    assert_eq!(s.stats().send_errors.load(Ordering::Relaxed), 0);
}

#[test]
fn a_stream_id_is_the_mix_of_its_inputs_exactly() {
    // Computed apart from the code (splitmix64's finalizer of
    // t + rotl(mono, 29) + n * 0x9e3779b97f4a7c15, XOR pid << 32, folded),
    // so a changed operator shows: a pid whose bits meet the time's.
    assert_eq!(
        stream_id_counted(0xffff_ffff_0000_0000, 0xffff_ffff, 3, 4),
        3_182_993_091
    );
    assert_eq!(stream_id_counted(1_000, 2, 3, 4), 2_368_093_213);
}

/// dstack #543: after a Wi-Fi stall as long as the far buffer, the bridge
/// asks for packets that old; the far sender still has them.
#[test]
fn a_far_sender_resends_a_packet_as_old_as_the_far_buffer() {
    let bridge = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    let to = bridge.local_addr().unwrap();
    let mut s = Sender::new(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0), to, 48_000).unwrap();
    let from = s.local_addr().unwrap();
    // 1.6 s of datagrams (5 ms each).
    for k in 0..320 {
        s.send(&frames(FRAMES, k * FRAMES));
    }
    // The packet sent the owner's 1.5 s before the newest.
    let old = 319 - (1_500_000_000 / 5_000_000);
    bridge.set_nonblocking(true).unwrap();
    let mut buf = [0u8; 2048];
    while bridge.recv_from(&mut buf).is_ok() {}
    bridge.set_nonblocking(false).unwrap();
    bridge
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut nack = Vec::new();
    wire::write_nack(
        &mut nack,
        s.stream(),
        &[Range {
            first: old,
            count: 1,
        }],
    );
    bridge.send_to(&nack, from).unwrap();
    let end = std::time::Instant::now() + Duration::from_secs(5);
    while s.stats().nacks.load(Ordering::Relaxed) == 0 && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
        s.send(&frames(0, 0));
    }
    let st = s.stats();
    assert_eq!(st.nacks.load(Ordering::Relaxed), 1);
    assert_eq!(
        (
            st.resent.load(Ordering::Relaxed),
            st.unavailable.load(Ordering::Relaxed)
        ),
        (1, 0)
    );
    let (n, _) = bridge.recv_from(&mut buf).unwrap();
    let Ok(Packet::Audio(h, _)) = wire::parse(&buf[..n]) else {
        panic!()
    };
    assert_eq!((h.seq, h.resend), (old, true));
}
