// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The status's leg-load keys (dstack #425).

use super::*;

/// dstack #425: the leg's NIC load shows after `tx_bytes` once the watch
/// closed a window, in Mbit/s with one decimal, and goes while the leg
/// cannot be read.
#[test]
fn the_status_shows_the_leg_s_nic_load_once_a_window_closed() {
    use crate::host::leg_load::Rates;
    let dir = tempfile::tempdir().unwrap();
    let device = device_at(dir.path());
    let media = media_on(&device, Arc::new(Unready));
    assert!(!status(&media).contains("nic_other"), "no window yet");
    media.leg_load.set(Rates {
        in_bits: 209_550_000,
        out_bits: 5_900_000,
    });
    let s = status(&media);
    for word in words_of(&s, "test-device") {
        assert!(WORDS.contains(&word.as_str()), "{word:?} in {s}");
    }
    assert!(
        s.contains(
            "\"tx_bytes\":0,\"nic_other_in_mbit\":209.5,\"nic_other_out_mbit\":5.9,\"tx_thread\""
        ),
        "{s}"
    );
    media.leg_load.clear();
    assert!(!status(&media).contains("nic_other"), "cleared");
}
