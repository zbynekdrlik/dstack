//! The follower's re-anchors: absorbed within the bound, re-aligned past
//! it ([`super::Absorb`], [`super::Absorbing`]).

use std::sync::{Arc, Mutex};

use dsync_ptp::follower::model::ClockModel;

use super::*;

/// A locked model anchored at raw counter `m0` on PTP `ptp0`, rate 0,
/// with dsync's counts `epoch` and `reanchors`.
fn model(m0: i64, ptp0: i64, epoch: u32, reanchors: u32) -> ClockModel {
    ClockModel {
        anchored: true,
        locked: true,
        settled: true,
        m0,
        ptp0,
        epoch,
        reanchors,
        windows: 50,
        ..ClockModel::default()
    }
}

const M0: i64 = 1_000_000_000;
const P0: i64 = 5_000_000_000_000;

/// The step of a re-anchor: the new model's time at its anchor less the
/// old model's at that instant (its rate counted).
#[test]
fn a_re_anchor_s_step_is_measured_at_the_new_anchor() {
    let old = model(M0, P0, 0, 0);
    let new = model(2 * M0, P0 + M0 + 2_557, 1, 1);
    assert_eq!(re_anchor_step(&old, &new), Some(2_557));
    let fast = ClockModel {
        rate_ppm: 10.0,
        ..old
    };
    // 1 s at +10 ppm: the old model is 10 µs further at the new anchor.
    assert_eq!(re_anchor_step(&fast, &new), Some(2_557 - 10_000));
    let unanchored = ClockModel {
        anchored: false,
        ..old
    };
    assert_eq!(re_anchor_step(&unanchored, &new), None);
    assert_eq!(re_anchor_step(&old, &ClockModel::default()), None);
}

/// iemmixer (4.11.2026, v0.6.29 live, source internal, the grandmaster's
/// box rebooted): "new time base: re-anchored by +2557ns (epoch 1)", then
/// "-5710ns (epoch 2)", each a pump re-bootstrap and every TX flow started
/// again, for steps under one sample. Such a re-anchor is absorbed (no
/// re-align); a step past [`HANDOVER_NS`], or one with no anchored model
/// before it, is a re-align.
#[test]
fn a_small_re_anchor_is_absorbed_and_a_big_one_re_aligns() {
    let mut a = Absorb::default();
    assert_eq!(a.feed(model(M0, P0, 0, 0)), (0, 0), "the first model");
    assert_eq!(a.feed(model(M0, P0, 0, 0)), (0, 0), "unchanged");
    // A rate word moves the anchor, not the counts: nothing.
    assert_eq!(a.feed(model(M0 + 5, P0 + 5, 0, 0)), (0, 0));
    // +2557 ns, a new time base: absorbed.
    assert_eq!(a.feed(model(2 * M0, P0 + M0 + 2_557, 1, 1)), (0, 1));
    // -5710 ns, another: absorbed.
    let base = P0 + 2 * M0 + 2_557 - 5_710;
    assert_eq!(a.feed(model(3 * M0, base, 2, 2)), (0, 2));
    // At the bound either way: absorbed; one past it: a re-align.
    let base = base + M0 + HANDOVER_NS;
    assert_eq!(a.feed(model(4 * M0, base, 2, 3)), (0, 3));
    let base = base + M0 - HANDOVER_NS;
    assert_eq!(a.feed(model(5 * M0, base, 2, 4)), (0, 4));
    let base = base + M0 + HANDOVER_NS + 1;
    assert_eq!(a.feed(model(6 * M0, base, 2, 5)), (1, 4));
    let base = base + M0 - HANDOVER_NS - 1;
    assert_eq!(
        a.feed(model(7 * M0, base, 3, 5)),
        (2, 4),
        "the epoch alone changed"
    );
    // A re-anchor after a model with no anchor: a re-align.
    let mut a = Absorb::default();
    a.feed(ClockModel::default());
    assert_eq!(a.feed(model(M0, P0, 0, 1)), (1, 0));
}

/// A model source the test drives.
struct FakeModel(Mutex<(ClockModel, bool)>);

