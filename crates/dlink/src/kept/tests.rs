//! dstack #537: a kept device comes up by itself once its place is there,
//! and starts again when it ended by itself or its interface holds another
//! address. The supervisor's decisions run on a fake device and a fake
//! interface list with short periods; one real [`Link`] on the test run's
//! loopback place proves the wiring. Every wait here is for a count the
//! supervisor moved (a look, a start, a stop), never a fixed sleep.

use super::*;

use std::net::Ipv4Addr;

use crate::{Block, Process};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::Instant;

/// How long a test waits for the supervisor to have done a thing.
const WITHIN: Duration = Duration::from_secs(10);

/// Short periods: a look every 5 ms, a failed start tried after 5 ms.
const FAST: Periods = Periods {
    wait: Duration::from_millis(5),
    watch: Duration::from_millis(5),
    retry: Duration::from_millis(5),
};

/// Waits until `done` holds, failing the test after [`WITHIN`].
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + WITHIN;
    while !done() {
        assert!(Instant::now() < end, "not within {WITHIN:?}: {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The device's interface as the fake list shows it.
const IFACE: &str = "rig0.70";
const FIRST: Ipv4Addr = Ipv4Addr::new(10, 77, 7, 21);
const SECOND: Ipv4Addr = Ipv4Addr::new(10, 77, 7, 22);

fn on(ip: Ipv4Addr) -> IfAddr {
    IfAddr {
        name: IFACE.into(),
        ip,
        netmask: Ipv4Addr::new(255, 255, 255, 0),
    }
}

/// The fake interface list: the address the interface holds (`None`: not
/// there yet), and how many looks read it.
#[derive(Clone, Default)]
struct List {
    now: Arc<Mutex<Option<IfAddr>>>,
    looks: Arc<AtomicU32>,
}

impl List {
    fn set(&self, a: Option<IfAddr>) {
        *self.now.lock().unwrap() = a;
    }
    fn looks(&self) -> u32 {
        self.looks.load(Ordering::SeqCst)
    }
    /// Waits until the supervisor read the list `n` more times.
    fn read_more(&self, n: u32) {
        let from = self.looks();
        until("the list read again", || self.looks() >= from + n);
    }
    fn look(&self) -> Look {
        let list = self.clone();
        Box::new(move |_place: &Place| {
            list.looks.fetch_add(1, Ordering::SeqCst);
            Ok(list.now.lock().unwrap().clone())
        })
    }
}

/// A fake device: its end (set by the test), and the count of stops of all
/// its instances.
struct Fake {
    ended: Arc<Mutex<Option<String>>>,
    stops: Arc<AtomicUsize>,
}

impl Device for Fake {
    fn ended(&self) -> Option<String> {
        self.ended.lock().unwrap().clone()
    }
    fn stop(self) -> Stopped {
        self.stops.fetch_add(1, Ordering::SeqCst);
        Stopped::Done
    }
}

/// The starts of the fake device: how many ran, how many of the next ones
/// fail, each running instance's end, and the stops of all instances.
#[derive(Clone, Default)]
struct Starts {
    count: Arc<AtomicUsize>,
    failing: Arc<AtomicUsize>,
    ended: Arc<Mutex<Option<String>>>,
    stops: Arc<AtomicUsize>,
}

impl Starts {
    fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
    fn stops(&self) -> usize {
        self.stops.load(Ordering::SeqCst)
    }
    fn start(&self) -> impl FnMut(&Place) -> Result<Fake, HostError> + Send + 'static {
        let s = self.clone();
        move |_place: &Place| {
            s.count.fetch_add(1, Ordering::SeqCst);
            if s.failing
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
            {
                return Err(HostError::Run("the device's ports are taken".into()));
            }
            *s.ended.lock().unwrap() = None;
            Ok(Fake {
                ended: Arc::clone(&s.ended),
                stops: Arc::clone(&s.stops),
            })
        }
    }
}

fn kept(list: &List, starts: &Starts) -> Keeper<Fake> {
    Keeper::spawn(
        Place::Iface(IFACE.into()),
        list.look(),
        starts.start(),
        FAST,
    )
    .unwrap()
}

/// The defect: OBS started before the Dante VLAN's DHCP lease, the start
/// failed once and the device never came up (strih-snv, stream-snv,
/// 5.12.2026). A kept device waits, then starts by itself.
#[test]
fn a_device_whose_interface_has_no_address_yet_starts_once_it_has_one() {
    let (list, starts) = (List::default(), Starts::default());
    let k = kept(&list, &starts);
    list.read_more(3);
    assert_eq!(
        starts.count(),
        0,
        "no start while the interface has no address"
    );
    assert_eq!(k.state().phase, Phase::Waiting);
    assert!(k.with(|_| ()).is_none());

    list.set(Some(on(FIRST)));
    until("the device started", || k.with(|_| ()).is_some());
    let state = k.state();
    assert_eq!((state.phase, state.starts), (Phase::Running, 1));
    assert_eq!(k.stop(), Some(Stopped::Done));
    assert_eq!(starts.stops(), 1);
}

/// A start that fails (ports taken, a socket refused) is tried again, never
/// given up, and the error is in the state until a start succeeds.
#[test]
fn a_failed_start_is_tried_again_until_it_succeeds() {
    let (list, starts) = (List::default(), Starts::default());
    starts.failing.store(2, Ordering::SeqCst);
    list.set(Some(on(FIRST)));
    let k = kept(&list, &starts);
    until("the device started", || k.with(|_| ()).is_some());
    assert_eq!(starts.count(), 3);
    let state = k.state();
    assert_eq!((state.phase, state.starts), (Phase::Running, 1));
    assert_eq!(
        state.last_error.as_deref(),
        Some("run: the device's ports are taken")
    );
    drop(k.stop());
}

/// A new DHCP lease: the interface holds another address. The device bound
/// to the old one is stopped and started again on the new one.
#[test]
fn another_address_on_the_interface_starts_the_device_again() {
    let (list, starts) = (List::default(), Starts::default());
    list.set(Some(on(FIRST)));
    let k = kept(&list, &starts);
    until("the device started", || k.state().starts == 1);

    list.set(Some(on(SECOND)));
    until("the device started again", || k.state().starts == 2);
    assert_eq!(
        starts.stops(),
        1,
        "the old device stopped before the new start"
    );
    assert_eq!(k.state().phase, Phase::Running);
    drop(k.stop());
}

/// An address only gone (a cable out, a NIC reset) is the running device's
/// own watches' (#282, #409, #411, #414, #451): no stop, and the same
/// address back starts nothing.
#[test]
fn an_address_gone_and_back_leaves_the_device_running() {
    let (list, starts) = (List::default(), Starts::default());
    list.set(Some(on(FIRST)));
    let k = kept(&list, &starts);
    until("the device started", || k.state().starts == 1);

    list.set(None);
    list.read_more(3);
    list.set(Some(on(FIRST)));
    list.read_more(3);
    assert_eq!((starts.count(), starts.stops()), (1, 0));
    assert_eq!(k.state().phase, Phase::Running);
    drop(k.stop());
}

/// A device that ended by itself (its serving failed) is started again.
#[test]
fn a_device_that_ended_by_itself_starts_again() {
    let (list, starts) = (List::default(), Starts::default());
    list.set(Some(on(FIRST)));
    let k = kept(&list, &starts);
    until("the device started", || k.state().starts == 1);

    *starts.ended.lock().unwrap() = Some("the ARC socket failed".into());
    until("the device started again", || k.state().starts == 2);
    assert_eq!(starts.stops(), 1);
    assert_eq!(
        k.state().last_error.as_deref(),
        Some("the device ended: the ARC socket failed")
    );
    drop(k.stop());
}

/// The app's stop ends a wait at once (the app's shutdown never hangs on
/// a place that never comes, #230) and starts nothing.
#[test]
fn a_stop_ends_the_wait_and_starts_nothing() {
    let (list, starts) = (List::default(), Starts::default());
    let k = Keeper::spawn(
        Place::Iface(IFACE.into()),
        list.look(),
        starts.start(),
        Periods {
            wait: Duration::from_secs(3600),
            ..FAST
        },
    )
    .unwrap();
    list.read_more(1);
    let asked = Instant::now();
    assert_eq!(k.stop(), None);
    assert!(
        asked.elapsed() < WITHIN,
        "the stop waited for the next look"
    );
    assert_eq!(starts.count(), 0);
}

/// The wiring with a real device: a [`Link`] on the test run's loopback
/// place (#366), kept, comes up once the list shows its place and answers
/// its status through [`Kept::with`].
#[test]
fn a_kept_link_comes_up_when_its_place_appears() {
    let (dir, cfg) = crate::tests::start::own_state();
    let list = List::default();
    let place = Place::Ip(Ipv4Addr::LOCALHOST);
    let k = Kept(
        Keeper::spawn(
            place,
            list.look(),
            move |place: &Place| Link::start(&cfg, place, crate::tests::start::rx_only(), Quiet),
            FAST,
        )
        .unwrap(),
    );
    list.read_more(2);
    assert_eq!(k.state().phase, Phase::Waiting);
    list.set(Some(IfAddr {
        name: "lo".into(),
        ip: Ipv4Addr::LOCALHOST,
        netmask: Ipv4Addr::new(255, 0, 0, 0),
    }));
    until("the link started", || k.state().phase == Phase::Running);
    let status = k.with(Link::status).unwrap();
    assert!(status.starts_with('{'), "{status}");
    assert_eq!(k.stop(), Some(Stopped::Done));
    drop(dir);
}

/// An app's processor that writes nothing.
struct Quiet;
impl Process for Quiet {
    fn process(&mut self, _block: &mut Block<'_>) {}
}
