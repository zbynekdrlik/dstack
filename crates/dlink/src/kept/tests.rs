//! dstack #537: a kept device comes up by itself once its place is there,
//! and starts again when it ended by itself or its interface holds another
//! address. The supervisor's decisions run on a fake device and a fake
//! interface list with short periods; one real [`Link`] on the test run's
//! loopback place proves the wiring. Every wait here is for a count the
//! supervisor moved (a look, a start, a stop), never a fixed sleep.

use super::*;

use std::net::Ipv4Addr;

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
    /// The list cannot be read while set.
    unread: Arc<std::sync::atomic::AtomicBool>,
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
            if list.unread.load(Ordering::SeqCst) {
                return Err("the box's interfaces: refused".into());
            }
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
    assert_eq!(stop_within(k), Some(Stopped::Done));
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
    drop(stop_within(k));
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
    drop(stop_within(k));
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
    drop(stop_within(k));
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
    drop(stop_within(k));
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
    // The keeper's first look, counted from none: `read_more(1)` counted
    // from what it read after the spawn, so a first look made before that
    // read left the test waiting for the next one, an hour away (main CI
    // run 48320906391, 9.12.2026, the coverage job: "not within 10s").
    until("the first look", || list.looks() >= 1);
    let asked = Instant::now();
    assert_eq!(stop_within(k), None);
    assert!(
        asked.elapsed() < WITHIN,
        "the stop waited for the next look"
    );
    assert_eq!(starts.count(), 0);
}

/// `k`'s stop, failing the test when it has not returned within
/// [`WITHIN`] (a keeper that never sees its stop hangs the stop: the test
/// fails instead of timing out).
fn stop_within(k: Keeper<Fake>) -> Option<Stopped> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(k.stop());
    });
    rx.recv_timeout(WITHIN)
        .unwrap_or_else(|_| panic!("the keeper's stop not back within {WITHIN:?}"))
}

/// The stop of a running device returns with the device's stop, at once:
/// the watch's pause ends on the stop, never at its next look.
#[test]
fn a_stop_of_a_running_device_returns_at_once_with_its_stop() {
    let (list, starts) = (List::default(), Starts::default());
    list.set(Some(on(FIRST)));
    let k = Keeper::spawn(
        Place::Iface(IFACE.into()),
        list.look(),
        starts.start(),
        Periods {
            watch: Duration::from_secs(3600),
            ..FAST
        },
    )
    .unwrap();
    until("the device started", || k.state().starts == 1);
    assert_eq!(stop_within(k), Some(Stopped::Done));
    assert_eq!(starts.stops(), 1);
}

/// A keeper dropped without its stop still stops its device (an app that
/// drops its `Kept` leaves no device running).
#[test]
fn a_dropped_keeper_stops_its_device() {
    let (list, starts) = (List::default(), Starts::default());
    list.set(Some(on(FIRST)));
    let k = kept(&list, &starts);
    until("the device started", || k.state().starts == 1);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        drop(k);
        let _ = tx.send(());
    });
    rx.recv_timeout(WITHIN)
        .expect("the dropped keeper not stopped");
    assert_eq!(starts.stops(), 1);
}

/// The production look: a test run's loopback place is served as it is
/// (#366), an address no interface holds is not there yet.
#[test]
fn the_look_takes_the_test_run_s_loopback_and_misses_an_absent_address() {
    let lo = look_up(&Place::Ip(Ipv4Addr::LOCALHOST)).unwrap().unwrap();
    assert_eq!(lo.ip, Ipv4Addr::LOCALHOST);
    assert_eq!(look_up(&Place::Ip(Ipv4Addr::new(192, 0, 2, 77))), Ok(None));
}

/// Once a minute at the production periods, at least every repeat.
#[test]
fn a_repeated_line_is_logged_once_a_minute() {
    assert_eq!(per_minute(Duration::from_secs(1)), 60);
    assert_eq!(per_minute(Duration::from_secs(2)), 30);
    assert_eq!(per_minute(Duration::from_secs(7)), 8);
    assert_eq!(per_minute(Duration::from_secs(120)), 1);
    assert_eq!(per_minute(Duration::ZERO), u32::MAX);
}