impl Model for Arc<FakeModel> {
    fn model(&self) -> ClockModel {
        self.0.lock().unwrap().0
    }
    fn alive(&self) -> bool {
        self.0.lock().unwrap().1
    }
    fn now_ns(&self) -> Option<i64> {
        let m = self.model();
        m.ptp_at(m.m0)
    }
}

/// The follower as the linked clock reads it: its view's epoch counts only
/// the re-aligns, its counts name the absorbed ones, and a linked clock on
/// it keeps its epoch over a small re-anchor and moves it on a big one.
#[test]
fn a_linked_clock_on_the_follower_keeps_its_epoch_over_a_small_re_anchor() {
    let src = Arc::new(FakeModel(Mutex::new((model(M0, P0, 0, 0), true))));
    let f = Absorbing::new(Arc::clone(&src));
    assert_eq!(
        f.view(),
        View {
            alive: true,
            locked: true,
            settled: true,
            anchored: true,
            holdover: false,
            epoch: 0
        }
    );
    assert_eq!(f.now_ns(), Some(P0));
    let service = Arc::new(MonoClock::new());
    let linked = Linked::new(Some(Box::new(f)), service, None);
    assert_eq!(linked.tick(), Source::Internal);
    let e = linked.epoch();
    src.0.lock().unwrap().0 = model(2 * M0, P0 + M0 + 2_557, 1, 1);
    assert_eq!(linked.epoch(), e, "+2557 ns: no re-align");
    assert_eq!(linked.tick(), Source::Internal);
    assert_eq!(linked.epoch(), e);
    let c = linked.follower_counts().unwrap();
    assert_eq!(
        (c.counts.polls, c.counts.re_anchors, c.absorbed),
        (50, 1, 1)
    );
    // A 1 ms step: a re-align.
    src.0.lock().unwrap().0 = model(3 * M0, P0 + 2 * M0 + 2_557 + 1_000_000, 1, 2);
    assert_ne!(linked.epoch(), e);
    let c = linked.follower_counts().unwrap();
    assert_eq!((c.counts.re_anchors, c.absorbed), (2, 1));
    // Holdover, and a dead thread: as dsync says.
    {
        let mut g = src.0.lock().unwrap();
        g.0.locked = false;
        g.0.settled = false;
        g.0.holdover = true;
        g.1 = false;
    }
    let v = Absorbing::new(Arc::clone(&src)).view();
    assert_eq!(
        (v.alive, v.locked, v.settled, v.anchored),
        (false, false, false, true),
        "{v:?}"
    );
    let c = Absorbing::new(Arc::clone(&src)).counts();
    assert!(c.counts.in_holdover);
    assert_eq!(c.counts.holdovers, 0);
}

/// A reader that finds the tracker busy (another thread feeding it) reads
/// the counts last published, and never waits.
#[test]
fn a_busy_tracker_is_read_from_its_last_counts() {
    let src = Arc::new(FakeModel(Mutex::new((model(M0, P0, 0, 0), true))));
    let f = Absorbing::new(Arc::clone(&src));
    assert_eq!(f.view().epoch, 0);
    src.0.lock().unwrap().0 = model(2 * M0, P0 + M0 + 1_000_000, 1, 1);
    {
        let _held = f.absorb.lock().unwrap();
        assert_eq!(f.view().epoch, 0, "busy: the last counts");
    }
    assert_eq!(f.view().epoch, 1);
}

/// A lock poisoned by a panic elsewhere is still fed: the epoch never
/// freezes.
#[test]
fn a_poisoned_tracker_is_still_fed() {
    let src = Arc::new(FakeModel(Mutex::new((model(M0, P0, 0, 0), true))));
    let f = Absorbing::new(Arc::clone(&src));
    assert_eq!(f.view().epoch, 0);
    std::thread::scope(|s| {
        let _ = s
            .spawn(|| {
                let _g = f.absorb.lock().unwrap();
                panic!("poison the tracker");
            })
            .join();
    });
    assert!(f.absorb.is_poisoned());
    src.0.lock().unwrap().0 = model(2 * M0, P0 + M0 + 1_000_000, 1, 1);
    assert_eq!(f.view().epoch, 1);
}

