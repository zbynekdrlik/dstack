// SPDX-License-Identifier: MIT OR Apache-2.0

//! dstack #543 (dcontroller#217 shape v3): a far sender renames its
//! bridge's Dante device in two steps, on loopback through real bridges
//! and a second Dante device.
//!
//! - A plan of a name another device has is refused (taken), as is one
//!   that is no Dante name; a free name's plan asks the host, which names
//!   the receivers a rename would re-route; while a step runs another is
//!   answered busy at once (the reader is never held by the checks or the
//!   host).
//! - The rename: the bridge renames ITSELF (its state file holds the new
//!   name, as for Dante Controller's rename), then re-routes through the
//!   host exactly the planned receivers; a second rename within 5 s is
//!   refused.
//! - A restart keeps the name; with the host down the plan still allows a
//!   rename (no receivers, the reason), and the rename is made.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dlink::bridge::Idle;
use dlink::{Clock, Config, Link, Map, Place, Ports};
use dstack_far::bridge::{Bridge, Options};
use dstack_far::rename::{
    BUSY, HOST_DOWN, Host, HostError, NOT_A_NAME, PlanResult, RenameHost, RenameResult, TAKEN,
    TOO_SOON,
};
use dstack_far::send::Sender;

use crate::one_device;

fn localhost() -> Ipv4Addr {
    Ipv4Addr::LOCALHOST
}

/// Ports of their own (slots 20 and 21, not Dante's defaults or the other whole-path
/// tests'), so a lane running another device test beside it is no clash.
const OTHER_PORTS: Ports = Ports {
    arc: 4460,
    cmc: 8820,
    flows: 4475,
};
const BRIDGE_PORTS: Ports = Ports {
    arc: 4461,
    cmc: 8821,
    flows: 4476,
};

fn start(name: &str, options: &Options) -> Bridge {
    let mut options = options.clone();
    options.ports = Some(BRIDGE_PORTS);
    options.process_id = Some(8);
    let options = &options;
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

fn sender_to(bridge: &Bridge) -> Sender {
    Sender::new(
        SocketAddr::new(localhost().into(), 0),
        bridge.stream_addr(),
        48_000,
    )
    .unwrap()
}

/// Asks `send` again every 200 ms (a lost datagram) until `got` reads its
/// answer, at most 10 s.
fn until<T>(
    s: &mut Sender,
    mut send: impl FnMut(&mut Sender),
    got: impl Fn(&Sender) -> Option<T>,
) -> T {
    let end = Instant::now() + Duration::from_secs(10);
    let mut next = Instant::now();
    while Instant::now() < end {
        if Instant::now() >= next {
            send(s);
            next += Duration::from_millis(200);
        }
        std::thread::sleep(Duration::from_millis(5));
        s.serve_nacks();
        if let Some(r) = got(s) {
            return r;
        }
    }
    panic!("no answer in 10 s");
}

fn plan(s: &mut Sender, id: u32, name: &str) -> PlanResult {
    until(
        s,
        |s| s.plan(id, name),
        |s| s.stats().plan_result().filter(|r| r.id == id),
    )
}

fn rename(s: &mut Sender, id: u32, name: &str, reroute: bool) -> RenameResult {
    until(
        s,
        |s| s.rename(id, name, reroute),
        |s| s.stats().rename_result().filter(|r| r.id == id),
    )
}

fn names(n: &[&str]) -> Vec<String> {
    n.iter().map(|s| s.to_string()).collect()
}

/// The test's host: plans two receivers, re-routes what it is given (or is
/// down), and records every call.
struct FakeHost {
    calls: Arc<Mutex<Vec<String>>>,
    down: bool,
}

impl Host for FakeHost {
    fn plan(&self, old: &str, new: &str) -> Result<Vec<String>, HostError> {
        self.calls.lock().unwrap().push(format!("plan {old} {new}"));
        if self.down {
            return Err(HostError::Down("unreachable".into()));
        }
        Ok(names(&["rx-1", "rx-2"]))
    }

    fn reroute(
        &self,
        old: &str,
        new: &str,
        receivers: &[String],
    ) -> Result<dstack_far::rename::Rerouted, HostError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("reroute {old} {new} {}", receivers.join(",")));
        if self.down {
            return Err(HostError::Down("unreachable".into()));
        }
        Ok(dstack_far::rename::Rerouted::all(receivers.to_vec()))
    }
}