/// The wait logs its first look, then once every `every` looks, and the
/// place found after a miss; a place there at the first look logs nothing
/// of the wait.
#[test]
fn the_wait_logs_its_start_once_a_minute_and_the_place_there() {
    let none: Result<Option<()>, ()> = Ok(None);
    let there: Result<Option<()>, ()> = Ok(Some(()));
    let unread: Result<Option<()>, ()> = Err(());
    assert_eq!(wait_note(0, 60, &none), WaitNote::Waiting);
    assert_eq!(wait_note(1, 60, &none), WaitNote::Quiet);
    assert_eq!(wait_note(59, 60, &none), WaitNote::Quiet);
    assert_eq!(wait_note(60, 60, &none), WaitNote::Waiting);
    assert_eq!(wait_note(0, 60, &unread), WaitNote::Unread);
    assert_eq!(wait_note(1, 60, &unread), WaitNote::Quiet);
    assert_eq!(wait_note(120, 60, &unread), WaitNote::Unread);
    assert_eq!(wait_note(0, 60, &there), WaitNote::Quiet);
    assert_eq!(wait_note(1, 60, &there), WaitNote::There);
}

/// The watch notes each change once: the list unread and read again, the
/// address gone and back, another address.
#[test]
fn the_watch_notes_each_change_once() {
    let mut seen = Seen::default();
    let first: Result<Option<IfAddr>, ()> = Ok(Some(on(FIRST)));
    let none: Result<Option<IfAddr>, ()> = Ok(None);
    let unread: Result<Option<IfAddr>, ()> = Err(());
    let second: Result<Option<IfAddr>, ()> = Ok(Some(on(SECOND)));
    assert_eq!(seen.look(&first, FIRST), (None, PlaceNote::Same));
    assert_eq!(seen.look(&none, FIRST), (None, PlaceNote::Gone));
    assert_eq!(seen.look(&none, FIRST), (None, PlaceNote::Same));
    assert_eq!(seen.look(&first, FIRST), (None, PlaceNote::Back));
    assert_eq!(seen.look(&first, FIRST), (None, PlaceNote::Same));
    assert_eq!(
        seen.look(&unread, FIRST),
        (Some(ReadNote::Unread), PlaceNote::Same)
    );
    assert_eq!(seen.look(&unread, FIRST), (None, PlaceNote::Same));
    assert_eq!(
        seen.look(&first, FIRST),
        (Some(ReadNote::ReadAgain), PlaceNote::Same)
    );
    assert_eq!(seen.look(&second, FIRST), (None, PlaceNote::Moved));
}

/// The lines a test captures, the keeper's thread's included (it logs to
/// its spawner's subscriber).
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<String>>>);

impl Lines {
    fn text(&self) -> String {
        self.0.lock().unwrap().join("\n")
    }
    fn count(&self, what: &str) -> usize {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.contains(what))
            .count()
    }
}

/// A field visitor that keeps an event's message.
struct Message<'a>(&'a mut String);
impl tracing::field::Visit for Message<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            *self.0 = format!("{value:?}");
        }
    }
}

impl tracing::Subscriber for Lines {
    fn register_callsite(
        &self,
        _: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::sometimes()
    }
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut m = String::new();
        event.record(&mut Message(&mut m));
        self.0.lock().unwrap().push(m);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// A global subscriber that answers "sometimes" for every callsite and
/// enables nothing, set once (as dstack's `test_log::undecided`): a
/// callsite first hit with no subscriber is never cached as "never", so a
/// test's scoped capture sees it.
fn undecided() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        #[derive(Clone)]
        struct Undecided;
        impl tracing::Subscriber for Undecided {
            fn register_callsite(
                &self,
                _: &'static tracing::Metadata<'static>,
            ) -> tracing::subscriber::Interest {
                tracing::subscriber::Interest::sometimes()
            }
            fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
                false
            }
            fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
                tracing::span::Id::from_u64(1)
            }
            fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
            fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
            fn event(&self, _: &tracing::Event<'_>) {}
            fn enter(&self, _: &tracing::span::Id) {}
            fn exit(&self, _: &tracing::span::Id) {}
        }
        tracing::subscriber::set_global_default(Undecided)
            .expect("no other global subscriber in dlink's lib tests");
    });
}