/// dstack #1 (iemmixer 5.11.2026): after a grandmaster change the follower
/// relocked at -39.8 µs and took 6 min 41 s to take over again, and the
/// status could not say why. Its counts carry what the selector decides
/// on: dsync's lock, settled, last error and recent |e| p90, and the phase
/// still being retired after a grandmaster change (dsync#158).
#[test]
fn the_follower_counts_carry_its_lock_settled_and_errors() {
    let unsettled = ClockModel {
        settled: false,
        offset_ns: Some(-39_806),
        recent_abs_e_ns: Some(41_250),
        pull_ns: 87_500,
        rate_ppm: -12.3456,
        ..model(M0, P0, 0, 0)
    };
    let src = Arc::new(FakeModel(Mutex::new((unsettled, true))));
    let c = Absorbing::new(Arc::clone(&src)).counts();
    assert_eq!(
        (
            c.locked,
            c.settled,
            c.offset_ns,
            c.recent_abs_e_ns,
            c.pull_ns
        ),
        (true, false, Some(-39_806), Some(41_250), 87_500)
    );
    // dstack #429: its rate in ppb; the wait's offset is the selector's.
    assert_eq!((c.freq_ppb, c.offset_from_service_ns), (-12_346, None));
    let fresh = ClockModel {
        locked: false,
        settled: false,
        offset_ns: None,
        recent_abs_e_ns: None,
        ..model(M0, P0, 0, 0)
    };
    *src.0.lock().unwrap() = (fresh, true);
    let c = Absorbing::new(src).counts();
    assert_eq!(
        (
            c.locked,
            c.settled,
            c.offset_ns,
            c.recent_abs_e_ns,
            c.pull_ns
        ),
        (false, false, None, None, 0)
    );
}

/// dstack #1: the tracker keeps the step of each re-align it measured, with
/// the re-align it began; an absorbed re-anchor leaves it, a re-align with
/// no step measured (no anchored model before) clears it.
#[test]
fn a_re_align_keeps_its_measured_step() {
    let mut a = Absorb::default();
    a.feed(model(M0, P0, 0, 0));
    assert_eq!(a.step(), None);
    a.feed(model(2 * M0, P0 + M0 + 1_000_000, 0, 1));
    assert_eq!(a.step(), Some((1, 1_000_000)));
    a.feed(model(3 * M0, P0 + 2 * M0 + 1_000_000 + 2_557, 0, 2));
    assert_eq!(a.step(), Some((1, 1_000_000)), "absorbed: kept");
    a.feed(ClockModel::default());
    assert_eq!(a.step(), None, "no anchor: a re-align with no step");
}

/// The follower's step reaches the linked clock: a re-align of its time by
/// 1 ms reports that step with the linked clock's new epoch.
#[test]
fn a_linked_clock_on_the_follower_reports_its_re_align_s_step() {
    let src = Arc::new(FakeModel(Mutex::new((model(M0, P0, 0, 0), true))));
    let linked = Linked::new(
        Some(Box::new(Absorbing::new(Arc::clone(&src)))),
        Arc::new(MonoClock::new()),
        None,
    );
    assert_eq!(linked.tick(), Source::Internal);
    assert_eq!(linked.last_re_anchor(), None);
    src.0.lock().unwrap().0 = model(2 * M0, P0 + M0 + 1_000_000, 1, 1);
    let epoch = linked.epoch();
    assert_eq!(
        linked.last_re_anchor(),
        Some(ReAnchor {
            epoch,
            step_ns: 1_000_000
        })
    );
    // An absorbed re-anchor keeps the epoch and the step.
    src.0.lock().unwrap().0 = model(3 * M0, P0 + 2 * M0 + 1_000_000 - 5_710, 1, 2);
    assert_eq!(linked.epoch(), epoch);
    assert_eq!(linked.last_re_anchor().map(|r| r.step_ns), Some(1_000_000));
}

/// A re-align with no step measured publishes none: the linked clock then
/// reports no step for its epoch (the media threads start again).
#[test]
fn a_re_align_with_no_measured_step_publishes_none() {
    let src = Arc::new(FakeModel(Mutex::new((model(M0, P0, 0, 0), true))));
    let f = Absorbing::new(Arc::clone(&src));
    f.view();
    src.0.lock().unwrap().0 = model(2 * M0, P0 + M0 + 1_000_000, 1, 1);
    f.view();
    assert_eq!(f.last_re_anchor(), Some((1, 1_000_000)));
    src.0.lock().unwrap().0 = ClockModel {
        anchored: false,
        ..model(3 * M0, P0, 1, 2)
    };
    f.view();
    src.0.lock().unwrap().0 = model(4 * M0, P0 + 3 * M0, 1, 3);
    assert_eq!(f.view().epoch, 3);
    assert_eq!(f.last_re_anchor(), None);
}

