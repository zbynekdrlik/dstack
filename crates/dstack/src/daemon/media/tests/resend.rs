// SPDX-License-Identifier: MIT OR Apache-2.0
//! dstack #524: a device's media threads bring its resend server, as its
//! config says, and end it with them.
use super::*;
use crate::resend::wire::{self, Datagram, Status};

/// A loopback port for one test's resend server, never one a port-0 bind
/// is handed by default: below every OS's default ephemeral range (Linux
/// from 32768, Windows and macOS from 49152), from a start spread over
/// 12000 ports by the test process's id (two test processes beside each
/// other share a port only when their starts fall within a few ports), a
/// port per call, the first of them free now. The OS's own pick, released
/// at once, was handed again to a test running beside this one (CI runs
/// 48287448215 and 48334080205, 9.12.2026: `AddrInUse`).
fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU16, Ordering};
    static NEXT: AtomicU16 = AtomicU16::new(0);
    const BASE: u32 = 20_000;
    const SPREAD: u32 = 12_000;
    let start = std::process::id().wrapping_mul(7_919) % SPREAD;
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        assert!(
            n < 200,
            "no free test port in 200 tries from {}",
            BASE + start
        );
        let port = (BASE + (start + u32::from(n)) % SPREAD) as u16;
        if std::net::UdpSocket::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

fn device_with(dir: &Path, serve: bool, port: u16) -> Device {
    let mut device = device_at(dir);
    device.cfg.resend_serve = Some(serve);
    device.cfg.resend_port = Some(port);
    device
}

/// A HELLO for `flow_port` from 127.0.0.1 to 127.0.0.1:`port`; the
/// answer, if any came within `wait`.
async fn hello(port: u16, flow_port: u16, wait: Duration) -> Option<Vec<u8>> {
    let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut b = Vec::new();
    wire::write_hello(&mut b, flow_port);
    s.send_to(&b, ("127.0.0.1", port)).await.unwrap();
    let mut buf = [0u8; 64];
    match tokio::time::timeout(wait, s.recv(&mut buf)).await {
        Ok(Ok(n)) => Some(buf[..n].to_vec()),
        _ => None,
    }
}

/// A TX flow of the device's TX 1 to a receiver socket on 127.0.0.1; the
/// socket (held for the flow's port).
fn a_flow(media: &Media) -> std::net::UdpSocket {
    let rx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let SocketAddr::V4(at) = rx.local_addr().unwrap() else {
        panic!("an IPv4 socket");
    };
    let mut c = media.tx.lock();
    let req = crate::flows::control::FlowRequest {
        rx_host: "peer-device".to_string(),
        rx_flow_name: "flow-1".to_string(),
        sample_rate: 96_000,
        bits: 24,
        channels: vec![Some(1)],
        fpp: 32,
        rx: at,
    };
    c.table.add(&req, media.tx.now_ns()).unwrap();
    media.tx.publish(&c);
    rx
}

#[tokio::test]
async fn the_threads_serve_resends_on_the_device_s_port_and_end_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let device = device_with(dir.path(), true, port);
    let media = media_on(&device, Arc::new(Unready));
    let rx = a_flow(&media);
    let flow_port = rx.local_addr().unwrap().port();
    let threads = media.spawn_threads().unwrap();
    let answer = hello(port, flow_port, BOUND).await.expect("a WELCOME");
    match wire::parse(&answer) {
        Ok(Datagram::Welcome(w)) => {
            assert_eq!((w.flow_port, w.status), (flow_port, Status::Granted));
        }
        other => panic!("not a WELCOME: {other:?}"),
    }
    assert!(threads.stop(&media, THREADS_WAIT).await);
    // The port is free again once the threads ended.
    assert!(
        crate::winsock::comes_free(([127, 0, 0, 1], port).into()),
        "the resend port released"
    );
}