/// A keeper spawned under a capture: its lines and the keeper.
fn captured(list: &List, starts: &Starts) -> (Lines, Keeper<Fake>) {
    undecided();
    let lines = Lines::default();
    let k = tracing::subscriber::with_default(lines.clone(), || kept(list, starts));
    (lines, k)
}

/// Every step of a start is in the log: the wait, the list unread, the
/// place there, the failed start, the device running.
#[test]
fn the_wait_and_the_start_are_logged() {
    let (list, starts) = (List::default(), Starts::default());
    list.unread.store(true, Ordering::SeqCst);
    starts.failing.store(1, Ordering::SeqCst);
    let (lines, k) = captured(&list, &starts);
    list.read_more(2);
    list.unread.store(false, Ordering::SeqCst);
    list.read_more(2);
    list.set(Some(on(FIRST)));
    until("the device started", || k.state().starts == 1);
    drop(stop_within(k));
    let text = lines.text();
    assert_eq!(
        lines.count("the device's place cannot be looked up"),
        1,
        "{text}"
    );
    // The wait's first look could not read the list: that is its first
    // line, and the next of either kind is a minute later.
    assert_eq!(lines.count("waiting for the device's place"), 0, "{text}");
    assert_eq!(lines.count("the device's place is there now"), 1, "{text}");
    assert_eq!(lines.count("the device did not start"), 1, "{text}");
    assert_eq!(lines.count("the device runs"), 1, "{text}");
    assert_eq!(lines.count("the app's stop"), 1, "{text}");
}

/// The watch logs each change once: the list unread and read again, the
/// address gone and back, another address.
#[test]
fn the_watch_logs_each_change_once() {
    let (list, starts) = (List::default(), Starts::default());
    list.set(Some(on(FIRST)));
    let (lines, k) = captured(&list, &starts);
    until("the device started", || k.state().starts == 1);
    list.unread.store(true, Ordering::SeqCst);
    list.read_more(3);
    list.unread.store(false, Ordering::SeqCst);
    list.set(None);
    list.read_more(3);
    list.set(Some(on(FIRST)));
    list.read_more(3);
    list.set(Some(on(SECOND)));
    until("the device started again", || k.state().starts == 2);
    drop(stop_within(k));
    let text = lines.text();
    assert_eq!(
        lines.count("the device's place cannot be looked up"),
        1,
        "{text}"
    );
    assert_eq!(lines.count("the device's place is read again"), 1, "{text}");
    assert_eq!(lines.count("the device's address is gone"), 1, "{text}");
    assert_eq!(lines.count("the device's address is back"), 1, "{text}");
    assert_eq!(lines.count("holds another IPv4 address now"), 1, "{text}");
}

/// A wait whose first look finds no place says so once, and the place
/// there when it comes.
#[test]
fn a_wait_for_a_place_not_there_is_logged_at_its_start() {
    let (list, starts) = (List::default(), Starts::default());
    let (lines, k) = captured(&list, &starts);
    list.read_more(3);
    list.set(Some(on(FIRST)));
    until("the device started", || k.state().starts == 1);
    drop(stop_within(k));
    let text = lines.text();
    assert_eq!(lines.count("waiting for the device's place"), 1, "{text}");
    assert_eq!(lines.count("the device's place is there now"), 1, "{text}");
}

/// The app's stop asked while the start runs (a start takes a while):
/// the new device is stopped at once, never left running or watched.
#[test]
fn a_stop_during_the_start_stops_the_new_device_at_once() {
    let (list, starts) = (List::default(), Starts::default());
    list.set(Some(on(FIRST)));
    let asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let start = {
        let (asked, mut inner) = (Arc::clone(&asked), starts.start());
        move |place: &Place| {
            until("the stop asked", || asked.load(Ordering::SeqCst));
            std::thread::sleep(Duration::from_millis(50));
            inner(place)
        }
    };
    undecided();
    let lines = Lines::default();
    let k = tracing::subscriber::with_default(lines.clone(), || {
        Keeper::spawn(Place::Iface(IFACE.into()), list.look(), start, FAST).unwrap()
    });
    until("the start entered", || {
        starts.count() == 0 && list.looks() >= 1
    });
    asked.store(true, Ordering::SeqCst);
    assert_eq!(stop_within(k), Some(Stopped::Done));
    assert_eq!(starts.stops(), 1);
    let text = lines.text();
    assert_eq!(
        lines.count("the app's stop came during its start"),
        1,
        "{text}"
    );
    assert_eq!(lines.count("the device runs"), 0, "{text}");
}

