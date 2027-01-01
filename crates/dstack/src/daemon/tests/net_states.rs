// SPDX-License-Identifier: MIT OR Apache-2.0

//! dstack #609 (and #612's mDNS state, #524's resend state): the serving
//! daemon puts the leg filter verdict, where its mDNS runs and why a resend
//! link has no lease on its ARC record while each is worth an alarm, announcing again once per change of the record's TXT and
//! never otherwise.

use super::*;

use std::sync::atomic::{AtomicBool, Ordering};

use crate::announce::{ARC_SERVICE, LEG_FILTER_KEY, MDNS_KEY, RESEND_KEY, UNHEARD_KEY};
use crate::host::leg_filter::Verdict;

/// The announced ARC record's entry for `key`, if any.
fn announced(published: &Mutex<Vec<ServiceRecord>>, key: &str) -> Option<String> {
    let recs = published.lock().unwrap();
    let arc = recs.iter().find(|r| r.service == ARC_SERVICE)?;
    arc.txt
        .iter()
        .find(|t| t.starts_with(&format!("{key}=")))
        .cloned()
}

/// How many times the ARC record was registered.
fn arc_registrations(log: &Log) -> usize {
    log.calls()
        .iter()
        .filter(|c| c.starts_with("+test-device._netaudio-arc."))
        .count()
}

async fn until(what: &str, f: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + BOUND;
    while !f() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{what} never happened"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn the_leg_filter_and_mdns_states_are_announced_once_per_change_of_the_record() {
    let dir = tempfile::tempdir().unwrap();
    let shared = device_in(dir.path());
    let log = Log::new(usize::MAX);
    let mut announcer = Announcer::new(log.clone());
    let published = announcer.published();
    let lo = loopback().await;
    let media = media_of(&shared);
    let states = Arc::clone(&media);
    let watch = log.clone();
    let seen = Arc::clone(&published);
    let control = async move {
        let quiet = || async { tokio::time::sleep(TICK * 4).await };
        let keys = || (announced(&seen, LEG_FILTER_KEY), announced(&seen, MDNS_KEY));
        // At start: not started on a hub, not checked: no key, one ARC
        // registration.
        until("the first announcement", || arc_registrations(&watch) == 1).await;
        quiet().await;
        assert_eq!(keys(), (None, None));
        assert_eq!(
            arc_registrations(&watch),
            1,
            "nothing while nothing changed"
        );
        // Linked to the PC's hub: still no key, nothing announced.
        let up = Arc::new(AtomicBool::new(true));
        states.mdns_via.set_hub(Arc::clone(&up));
        quiet().await;
        assert_eq!(arc_registrations(&watch), 1, "the hub adds no key");
        // The hub's link down: no key (a record kept for the reconnect
        // would go out only once the link is back), nothing announced.
        up.store(false, Ordering::Relaxed);
        quiet().await;
        assert_eq!(keys(), (None, None));
        assert_eq!(arc_registrations(&watch), 1, "a down link adds no key");
        // Its own daemon: the key comes, in one announcement.
        states.mdns_via.set_process();
        until("process announced", || keys().1.is_some()).await;
        assert_eq!(keys().1.as_deref(), Some("dstack_mdns=process"));
        quiet().await;
        assert_eq!(arc_registrations(&watch), 2, "once per change");
        // Back on the hub: the key goes, in one announcement.
        states.mdns_via.set_hub(Arc::new(AtomicBool::new(true)));
        until("the mDNS key withdrawn", || keys().1.is_none()).await;
        quiet().await;
        assert_eq!(arc_registrations(&watch), 3, "once per change");
        // A checked leg, filtered: no key, nothing announced.
        states.leg_filter.set_checked(true);
        states.leg_filter.set(Verdict::Filtered);
        quiet().await;
        assert_eq!(keys(), (None, None));
        assert_eq!(arc_registrations(&watch), 3, "a filtered leg adds no key");
        // Open: the key comes.
        states.leg_filter.set(Verdict::Open);
        until("open announced", || keys().0.is_some()).await;
        assert_eq!(keys().0.as_deref(), Some("dstack_leg_filter=open"));
        quiet().await;
        assert_eq!(arc_registrations(&watch), 4, "once per change");
        // Unknown: the value changes.
        states.leg_filter.set(Verdict::Unknown);
        until("unknown announced", || {
            keys().0.as_deref() == Some("dstack_leg_filter=unknown")
        })
        .await;
        quiet().await;
        assert_eq!(arc_registrations(&watch), 5, "once per change");
        // Filtered again: the key goes.
        states.leg_filter.set(Verdict::Filtered);
        until("the leg key withdrawn", || keys().0.is_none()).await;
        quiet().await;
        assert_eq!(arc_registrations(&watch), 6, "once per change");
        Err(io::Error::other("the test's end"))
    };
    let served = tokio::time::timeout(
        BOUND * 4,
        serve(
            lo.sockets,
            shared,
            &mut announcer,
            net(),
            lo.multicast,
            Arc::clone(&media),
            control,
            std::future::pending(),
        ),
    )
    .await
    .expect("within the bound");
    assert!(matches!(served, Err(ServeError::Control(_))), "{served:?}");
    // The 19 records once, then the ARC record five times more: nothing
    // else was registered again, nothing withdrawn.
    let calls = log.calls();
    assert_eq!(calls.len(), 19 + 5, "{calls:?}");
    assert!(calls.iter().all(|c| !c.starts_with('-')), "{calls:?}");
}