/// dstack #524: a source serves on every profile unless told not to
/// (dasio, a `low_latency` device, has served since 8.12.2026 at no cost
/// seen); at its 1 ms it does not ask itself.
#[tokio::test]
async fn a_low_latency_device_serves_resends_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let mut device = device_at(dir.path());
    assert_eq!(device.cfg.timing, crate::device::TimingProfile::LowLatency);
    assert_eq!(device.cfg.resend_serve, None);
    device.cfg.resend_port = Some(port);
    let media = media_on(&device, Arc::new(Unready));
    let rx = a_flow(&media);
    let threads = media.spawn_threads().unwrap();
    let flow_port = rx.local_addr().unwrap().port();
    let answer = hello(port, flow_port, BOUND).await.expect("a WELCOME");
    assert!(matches!(
        wire::parse(&answer),
        Ok(Datagram::Welcome(w)) if w.status == Status::Granted
    ));
    assert_eq!(
        media.resend_links.ability(),
        crate::resend::links::Ability::LowLatency
    );
    assert!(threads.stop(&media, THREADS_WAIT).await);
}

/// dstack #524: `resend_serve = false` on a `low_latency` device that
/// does not ask opens no port.
#[tokio::test]
async fn a_device_with_resend_serve_off_opens_no_port() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let device = device_with(dir.path(), false, port);
    let media = media_on(&device, Arc::new(Unready));
    let threads = media.spawn_threads().unwrap();
    // No resend server runs, so nothing holds the port. Asked of the
    // threads, never by binding the port again: `free_port` let it go, and
    // a test running beside this one may hold it then (CI run 48287448215,
    // 9.12.2026: `AddrInUse`).
    assert!(threads.resend.is_none(), "no resend server");
    let rx = a_flow(&media);
    let flow_port = rx.local_addr().unwrap().port();
    assert!(
        hello(port, flow_port, Duration::from_millis(300))
            .await
            .is_none()
    );
    assert!(
        media.tx.resend_history().is_none(),
        "the TX pass keeps nothing"
    );
    assert!(threads.stop(&media, THREADS_WAIT).await);
}

#[tokio::test]
async fn a_resend_port_already_taken_leaves_the_device_running() {
    let dir = tempfile::tempdir().unwrap();
    let taken = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let device = device_with(dir.path(), true, port);
    let media = media_on(&device, Arc::new(Unready));
    let threads = media
        .spawn_threads()
        .expect("the media threads start anyway");
    assert!(
        media.tx.resend_history().is_none(),
        "no server, nothing kept"
    );
    assert!(threads.stop(&media, THREADS_WAIT).await);
}

/// dstack #524: a `normal` device may ask at any time, so its endpoint
/// runs on its resend port from the start even when it serves none and no
/// flow is linked yet; with no dstack source it makes no resend state.
#[tokio::test]
async fn a_normal_device_that_serves_none_still_runs_its_endpoint_to_ask() {
    use crate::resend::links::Ability;
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let mut device = device_with(dir.path(), false, port);
    device.cfg.timing = crate::device::TimingProfile::Normal;
    let media = media_on(&device, Arc::new(Unready));
    let threads = media.spawn_threads().unwrap();
    assert_eq!(
        threads.resend.as_ref().map(|r| r.port()),
        Some(port),
        "the endpoint runs on the resend port"
    );
    assert!(
        std::net::UdpSocket::bind(("127.0.0.1", port)).is_err(),
        "the endpoint holds the resend port"
    );
    let links = &media.resend_links;
    assert_eq!((links.ability(), links.serves()), (Ability::Asks, false));
    media.publish(&media.manager.lock().unwrap());
    assert!(media.rx.asking().is_none(), "no flow, nothing asked");
    assert!(threads.stop(&media, THREADS_WAIT).await);
}

/// A switch for the test device, on or off, from `source`.
fn switch_ask(on: u8, source: &str) -> crate::info::resend_links::SwitchAsk {
    use crate::info::resend_links::Name;
    crate::info::resend_links::SwitchAsk {
        tag: 3,
        on,
        receiver: Name::new("test-device"),
        source: Some(Name::new(source)),
    }
}

