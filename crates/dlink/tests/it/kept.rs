// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #537: a real [`Link`] kept by [`Kept`] on the test run's
//! loopback place (#366) comes up by itself, answers its status through
//! [`Kept::with`], is not started again while it runs, and stops. An
//! integration test: it binds the Dante ports on 127.0.0.1, which no unit
//! test may (the mutation gate runs the unit tests in parallel jobs).

use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use dlink::{Block, Config, Kept, Link, Map, Phase, Place, Process, Stopped};

use crate::one_device;

/// An app's processor that writes nothing.
struct Quiet;
impl Process for Quiet {
    fn process(&mut self, _block: &mut Block<'_>) {}
}

#[test]
fn a_kept_link_comes_up_on_its_place_and_runs_until_its_stop() {
    let _one = one_device::hold();
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config::new("kept-link", dir.path().join("dlink.toml"))
        .rx(["In 1", "In 2"])
        .tx(["Out 1", "Out 2"]);
    let k = Kept::spawn(Place::Ip(Ipv4Addr::LOCALHOST), move |place: &Place| {
        let map = Map {
            rx: vec![0],
            tx: vec![],
        };
        Link::start(&cfg, place, map, Quiet)
    })
    .unwrap();

    let end = Instant::now() + Duration::from_secs(20);
    while k.state().phase != Phase::Running {
        assert!(Instant::now() < end, "not running: {:?}", k.state());
        std::thread::sleep(Duration::from_millis(10));
    }
    let status = k.with(Link::status).unwrap();
    assert!(status.starts_with('{'), "{status}");

    // Two of the keeper's 2 s watch looks: a running device is never
    // started again (its `ended` reads None, its address is the same).
    let at_start = k.state().looks;
    while k.state().looks < at_start + 2 {
        assert!(
            Instant::now() < end,
            "the keeper looks no more: {:?}",
            k.state()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let state = k.state();
    assert_eq!(
        (state.phase, state.starts),
        (Phase::Running, 1),
        "{state:?}"
    );
    assert_eq!(state.last_error, None);
    assert_eq!(k.stop(), Some(Stopped::Done));
}
