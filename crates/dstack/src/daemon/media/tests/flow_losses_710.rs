// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #710: a running device's losses per RX flow: which flows it has,
//! whose they are, and counts that are each flow's own.

use super::*;
use crate::info::{Beat, FlowLoss, FlowState};
use crate::subscribe::resolve::{Multicast, MulticastLookup};

/// [`Records`] whose transmitter "Stage-Box" sends TX 1 as multicast.
struct Shared(Records);

impl Resolver for Shared {
    fn lookup(&self, tx_device: &str, tx_channel: &str) -> Option<Advertised> {
        self.0.lookup(tx_device, tx_channel)
    }

    fn multicast(&self, tx_device: &str, _: &str, _: &Advertised) -> MulticastLookup {
        if tx_device != "Stage-Box" {
            return MulticastLookup::None;
        }
        MulticastLookup::Found(Multicast {
            group: SocketAddrV4::new(Ipv4Addr::new(239, 255, 7, 10), 4321),
            channels: vec![1],
            fpp: 16,
            bits: 24,
            free_slots: None,
        })
    }
}

fn flows(media: &Media) -> Vec<FlowLoss> {
    let f = media.beat().flow_losses().expect("every device counts");
    let now = crate::stream::wake::unix_ms_now();
    assert_eq!(
        f.run_start_unix_ms,
        media.loss_figures().run_start_unix_ms()
    );
    assert!(
        (f.run_start_unix_ms..=now).contains(&f.read_unix_ms),
        "{f:?}"
    );
    f.flows
}

#[tokio::test(flavor = "current_thread")]
async fn the_beat_names_each_flow_its_transmitter_and_its_own_counts() {
    let dir = tempfile::tempdir().unwrap();
    let media = media_on(&device_at(dir.path()), Arc::new(Unready));
    let mut t = stand_in(Ipv4Addr::LOCALHOST, Grant::Handle([0, 0, 0, 4, 1, 1])).await;
    let other = SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 77), 4455);
    let records = Shared(
        Records::default()
            .with("FOH-Card", "TX 1", advert(t.addr, 1))
            .with("Stage-Box", "TX 1", advert(other, 1)),
    );
    assert_eq!(flows(&media), []);
    // The slots counted for flows before these.
    for slot in 0..MAX_FLOWS {
        media.rx.count_for_test(slot, 100, 10, 160);
    }
    lock(&media.manager).set(0, Some(sub("TX 1", "FOH-Card")));
    lock(&media.manager).set(1, Some(sub("TX 1", "Stage-Box")));
    let (mut driver, mut answers, _changes) = driver_of(&media);
    driver.tick(&records);
    let asked = flows(&media);
    assert_eq!(asked.len(), 2, "{asked:?}");
    let of = |list: &[FlowLoss], at: SocketAddrV4| {
        *list.iter().find(|f| f.transmitter == at).expect("its flow")
    };
    let card = of(&asked, t.addr);
    let stage = of(&asked, other);
    assert_eq!(
        (card.state, stage.state),
        (FlowState::Asked, FlowState::Multicast)
    );
    assert_ne!((card.slot, card.number), (stage.slot, stage.number));
    for f in [card, stage] {
        assert_eq!(
            (f.packets, f.gaps, f.lost_frames, f.loss_asks),
            (0, 0, 0, 0)
        );
        assert!(f.began_s < 600 && f.slot >= 1, "{f:?}");
    }
    // What the slot's last flow still loses until the grant is not this
    // flow's.
    media
        .rx
        .count_for_test(usize::from(card.slot) - 1, 100, 26, 416);
    media
        .rx
        .count_for_test(usize::from(stage.slot) - 1, 101, 12, 192);
    assert_eq!(flows(&media), asked);
    answer_next(&mut driver, &mut answers).await;
    assert_eq!(of(&flows(&media), t.addr).gaps, 0);
    assert_eq!(of(&flows(&media), other), stage);
    media
        .rx
        .count_for_test(usize::from(card.slot) - 1, 107, 29, 464);
    driver.tick(&records);
    let now = flows(&media);
    let want = FlowLoss {
        state: FlowState::Unicast,
        packets: 7,
        gaps: 3,
        lost_frames: 48,
        fpp: card.fpp,
        ..card
    };
    assert_eq!(of(&now, t.addr), want, "the same flow goes on");
    assert_eq!(of(&now, other), stage);
    // Its channel gone, the flow is; asked for anew, it is another flow.
    lock(&media.manager).set(0, None);
    driver.tick(&records);
    assert_eq!(flows(&media).len(), 1);
    lock(&media.manager).set(0, Some(sub("TX 1", "FOH-Card")));
    let later = media.rx.now_ns() + 100_000_000_000;
    driver.tick_at(later, &records);
    let again = of(&flows(&media), t.addr);
    assert_ne!(again.number, card.number);
    assert_eq!((again.packets, again.gaps, again.lost_frames), (0, 0, 0));
    t.stops.recv().await;
    t.task.abort();
}