/// dstack #524: a `normal` device's links are on from its start but those
/// its state switches off; one switched on again while it runs (the info
/// port's switch through the running device's beat) leaves the state file
/// and the manager with no restart; the switch moves no latency.
#[tokio::test]
async fn a_serving_normal_device_takes_a_link_switched_at_run_time() {
    use crate::info::Beat;
    use crate::resend::links::{Ability, Outcome};
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let mut device = device_with(dir.path(), true, port);
    device.cfg.timing = crate::device::TimingProfile::Normal;
    device.state.resend_off = vec!["Program-Sender".to_string()];
    let latency = device.cfg.latency_ns;
    let started = crate::stream::wake::unix_ms_now();
    let media = media_on(&device, Arc::new(Unready));
    let ended = crate::stream::wake::unix_ms_now();
    let threads = media.spawn_threads().unwrap();
    let links = &media.resend_links;
    assert!(
        (started..=ended).contains(&links.started_unix_ms()),
        "the counters' base is the device's start"
    );
    assert_eq!(
        (links.ability(), links.serves(), links.port()),
        (Ability::Asks, true, port)
    );
    {
        let m = media.manager.lock().unwrap();
        assert!(!m.resend_on("program-sender") && m.resend_on("another"));
    }
    let beat = crate::info::Sources {
        device: Some(Arc::new(std::sync::Mutex::new(device))),
        ..media.beat()
    };
    let before = beat.resend_state().expect("a running device's state");
    assert_eq!(
        (before.ability, before.links_total, before.resend_port),
        (Ability::Asks, 0, port)
    );
    let s = beat
        .resend_switch(&switch_ask(1, "Program-Sender"), None)
        .expect("our name");
    assert_eq!(
        (s.outcome, s.linked, s.links_total),
        (Outcome::Done, true, 0),
        "on; no flow comes from it yet, so it is not among the linked sources"
    );
    assert!(media.manager.lock().unwrap().resend_on("program-sender"));
    let saved = std::fs::read_to_string(dir.path().join("state.toml")).unwrap();
    assert!(!saved.contains("resend"), "{saved}");
    let s = beat
        .resend_switch(&switch_ask(0, "Program-Sender"), None)
        .expect("our name");
    assert_eq!((s.outcome, s.linked), (Outcome::Done, false));
    assert!(!media.manager.lock().unwrap().resend_on("program-sender"));
    let saved = std::fs::read_to_string(dir.path().join("state.toml")).unwrap();
    assert!(
        saved.contains("resend_from = [\"!program-sender\"]"),
        "{saved}"
    );
    assert_eq!(media.manager.lock().unwrap().latency_ns(), latency);
    assert!(threads.stop(&media, THREADS_WAIT).await);
}

