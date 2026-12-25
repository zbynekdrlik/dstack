use std::net::TcpListener;
use std::sync::PoisonError;
use std::time::Instant;

use super::*;
use crate::announce::link::Via;
use crate::announce::link::hub::Hub;
use crate::announce::mdns::tests::ONE_DAEMON;
use crate::announce::{ARC_SERVICE, Announcer};
use crate::daemon::media::tests::{Unready, device_at, media_on};

const LO: Ipv4Addr = Ipv4Addr::LOCALHOST;
const BOUND: Duration = Duration::from_secs(5);

fn within(what: &str, mut held: impl FnMut() -> bool) {
    let deadline = Instant::now() + BOUND;
    while !held() {
        assert!(Instant::now() < deadline, "{what}: not within 5 s");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// dstack #612: a device with no hub at its start is on its own daemon,
/// and once a hub runs its records and its status move to the hub, and
/// it lets its daemon go.
#[test]
fn a_device_moves_from_its_own_daemon_to_a_hub_that_comes_later() {
    let _one = ONE_DAEMON.lock().unwrap_or_else(PoisonError::into_inner);
    let dir = tempfile::tempdir().unwrap();
    let media = media_on(&device_at(dir.path()), Arc::new(Unready));
    let port = TcpListener::bind((LO, 0)).unwrap().local_addr().unwrap();
    let every = Duration::from_millis(50);
    let side = MdnsSide::start(LO, Some(port), &media, every).unwrap();
    assert_eq!(media.mdns_via.now(), Some(Via::Process));
    let own = match side.at() {
        At::Process(m) => Arc::downgrade(&m),
        At::Hub(_) => panic!("no hub runs: its own daemon"),
    };
    let rec = ServiceRecord {
        service: ARC_SERVICE,
        instance: "side-test".into(),
        host: "side-test.local.".into(),
        ip: LO,
        port: 4440,
        txt: Vec::new(),
    };
    let mut a = Announcer::new(side);
    a.announce(std::slice::from_ref(&rec)).unwrap();
    let kept = own.upgrade().unwrap().settle(BOUND).unwrap();
    assert_eq!(kept.get("register"), Some(&1), "{kept:?}");
    std::thread::sleep(4 * every);
    assert!(!a.follow(), "no hub yet");

    let _hub = Hub::start(TcpListener::bind(port).unwrap()).unwrap();
    within("the move", || a.follow());
    assert!(!a.follow(), "once");
    assert_eq!(media.mdns_via.now(), Some(Via::Service));
    let At::Hub(link) = a.registry().at() else {
        panic!("moved to the hub");
    };
    assert_eq!(link.records(), 0, "announced again by its caller");
    a.announce(std::slice::from_ref(&rec)).unwrap();
    assert_eq!(link.records(), 1);
    // The hub of this test runs in this process and holds the same daemon
    // for its link: the device's own hold is the one that must go.
    within("the device's own daemon let go", || own.strong_count() <= 1);
    a.announce(&[]).unwrap();
    assert_eq!(link.records(), 0, "withdrawn there");
}