/// dstack #524: a resend link without a lease is announced once, its new
/// reason once, and its end once.
#[tokio::test]
async fn a_resend_link_without_a_lease_is_announced_once_per_change() {
    use crate::resend::standing::{Missing, Shown};
    let dir = tempfile::tempdir().unwrap();
    let shared = device_in(dir.path());
    let log = Log::new(usize::MAX);
    let mut announcer = Announcer::new(log.clone());
    let published = announcer.published();
    let lo = loopback().await;
    // No flow, so the driver's own check changes nothing and the test's
    // value stands.
    let media = media_of(&shared);
    let watch = log.clone();
    let states = Arc::clone(&media);
    let control = async move {
        until("the first announcement", || arc_registrations(&watch) == 1).await;
        tokio::time::sleep(TICK * 4).await;
        assert_eq!(announced(&published, RESEND_KEY), None);
        assert_eq!(
            arc_registrations(&watch),
            1,
            "nothing while nothing changed"
        );
        for (missing, n) in [
            (Some(Missing::Silent), 2),
            (Some(Missing::NoFlow), 3),
            (None, 4),
        ] {
            Shown::set(&states.resend_missing, missing);
            let want = missing.map(|m| format!("dstack_resend={}", m.word()));
            until("the state announced", || {
                announced(&published, RESEND_KEY) == want
            })
            .await;
            tokio::time::sleep(TICK * 4).await;
            assert_eq!(arc_registrations(&watch), n, "once per change");
        }
        // A receiver that is not heard (dstack #744) the same way.
        for (dest, n) in [(Some("192.0.2.10:14593"), 5), (None, 6)] {
            states.tx.unheard.set(dest.map(|d| d.parse().unwrap()));
            until("the state announced", || {
                announced(&published, UNHEARD_KEY) == dest.map(|d| format!("dstack_unheard={d}"))
            })
            .await;
            tokio::time::sleep(TICK * 4).await;
            assert_eq!(arc_registrations(&watch), n, "once per change");
        }
        Err(io::Error::other("the test's end"))
    };
    let served = tokio::time::timeout(
        BOUND * 4,
        serve(
            lo.sockets,
            shared,
            &mut announcer,
            net(),
            lo.multicast,
            Arc::clone(&media),
            control,
            std::future::pending(),
        ),
    )
    .await
    .expect("within the bound");
    assert!(matches!(served, Err(ServeError::Control(_))), "{served:?}");
}

/// A rename announces the records again with the states as they are: the
/// ARC record keeps its key, and is not registered again for it.
#[tokio::test]
async fn a_rename_keeps_the_states_on_the_arc_record() {
    let dir = tempfile::tempdir().unwrap();
    let shared = device_in(dir.path());
    let log = Log::new(usize::MAX);
    let mut announcer = Announcer::new(log.clone());
    let published = announcer.published();
    let Loopback {
        sockets,
        arc: arc_at,
        multicast,
        ..
    } = loopback().await;
    let media = media_of(&shared);
    let states = Arc::clone(&media);
    let watch = log.clone();
    let seen = Arc::clone(&published);
    let control = async move {
        until("the first announcement", || arc_registrations(&watch) == 1).await;
        states.leg_filter.set_checked(true);
        states.leg_filter.set(Verdict::Open);
        until("open announced", || {
            announced(&seen, LEG_FILTER_KEY).is_some()
        })
        .await;
        let reply = ask(&peer_socket().await, arc_at, &tx_rename(3, b"Mix 3")).await;
        let (h, _) = Header::parse(&reply).unwrap();
        assert_eq!((h.seq, h.op2), (9, STATUS_OK));
        until("the rename announced", || {
            watch.calls().contains(&chan("Mix 3"))
        })
        .await;
        tokio::time::sleep(TICK * 4).await;
        assert_eq!(
            announced(&seen, LEG_FILTER_KEY).as_deref(),
            Some("dstack_leg_filter=open")
        );
        assert_eq!(
            arc_registrations(&watch),
            2,
            "the key once, the rename no ARC record again"
        );
        Err(io::Error::other("the test's end"))
    };
    let served = tokio::time::timeout(
        BOUND * 2,
        serve(
            sockets,
            shared,
            &mut announcer,
            net(),
            multicast,
            Arc::clone(&media),
            control,
            std::future::pending(),
        ),
    )
    .await
    .expect("within the bound");
    assert!(matches!(served, Err(ServeError::Control(_))), "{served:?}");
}