/// dstack #524: a `normal` device whose resend port is taken runs no
/// endpoint: a switch is refused `no_endpoint`; a `low_latency` device refuses it `low_latency`, whatever it serves; the
/// beat without the device answers no switch.
#[tokio::test]
async fn a_device_whose_endpoint_does_not_ask_refuses_a_switch() {
    use crate::info::Beat;
    use crate::resend::links::{Ability, Outcome};
    let taken = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let taken = (taken.local_addr().unwrap().port(), taken);
    for (timing, port, serves, ability) in [
        (
            crate::device::TimingProfile::Normal,
            taken.0,
            false,
            Ability::NoEndpoint,
        ),
        (
            crate::device::TimingProfile::LowLatency,
            free_port(),
            true,
            Ability::LowLatency,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut device = device_with(dir.path(), true, port);
        device.cfg.timing = timing;
        let media = media_on(&device, Arc::new(Unready));
        let threads = media.spawn_threads().unwrap();
        assert_eq!(media.resend_links.ability(), ability);
        assert_eq!(media.resend_links.serves(), serves);
        assert!(
            media
                .beat()
                .resend_switch(&switch_ask(1, "x"), None)
                .is_none()
        );
        let beat = crate::info::Sources {
            device: Some(Arc::new(std::sync::Mutex::new(device))),
            ..media.beat()
        };
        let s = beat.resend_switch(&switch_ask(0, "x"), None).unwrap();
        let refused = match ability {
            Ability::NoEndpoint => Outcome::NoEndpoint,
            _ => Outcome::LowLatency,
        };
        let on = timing == crate::device::TimingProfile::Normal;
        assert_eq!((s.outcome, s.linked), (refused, on), "nothing changed");
        assert_eq!(media.manager.lock().unwrap().resend_on("x"), on);
        assert_eq!(beat.resend_state().unwrap().ability, ability);
        assert!(threads.stop(&media, THREADS_WAIT).await);
    }
}

/// dstack #753: the latency decides whether a `low_latency` device asks:
/// at the floor its endpoint asks as a `normal` device's does, below it
/// nothing is looked up, asked or made.
#[tokio::test]
async fn a_low_latency_device_with_the_time_asks() {
    use crate::resend::asks::LOW_LATENCY_ASK_NS;
    use crate::resend::links::Ability;
    for (latency_ns, ability) in [
        (LOW_LATENCY_ASK_NS, Ability::Asks),
        (LOW_LATENCY_ASK_NS - 1, Ability::LowLatency),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut device = device_with(dir.path(), true, free_port());
        assert_eq!(device.cfg.timing, crate::device::TimingProfile::LowLatency);
        device.cfg.latency_ns = latency_ns;
        let media = media_on(&device, Arc::new(Unready));
        let threads = media.spawn_threads().unwrap();
        assert_eq!(media.resend_links.ability(), ability, "{latency_ns}");
        assert_eq!(
            media.manager.lock().unwrap().resend_on("x"),
            ability == Ability::Asks
        );
        media.publish(&media.manager.lock().unwrap());
        assert!(media.rx.asking().is_none(), "no flow, nothing made");
        assert!(threads.stop(&media, THREADS_WAIT).await);
    }
}

/// A dstack source at 127.0.0.2, its resend port unanswered.
struct Source;

impl crate::subscribe::resolve::Resolver for Source {
    fn lookup(&self, _: &str, _: &str) -> Option<Advertised> {
        Some(Advertised {
            control: SocketAddrV4::new(OTHER_HOST, 4455),
            tx_channel_id: 1,
            nchan: 4,
            bits: 24,
            rate: 96_000,
            dbcp1: 0x1102,
            fpp_min: 4,
            fpp_max: 16,
            latency_ns: 2_000_000,
        })
    }

    fn resend_port(&self, _: &str, _: Ipv4Addr) -> Option<u16> {
        Some(31_849)
    }
}

/// dstack #524: the running device's tick reads its links: one without a
/// lease for a minute is a WARN naming the source and the reason, and the
/// ARC record's `dstack_resend`; both end with the lease.
#[test]
fn the_check_s_tick_warns_once_and_sets_the_arc_state() {
    use crate::resend::client::State;
    use crate::resend::standing::Standing;
    const S: u64 = 1_000_000_000;
    let dir = tempfile::tempdir().unwrap();
    let mut device = device_at(dir.path());
    device.cfg.timing = crate::device::TimingProfile::Normal;
    let media = media_on(&device, Arc::new(Unready));
    let mut m = media.manager.lock().unwrap();
    m.set(
        0,
        Some(Subscription {
            tx_channel: "TX 1".to_string(),
            tx_device: "program-sender".to_string(),
        }),
    );
    m.tick(0, &[0; MAX_FLOWS], &Source);
    media.publish(&m);
    let asking = media.rx.asking().expect("a linked flow");
    asking.set_state(0, Some(State::Silent));
    let mut standing = Standing::default();
    let txt = || crate::daemon::states_of(&media).txt();
    let mut look = |at: u64| {
        crate::test_log::undecided();
        crate::test_log::capture_at(tracing::Level::INFO, || {
            standing.watch(at, &m, &media.rx, &media.resend_missing)
        })
    };
    assert_eq!(look(S), "");
    assert_eq!(txt(), Vec::<String>::new());
    let log = look(61 * S);
    assert!(
        log.contains("WARN") && log.contains("program-sender") && log.contains("silent"),
        "{log}"
    );
    assert_eq!(txt(), ["dstack_resend=silent"]);
    assert_eq!(look(62 * S), "", "once");
    asking.set_lease(0, m.resend_target(0), 70 * S);
    let log = look(63 * S);
    assert!(log.contains("lease is back"), "{log}");
    assert_eq!(txt(), Vec::<String>::new());
}

/// dstack #524: the driver's own tick runs the check: what was told of a
/// flow that is gone ends, and the ARC state with it.
#[tokio::test]
async fn the_driver_s_tick_runs_the_link_check() {
    use crate::resend::standing::{AFTER_NS, Missing, Seen};
    let dir = tempfile::tempdir().unwrap();
    let media = media_on(&device_at(dir.path()), Arc::new(Unready));
    let (mut driver, _answers) = Driver::new(
        Arc::clone(&media),
        Client::new(media.ip),
        Arc::new(Changes::default()),
    );
    let silent = Seen::Without(Some(Missing::Silent));
    driver.resend.look(0, 1, silent, 0);
    driver.resend.look(0, 1, silent, AFTER_NS);
    media.resend_missing.set(driver.resend.worst());
    assert_eq!(media.resend_missing.now(), Some(Missing::Silent));
    driver.tick(&Source);
    assert_eq!(media.resend_missing.now(), None);
}