/// dstack #429: dsync's rate in whole ppb, rounded to the nearest, either
/// sign, saturated past `i32` (and NaN 0).
#[test]
fn the_rate_reads_as_rounded_ppb() {
    assert_eq!(ppb_of(0.0), 0);
    assert_eq!(ppb_of(12.3456), 12_346);
    assert_eq!(ppb_of(12.3454), 12_345);
    assert_eq!(ppb_of(-12.3456), -12_346);
    assert_eq!(ppb_of(0.0004), 0);
    assert_eq!(ppb_of(0.0006), 1);
    assert_eq!(ppb_of(-0.0006), -1);
    assert_eq!(ppb_of(500.0), 500_000);
    assert_eq!(ppb_of(3_000_000.0), i32::MAX);
    assert_eq!(ppb_of(-3_000_000.0), i32::MIN);
    assert_eq!(ppb_of(f64::NAN), 0);
}

/// dstack #498: the arrival-latency steps dsync's follower counts
/// (`ClockModel::latency_steps`, dsync#220) reach the linked clock's
/// follower counts, which the status's `clock.follower.latency_steps`
/// shows, and follow the model as it counts more.
#[test]
fn the_follower_s_latency_steps_come_from_its_model() {
    let src = Arc::new(FakeModel(Mutex::new((
        ClockModel {
            latency_steps: 3,
            ..model(M0, P0, 0, 0)
        },
        true,
    ))));
    let f = Absorbing::new(Arc::clone(&src));
    assert_eq!(f.counts().latency_steps, 3);
    let service = Arc::new(MonoClock::new());
    let linked = Linked::new(Some(Box::new(f)), service, None);
    assert_eq!(linked.tick(), Source::Internal);
    assert_eq!(linked.follower_counts().unwrap().latency_steps, 3);
    src.0.lock().unwrap().0.latency_steps = 4;
    assert_eq!(linked.follower_counts().unwrap().latency_steps, 4);
}

/// dstack #666 (iemmixer, 23.12.2026, v0.6.322 and v0.6.326): a card just
/// powered on took over as the grandmaster with a time base of its own. The
/// follower lost its lock with PTP running on (no holdover), had the new
/// base 1.6 to 1.9 s later and its lock 2 s after that. The selector went to
/// the service between the first two, and the media clock had the new base
/// only on the service's third poll, 5.4 and 7.1 s after the follower. The
/// follower stays in use, and the media clock moves by its step at once.
#[test]
fn a_grandmaster_with_another_time_base_never_leaves_the_follower() {
    /// Past both steps back, so the new base's time is not negative.
    const P0: i64 = 500_000_000_000_000;
    // The two records' steps back. (The follower's log names the change of
    // its offset, "re-anchored by +...ns": its time goes the other way.)
    for step in [-79_332_409_899_960, -25_474_827_247_712] {
        let src = Arc::new(FakeModel(Mutex::new((model(M0, P0, 0, 0), true))));
        let service = Arc::new(MonoClock::new());
        service.set_k(P0);
        let linked = Linked::new(
            Some(Box::new(Absorbing::new(Arc::clone(&src)))),
            Arc::clone(&service),
            None,
        );
        // The start waits to agree with the service, then re-aligns.
        while linked.tick() != Source::Internal {}
        let before = linked.epoch();

        // "lock gate: Disengaged": it runs on in the old base.
        let unlocked = |m: ClockModel| ClockModel {
            locked: false,
            settled: false,
            holdover: false,
            ..m
        };
        src.0.lock().unwrap().0 = unlocked(model(M0, P0, 0, 0));
        assert_eq!(linked.tick(), Source::Internal, "unlocked, PTP runs on");
        assert_eq!(linked.epoch(), before);

        // "new time base", not locked yet.
        let new = P0 + 2 * M0 + step;
        src.0.lock().unwrap().0 = unlocked(model(3 * M0, new, 1, 1));
        assert_eq!(linked.now_ns(), Some(u64::try_from(new).unwrap()));
        assert_ne!(linked.epoch(), before, "the media threads re-anchor");
        assert_eq!(
            linked.last_re_anchor(),
            Some(ReAnchor {
                epoch: linked.epoch(),
                step_ns: step
            }),
            "by a known step"
        );
        assert_eq!(linked.tick(), Source::Internal);

        // "lock gate: Locked": nothing more moves.
        let moved = linked.epoch();
        src.0.lock().unwrap().0 = model(3 * M0, new, 1, 1);
        assert_eq!(linked.tick(), Source::Internal);
        assert_eq!(linked.epoch(), moved);
    }
}