/// The app's stop asked while the place was being found: no start.
#[test]
fn a_stop_while_the_place_is_found_starts_nothing() {
    let starts = Starts::default();
    let asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let look: Look = {
        let asked = Arc::clone(&asked);
        Box::new(move |_place: &Place| {
            until("the stop asked", || asked.load(Ordering::SeqCst));
            std::thread::sleep(Duration::from_millis(50));
            Ok(Some(on(FIRST)))
        })
    };
    let k = Keeper::spawn(Place::Iface(IFACE.into()), look, starts.start(), FAST).unwrap();
    asked.store(true, Ordering::SeqCst);
    assert_eq!(stop_within(k), None);
    assert_eq!(starts.count(), 0);
}

/// A start that panics is a failed start: tried again, the keeper lives on.
#[test]
fn a_start_that_panics_is_tried_again() {
    let (list, starts) = (List::default(), Starts::default());
    list.set(Some(on(FIRST)));
    let start = {
        let (mut inner, mut calls) = (starts.start(), 0);
        move |place: &Place| {
            calls += 1;
            assert!(calls > 1, "the app's start panics once");
            inner(place)
        }
    };
    let k = Keeper::spawn(Place::Iface(IFACE.into()), list.look(), start, FAST).unwrap();
    until("the device started", || k.state().starts == 1);
    let state = k.state();
    assert_eq!(state.last_error.as_deref(), Some("the start panicked"));
    assert!(state.looks >= 1, "{state:?}");
    drop(stop_within(k));
}

/// The state counts the keeper's looks, waiting and watching.
#[test]
fn the_state_counts_the_keeper_s_looks() {
    let (list, starts) = (List::default(), Starts::default());
    let k = kept(&list, &starts);
    list.read_more(3);
    // The fake counts a look as it is called, the keeper once it returned:
    // the state can trail the list by the look in progress (windows-2025,
    // v0.6.251 tag CI: 2 read right after the list's 3), so wait for it.
    until("the waiting looks counted", || k.state().looks >= 3);
    list.set(Some(on(FIRST)));
    until("the device started", || k.state().starts == 1);
    let at_start = k.state().looks;
    list.read_more(3);
    until("the watch's looks counted", || {
        k.state().looks >= at_start + 3
    });
    drop(stop_within(k));
}

/// A setup error (the config, the state file) is kept with its kind.
#[test]
fn a_setup_error_is_kept_with_its_kind() {
    let (list, starts) = (List::default(), Starts::default());
    list.set(Some(on(FIRST)));
    let start = {
        let (mut inner, mut calls) = (starts.start(), 0);
        move |place: &Place| {
            calls += 1;
            if calls == 1 {
                return Err(HostError::Setup("dlink config: no channel".into()));
            }
            inner(place)
        }
    };
    let k = Keeper::spawn(Place::Iface(IFACE.into()), list.look(), start, FAST).unwrap();
    until("the device started", || k.state().starts == 1);
    assert_eq!(
        k.state().last_error.as_deref(),
        Some("setup: dlink config: no channel")
    );
    drop(stop_within(k));
}

/// dstack #720: a test ends the running device, once; without one it does
/// nothing.
#[test]
fn a_device_a_test_ended_starts_again_once() {
    let (list, starts) = (List::default(), Starts::default());
    let k = kept(&list, &starts);
    k.end_device();
    list.set(Some(on(FIRST)));
    until("the device started", || k.state().starts == 1);
    k.end_device();
    until("the device started again", || k.state().starts == 2);
    assert_eq!(starts.stops(), 1);
    assert_eq!(
        k.state().last_error.as_deref(),
        Some("the device ended: a test ended it")
    );
    let looks = k.state().looks;
    until("it is watched on", || k.state().looks > looks + 3);
    assert_eq!(k.state().starts, 2);
    drop(stop_within(k));
}
