// SPDX-License-Identifier: MIT OR Apache-2.0

//! dstack #543 (dcontroller#217): a far sender asks its bridge to rename
//! the bridge's Dante device, on loopback through real bridges. A bridge
//! with no host answers that it cannot; a bridge with a host hands the
//! request to it (on its own thread) and sends back exactly what the host
//! answered, once per request id however often the sender asks; a name
//! that is no Dante device name and a request within the rate limit never
//! reach the host.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dlink::{Clock, Place, Ports};
use dstack_far::bridge::{Bridge, Options};
use dstack_far::rename::{
    NOT_A_NAME, NOT_SUPPORTED, RenameHost, RenameRequest, RenameResult, TOO_SOON,
};
use dstack_far::send::Sender;

fn localhost() -> Ipv4Addr {
    Ipv4Addr::LOCALHOST
}

fn start(name: &str, options: &Options) -> Bridge {
    Bridge::start_on(
        &Place::Ip(localhost()),
        SocketAddr::new(localhost().into(), 0),
        localhost().into(),
        name,
        options,
        Clock::System,
    )
    .expect("the bridge started")
}

/// Asks `id` for `name` until the bridge's answer to it comes (again every
/// 200 ms, as a lost datagram would need), at most 10 s.
fn ask(s: &mut Sender, id: u32, name: &str) -> RenameResult {
    let end = Instant::now() + Duration::from_secs(10);
    let mut next = Instant::now();
    while Instant::now() < end {
        if Instant::now() >= next {
            s.rename(id, name);
            next += Duration::from_millis(200);
        }
        std::thread::sleep(Duration::from_millis(5));
        s.serve_nacks();
        if let Some(r) = s.stats().rename_result()
            && r.id == id
        {
            return r;
        }
    }
    panic!("no answer to the rename request {id} in 10 s");
}

#[test]
fn a_bridge_hands_a_rename_to_its_host_and_sends_back_its_answer() {
    let dir = tempfile::tempdir().unwrap();
    // A bridge with no host: it cannot rename, and says so.
    let plain = start("far-rename-plain", &Options::new(dir.path().join("a.toml")));
    let mut s = Sender::new(
        SocketAddr::new(localhost().into(), 0),
        plain.stream_addr(),
        48_000,
    )
    .unwrap();
    assert_eq!(
        ask(&mut s, 1, "choir"),
        RenameResult::refused(1, "far-rename-plain", NOT_SUPPORTED)
    );
    drop(s);

    // A bridge with a host that takes 300 ms (a carried rename's work).
    let asked: Arc<Mutex<Vec<RenameRequest>>> = Arc::default();
    let mut options = Options::new(dir.path().join("b.toml"));
    options.ports = Some(Ports {
        arc: 4441,
        cmc: 8801,
        flows: 4456,
    });
    options.process_id = Some(1);
    options.rename = Some(RenameHost::new({
        let asked = Arc::clone(&asked);
        move |r: &RenameRequest| {
            asked.lock().unwrap().push(r.clone());
            std::thread::sleep(Duration::from_millis(300));
            RenameResult {
                id: r.id,
                ok: true,
                name: r.name.clone(),
                reason: Some("the test's host".into()),
            }
        }
    }));
    let hosted = start("far-rename-hosted", &options);
    let mut s = Sender::new(
        SocketAddr::new(localhost().into(), 0),
        hosted.stream_addr(),
        48_000,
    )
    .unwrap();
    let renamed = RenameResult {
        id: 2,
        ok: true,
        name: "choir".into(),
        reason: Some("the test's host".into()),
    };
    assert_eq!(ask(&mut s, 2, "choir"), renamed);
    // Asked again (its answer lost): the same answer, the host not again.
    assert_eq!(ask(&mut s, 2, "choir"), renamed);
    // No Dante name: refused before the host.
    assert_eq!(
        ask(&mut s, 3, "-bad"),
        RenameResult::refused(3, "far-rename-hosted", NOT_A_NAME)
    );
    // Within the rate limit of the last request the host took.
    assert_eq!(
        ask(&mut s, 4, "band"),
        RenameResult::refused(4, "far-rename-hosted", TOO_SOON)
    );
    assert_eq!(
        *asked.lock().unwrap(),
        vec![RenameRequest {
            id: 2,
            name: "choir".into()
        }]
    );
    assert!(hosted.ended().is_none(), "{:?}", hosted.ended());
    drop(s);
    hosted.stop();
    plain.stop();
}