/// A device on its follower at round 0 beside a ready service, and the
/// follower's model.
fn on_its_follower() -> (Arc<FakeModel>, Arc<MonoClock>, Linked) {
    let src = Arc::new(FakeModel(Mutex::new((model(M0, P0, 0, 0), true))));
    let service = Arc::new(MonoClock::new());
    let linked = Linked::new(
        Some(Box::new(Absorbing::new(Arc::clone(&src)))),
        Arc::clone(&service),
        None,
    );
    assert_eq!(linked.tick_at(0), Source::Internal);
    service.set_k(P0);
    (src, service, linked)
}

const S: i64 = 1_000_000_000;

fn unlocked() -> ClockModel {
    ClockModel {
        locked: false,
        settled: false,
        ..model(M0, P0, 0, 0)
    }
}

/// dstack #666 (dasio, 23.12.2026): a follower that lost its lock and does
/// not get it back keeps the device for 60 s from its last lock, not for
/// good, while the service is ready; a lock in between starts the time
/// again.
#[test]
fn a_follower_that_does_not_lock_again_gives_way_to_the_service_after_60_s() {
    let (src, _service, linked) = on_its_follower();
    src.0.lock().unwrap().0 = unlocked();
    assert_eq!(linked.tick_at(60 * S - 1), Source::Internal);
    // Locked for one round: the time starts again.
    src.0.lock().unwrap().0 = model(M0, P0, 0, 0);
    assert_eq!(linked.tick_at(60 * S), Source::Internal);
    src.0.lock().unwrap().0 = unlocked();
    assert_eq!(linked.tick_at(120 * S - 1), Source::Internal);
    assert_eq!(linked.tick_at(120 * S), Source::Service);
}

/// dstack #666: the 60 s run only while the service has a lock. PTP out for
/// both, then the service back first: the follower has 60 s from there.
#[test]
fn the_60_s_start_again_when_the_service_gets_its_lock_back() {
    let (src, service, linked) = on_its_follower();
    src.0.lock().unwrap().0 = unlocked();
    service.set_holdover(true);
    assert_eq!(linked.tick_at(100 * S), Source::Internal);
    service.set_holdover(false);
    assert_eq!(linked.tick_at(101 * S), Source::Internal);
    assert_eq!(linked.tick_at(160 * S - 1), Source::Internal);
    assert_eq!(linked.tick_at(160 * S), Source::Service);
}

/// dstack #666: a follower that alone hears no PTP (its own holdover) gives
/// way too.
#[test]
fn a_follower_alone_in_holdover_gives_way_to_the_service_after_60_s() {
    let (src, _service, linked) = on_its_follower();
    src.0.lock().unwrap().0 = ClockModel {
        holdover: true,
        ..unlocked()
    };
    assert_eq!(linked.tick_at(60 * S - 1), Source::Internal);
    assert_eq!(linked.tick_at(60 * S), Source::Service);
}

/// dstack #666: with no service at all it keeps the device for good.
#[test]
fn an_unlocked_follower_stays_past_60_s_without_a_service() {
    let src = Arc::new(FakeModel(Mutex::new((model(M0, P0, 0, 0), true))));
    let f = Absorbing::new(Arc::clone(&src));
    let linked = Linked::new(Some(Box::new(f)), Arc::new(MonoClock::new()), None);
    assert_eq!(linked.tick_at(0), Source::Internal);
    src.0.lock().unwrap().0 = unlocked();
    assert_eq!(linked.tick_at(500 * S), Source::Internal);
}
