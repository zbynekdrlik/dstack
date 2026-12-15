// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #602: a stopped [`Link`] frees its ports even when the app's
//! hooks hold the device's media (dlisten's status hook holds it for its RX
//! channels). The hook lives in the media, so it held the media alive past
//! the stop: every flow socket stayed bound, and dlisten switched off and
//! on through the contract API could not start again ("RX flow port 29928:
//! Only one usage of each socket address", mbc 15.12.2026). Its own binary:
//! it binds Dante ports on 127.0.0.1 (a slot of its own, 22).

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use dlink::{Block, Config, Link, Map, Place, Ports, Process, Stopped};

/// An app's processor that writes nothing.
struct Quiet;
impl Process for Quiet {
    fn process(&mut self, _block: &mut Block<'_>) {}
}

/// Slot 22's ports: not Dante's defaults, not another whole-device test's.
const PORTS: Ports = Ports {
    arc: 4462,
    cmc: 8822,
    flows: 4477,
};

fn start(state: &std::path::Path) -> Link {
    let cfg = Config::new("stop-frees", state)
        .rx(["In 1", "In 2"])
        .ports(PORTS)
        .process_id(10);
    let map = Map {
        rx: vec![0],
        tx: vec![],
    };
    Link::start(&cfg, &Place::Ip(Ipv4Addr::LOCALHOST), map, Quiet)
        .expect("the device starts on its slot's ports")
}

#[test]
fn a_stopped_link_frees_its_ports_whatever_its_hooks_hold() {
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
