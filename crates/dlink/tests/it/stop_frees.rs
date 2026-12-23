// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #602: a stopped [`Link`] frees its ports even when the app's
//! hooks hold the device's media (dlisten's status hook holds it for its RX
//! channels). The hook lives in the media, so it held the media alive past
//! the stop: every flow socket stayed bound, and dlisten switched off and
//! on through the contract API could not start again ("RX flow port 29928:
//! Only one usage of each socket address", mbc 15.12.2026). It binds
//! Dante ports on 127.0.0.1 (slots of its own, 22 and 23).

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use dlink::{Block, Config, Link, Map, Place, Ports, Process, Stopped};

use crate::one_device;

/// An app's processor that writes nothing.
struct Quiet;
impl Process for Quiet {
    fn process(&mut self, _block: &mut Block<'_>) {}
}

/// Slots 22 and 23 (one a test): not Dante's
/// defaults, not another whole-device test's.
const PORTS: Ports = Ports {
    arc: 4462,
    cmc: 8822,
    flows: 4477,
};
const CALL_PORTS: Ports = Ports {
    arc: 4463,
    cmc: 8823,
    flows: 4478,
};

fn start(state: &std::path::Path) -> Link {
    start_on(state, PORTS, 10)
}

/// A device name per test.
fn name_of(process_id: u16) -> String {
    format!("stop-frees-{process_id}")
}

fn start_on(state: &std::path::Path, ports: Ports, process_id: u16) -> Link {
    let cfg = Config::new(name_of(process_id), state)
        .rx(["In 1", "In 2"])
        .ports(ports)
        .process_id(process_id);
    let map = Map {
        rx: vec![0],
        tx: vec![],
    };
    Link::start(&cfg, &Place::Ip(Ipv4Addr::LOCALHOST), map, Quiet)
        .expect("the device starts on its slot's ports")
}

#[test]
fn a_stopped_link_frees_its_ports_whatever_its_hooks_hold() {
    let _one = one_device::hold();
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("stop-frees.toml");
    for round in 0..3 {
        let link = start(&state);
        let media = Arc::clone(link.media());
        link.set_app_status(move || {
            let _ = media.rx_channels();
            "{}".to_string()
        });
        let media = Arc::clone(link.media());
        link.set_app_command(move |_words| {
            let _ = media.rx_channels();
            Ok(String::new())
        });
        // The status thread has called the hook once.
        std::thread::sleep(Duration::from_millis(1200));
        assert!(link.status().starts_with('{'), "round {round}");
        assert_eq!(link.stop(), Stopped::Done, "round {round}");
    }
}

/// A status call in flight at the stop: the hook takes 1.5 s (longer than
/// the device's stop, shorter than `AppHook::clear`'s 2 s wait), and the
/// stop starts once the second call has begun, so the call is still
/// running when the hooks are cleared. Without the wait the call's copy
/// would still hold the media, and the next start, at once, would fail.
#[test]
fn a_stop_during_a_status_call_still_frees_the_ports() {
    let _one = one_device::hold();
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("stop-frees-call.toml");
    for round in 0..2 {
        let link = start_on(&state, CALL_PORTS, 11);
        let media = Arc::clone(link.media());
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let entered_tx = std::sync::Mutex::new(entered_tx);
        link.set_app_status(move || {
            let _ = media.rx_channels();
            let _ = entered_tx.lock().unwrap().send(());
            std::thread::sleep(Duration::from_millis(1500));
            "{}".to_string()
        });
        for call in 0..2 {
            entered
                .recv_timeout(Duration::from_secs(10))
                .unwrap_or_else(|e| panic!("round {round} call {call}: {e}"));
        }
        assert_eq!(link.stop(), Stopped::Done, "round {round}");
    }
    // The ports are free for another start.
    assert_eq!(start_on(&state, CALL_PORTS, 11).stop(), Stopped::Done);
}