#[test]
fn a_sender_plans_then_renames_its_bridge_which_keeps_the_name() {
    let _one = one_device::hold();
    let dir = tempfile::tempdir().unwrap();
    let place = Place::Ip(localhost());
    // Another Dante device, whose name is taken.
    let other = Link::start_on(
        &Config::new("far-rename-other", dir.path().join("other.toml"))
            .rx(["In"])
            .ports(OTHER_PORTS)
            .process_id(7),
        &place,
        Map {
            rx: vec![0],
            tx: vec![],
        },
        Idle,
        Clock::System,
    )
    .expect("the other device started");
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let state = dir.path().join("bridge.toml");
    let mut options = Options::new(&state);
    options.host = Some(RenameHost::new(FakeHost {
        calls: Arc::clone(&calls),
        down: false,
    }));
    let bridge = start("far-rename-a", &options);
    let mut s = sender_to(&bridge);

    // Step 1, refused: a name another device has, a name Dante refuses.
    let taken = plan(&mut s, 1, "far-rename-other");
    assert_eq!(
        (taken.ok, taken.name.as_str(), taken.reason.as_deref()),
        (false, "far-rename-a", Some(TAKEN))
    );
    assert_eq!(plan(&mut s, 2, "-bad").reason.as_deref(), Some(NOT_A_NAME));
    assert!(calls.lock().unwrap().is_empty(), "the host was not asked");

    // Step 1: while the plan runs (its name check waits 2 s for an
    // answer), another step is answered busy at once.
    s.plan(3, "far-rename-new");
    std::thread::sleep(Duration::from_millis(100));
    let busy_since = Instant::now();
    let busy = rename(&mut s, 4, "far-rename-x", false);
    let busy_took = busy_since.elapsed();
    assert_eq!(busy.reason.as_deref(), Some(BUSY));
    assert!(
        busy_took < Duration::from_secs(1),
        "the busy answer took {busy_took:?}: the reader waited for the rename thread"
    );
    let planned = plan(&mut s, 3, "far-rename-new");
    assert_eq!(
        planned,
        PlanResult {
            id: 3,
            ok: true,
            name: "far-rename-a".into(),
            receivers: names(&["rx-1", "rx-2"]),
            reason: None,
        }
    );

    // Step 2: the bridge renames itself, then the host re-routes the plan's
    // receivers, exactly.
    let renamed = rename(&mut s, 3, "far-rename-new", true);
    assert_eq!(
        renamed,
        RenameResult {
            id: 3,
            ok: true,
            name: "far-rename-new".into(),
            rerouted: names(&["rx-1", "rx-2"]),
            reason: None,
        }
    );
    assert_eq!(
        *calls.lock().unwrap(),
        names(&[
            "plan far-rename-a far-rename-new",
            "reroute far-rename-a far-rename-new rx-1,rx-2"
        ])
    );
    // Kept where Dante Controller's rename is kept: the state file.
    let saved_by = Instant::now() + Duration::from_secs(5);
    while !std::fs::read_to_string(&state)
        .unwrap_or_default()
        .contains("\"far-rename-new\"")
        && Instant::now() < saved_by
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    let saved = std::fs::read_to_string(&state).unwrap();
    assert!(saved.contains("name = \"far-rename-new\""), "{saved}");
    // A second rename at once: the rate limit.
    assert_eq!(
        rename(&mut s, 5, "far-rename-b", false).reason.as_deref(),
        Some(TOO_SOON)
    );
    assert!(bridge.ended().is_none(), "{:?}", bridge.ended());
    drop(s);
    bridge.stop();

    // A restart under the old config name keeps the new name; the host is
    // down now: the plan allows a rename only, and the rename is made.
    let mut options = Options::new(&state);
    options.host = Some(RenameHost::new(FakeHost {
        calls: Arc::clone(&calls),
        down: true,
    }));
    let bridge = start("far-rename-a", &options);
    let mut s = sender_to(&bridge);
    let kept = plan(&mut s, 6, "far-rename-new");
    assert_eq!(
        (kept.ok, kept.name.as_str(), kept.reason),
        (true, "far-rename-new", None),
        "the name it has already"
    );
    let down = plan(&mut s, 7, "far-rename-c");
    assert_eq!(
        (down.ok, down.receivers.len(), down.reason),
        (true, 0, Some(format!("{HOST_DOWN}: unreachable")))
    );
    let made = rename(&mut s, 7, "far-rename-c", false);
    assert_eq!(
        made,
        RenameResult {
            id: 7,
            ok: true,
            name: "far-rename-c".into(),
            rerouted: Vec::new(),
            reason: None,
        }
    );
    drop(s);
    bridge.stop();
    other.stop();
}
