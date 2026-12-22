// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #464: the daemon's tick closes a kernel RX ring the filter
//! detached.

use super::*;
use crate::media::rx::kring::fixture::{TestDevice, TestRing, attached};

#[tokio::test(flavor = "current_thread")]
async fn the_tick_closes_a_ring_the_filter_detached() {
    let dir = tempfile::tempdir().unwrap();
    let device = device_at(dir.path());
    let media = media_on(&device, Arc::new(Unready));
    let records = Records::default();
    let (mut driver, _answers, _changes) = driver_of(&media);
    driver.set_nic(|_| Some(0));
    let ring = TestRing::new(64);
    let handle = TestDevice::default();
    media.rx.attach_kernel_ring(attached(&ring, &handle));
    let mut pump = media.rx.pump_intake().unwrap();
    driver.tick(&records);
    assert_eq!(Arc::strong_count(&handle.refuse), 2, "in use: open");
    ring.detach();
    pump.drain_into_rings(None);
    driver.tick(&records);
    assert_eq!(Arc::strong_count(&handle.refuse), 1, "its handle closed");
}
