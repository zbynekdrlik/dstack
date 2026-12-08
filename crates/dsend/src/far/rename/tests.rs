// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

use dstack_far::rename::{ASK_EVERY_NS, ASK_TIMEOUT_NS};

const S: i64 = 1_000_000_000;

fn plan_req(id: u32, name: &str) -> Request {
    Request::Plan {
        id,
        name: name.into(),
    }
}

fn rename_req(id: u32, name: &str, reroute: bool) -> Request {
    Request::Rename {
        id,
        name: name.into(),
        reroute,
    }
}

fn planned(id: u32, receivers: &[&str], reason: Option<&str>) -> PlanResult {
    PlanResult {
        id,
        ok: true,
        name: "nb-bridge".into(),
        receivers: receivers.iter().map(|r| r.to_string()).collect(),
        reason: reason.map(str::to_string),
    }
}

fn renamed(id: u32, name: &str, rerouted: &[&str]) -> RenameResult {
    RenameResult {
        id,
        ok: true,
        name: name.into(),
        rerouted: rerouted.iter().map(|r| r.to_string()).collect(),
        reason: None,
    }
}

/// dstack #543: dtray's request sits beside the status, as its pick.
#[test]
fn the_rename_file_sits_beside_the_state_file() {
    assert_eq!(
        rename_path(Path::new("/s/dstack/dsend/nb-dsend.toml")),
        PathBuf::from("/s/dstack/dsend/nb-dsend.far.rename")
    );
}

#[test]
fn a_request_is_a_plan_or_a_rename_with_or_without_reroute() {
    assert_eq!(request_of("plan 7 choir\r\n"), Ok(plan_req(7, "choir")));
    assert_eq!(
        request_of("rename 7 choir"),
        Ok(rename_req(7, "choir", false))
    );
    assert_eq!(
        request_of("rename 4294967295 choir reroute"),
        Ok(rename_req(u32::MAX, "choir", true))
    );
    for bad in [
        "",
        "plan",
        "plan 7",
        "plan x choir",
        "plan 7 a b",
        "rename 7",
        "rename -1 choir",
        "rename 4294967296 choir",
        "rename 7 choir now",
        "rename 7 choir reroute more",
        "output 7 choir",
    ] {
        assert!(request_of(bad).is_err(), "{bad:?}");
    }
    assert!(
        request_of("plan x choir")
            .unwrap_err()
            .contains("plan x choir")
    );
}

#[test]
fn a_name_that_is_no_dante_device_name_is_refused_before_a_send() {
    assert_eq!(name_refusal("choir-2"), None);
    assert_eq!(name_refusal(&"a".repeat(31)), None);
    for bad in ["-a", "a-", "a_b", "ž", &"a".repeat(32)] {
        assert_eq!(name_refusal(bad), Some(NOT_A_NAME), "{bad:?}");
    }
}

/// The two steps: a plan is sent until its answer, shown planned with the
/// host's receivers; the rename with re-route is sent until its answer,
/// shown renamed with those re-routed.
#[test]
fn a_plan_then_a_rename_are_each_sent_until_their_answer() {
    let mut r = Renamer::default();
    assert_eq!(
        r.follow(0, None, None),
        Follow::Nothing,
        "nothing in flight"
    );
    assert_eq!(
        r.take("plan 7 choir", 10 * S),
        Took::Asked {
            req: plan_req(7, "choir"),
            replaced: None
        }
    );
    assert_eq!(
        r.plan().map(|p| (&p.state, p.reroute)),
        Some((&StepState::Sending, false))
    );
    assert_eq!(
        r.follow(10 * S, None, None),
        Follow::Send {
            req: plan_req(7, "choir"),
            first: true
        }
    );
    assert_eq!(
        r.follow(10 * S + ASK_EVERY_NS - 1, None, None),
        Follow::Nothing
    );
    // A rename's answer of the same id is not the plan's; each 1 s wake
    // sends again.
    let old_rename = renamed(7, "x", &[]);
    assert_eq!(
        r.follow(11 * S, Some(&planned(6, &[], None)), Some(&old_rename)),
        Follow::Send {
            req: plan_req(7, "choir"),
            first: false
        }
    );
    let p = planned(7, &["rx-1"], None);
    assert_eq!(r.follow(12 * S, Some(&p), None), Follow::Planned(p.clone()));
    assert_eq!(
        r.plan().unwrap().plan_json(),
        serde_json::json!({"id": 7, "asked": "choir", "state": "planned", "name": "nb-bridge", "receivers": ["rx-1"], "reason": null})
    );
    assert_eq!(r.follow(13 * S, Some(&p), None), Follow::Nothing, "done");

    // The rename of that plan, with re-route.
    assert_eq!(
        r.take("rename 7 choir reroute", 20 * S),
        Took::Asked {
            req: rename_req(7, "choir", true),
            replaced: None
        }
    );
    assert!(matches!(
        r.follow(20 * S, Some(&p), None),
        Follow::Send { first: true, .. }
    ));
    let done = renamed(7, "choir", &["rx-1"]);
    assert_eq!(
        r.follow(21 * S, Some(&p), Some(&done)),
        Follow::Renamed(done.clone())
    );
    assert_eq!(
        r.rename().unwrap().rename_json(),
        serde_json::json!({"id": 7, "asked": "choir", "reroute": true, "state": "renamed", "name": "choir", "rerouted": ["rx-1"], "reason": null})
    );
    // The plan stays shown beside it.
    assert!(matches!(
        r.plan().unwrap().state,
        StepState::Answered { ok: true, .. }
    ));
}

/// With the host down the plan is still ok (only a rename can be offered):
/// the status shows planned, no receivers, the reason.
#[test]
fn a_plan_with_the_host_down_shows_why() {
    let mut r = Renamer::default();
    r.take("plan 7 choir", 0);
    r.follow(0, None, None);
    let down = planned(7, &[], Some("the host is unreachable: gone"));
    r.follow(S, Some(&down), None);
    assert_eq!(
        r.plan().unwrap().plan_json(),
        serde_json::json!({"id": 7, "asked": "choir", "state": "planned", "name": "nb-bridge", "receivers": [], "reason": "the host is unreachable: gone"})
    );
}

#[test]
fn a_step_with_no_answer_is_given_up_and_shown_so() {
    let mut r = Renamer::default();
    r.take("rename 7 choir", 0);
    for k in 0..20 {
        assert!(
            matches!(r.follow(k * S, None, None), Follow::Send { .. }),
            "{k}"
        );
    }
    assert_eq!(
        r.follow(ASK_TIMEOUT_NS, None, None),
        Follow::GaveUp {
            req: rename_req(7, "choir", false),
            sends: 20
        }
    );
    assert_eq!(
        r.rename().unwrap().rename_json(),
        serde_json::json!({"id": 7, "asked": "choir", "reroute": false, "state": "no answer", "name": null, "rerouted": [], "reason": NO_ANSWER})
    );
    assert_eq!(r.follow(ASK_TIMEOUT_NS + S, None, None), Follow::Nothing);
}

#[test]
fn a_newer_request_replaces_the_one_in_flight() {
    let mut r = Renamer::default();
    r.take("plan 7 choir", 0);
    r.follow(0, None, None);
    assert_eq!(
        r.take("plan 8 band", S),
        Took::Asked {
            req: plan_req(8, "band"),
            replaced: Some(plan_req(7, "choir"))
        }
    );
    // The old one's answer is not the new one's.
    assert_eq!(
        r.follow(S, Some(&planned(7, &[], None)), None),
        Follow::Send {
            req: plan_req(8, "band"),
            first: true
        }
    );
}

#[test]
fn a_bad_name_is_refused_here_and_never_sent() {
    let mut r = Renamer::default();
    r.take("plan 7 choir", 0);
    assert_eq!(
        r.take("rename 8 -bad reroute", S),
        Took::Refused {
            req: rename_req(8, "-bad", true),
            why: NOT_A_NAME.into(),
            replaced: Some(plan_req(7, "choir"))
        }
    );
    assert_eq!(
        r.rename().unwrap().rename_json(),
        serde_json::json!({"id": 8, "asked": "-bad", "reroute": true, "state": "refused", "name": null, "rerouted": [], "reason": NOT_A_NAME})
    );
    assert_eq!(r.follow(2 * S, None, None), Follow::Nothing);
}

#[test]
fn words_that_are_no_request_change_nothing() {
    let mut r = Renamer::default();
    r.take("plan 7 choir", 0);
    for bad in ["rename x choir", "output 1 x", "", "plan 7 a b"] {
        assert!(matches!(r.take(bad, S), Took::NoRequest(_)), "{bad:?}");
    }
    // The plan is still in flight.
    assert!(matches!(
        r.follow(S, None, None),
        Follow::Send {
            req: Request::Plan { id: 7, .. },
            ..
        }
    ));
}

/// The bridge's refusal is shown with its reason, or a reason when it gave
/// none; the device's name now is shown.
#[test]
fn a_refusal_shows_its_reason() {
    let mut r = Renamer::default();
    r.take("rename 9 band", 0);
    r.follow(0, None, None);
    let refused = RenameResult {
        id: 9,
        ok: false,
        name: "nb-bridge".into(),
        rerouted: Vec::new(),
        reason: None,
    };
    r.follow(S, None, Some(&refused));
    assert_eq!(
        r.rename().unwrap().rename_json(),
        serde_json::json!({"id": 9, "asked": "band", "reroute": false, "state": "refused", "name": "nb-bridge", "rerouted": [], "reason": REFUSED})
    );
    let shown = StepShown {
        id: 1,
        asked: "a".into(),
        reroute: false,
        state: StepState::Sending,
    };
    assert_eq!(
        shown.plan_json(),
        serde_json::json!({"id": 1, "asked": "a", "state": "sending", "name": null, "receivers": [], "reason": null})
    );
}

/// dstack #543 review: busy and too soon pass at the bridge; dsend asks
/// again (within the 20 s) and shows the real answer once it comes.
#[test]
fn a_passing_refusal_is_asked_again_and_the_real_answer_shown() {
    let mut r = Renamer::default();
    r.take("plan 7 choir", 0);
    r.follow(0, None, None);
    let busy = PlanResult {
        id: 7,
        ok: false,
        name: "nb-bridge".into(),
        receivers: Vec::new(),
        reason: Some(dstack_far::rename::BUSY.into()),
    };
    assert_eq!(
        r.follow(S / 2, Some(&busy), None),
        Follow::Passing {
            req: plan_req(7, "choir"),
            reason: dstack_far::rename::BUSY.into()
        }
    );
    assert_eq!(r.plan().unwrap().state, StepState::Sending, "still asked");
    // The same refusal still heard is no answer: sent again on time.
    assert_eq!(r.follow(S / 2 + 1, Some(&busy), None), Follow::Nothing);
    assert!(matches!(
        r.follow(S, Some(&busy), None),
        Follow::Send { first: false, .. }
    ));
    let p = planned(7, &["rx-1"], None);
    assert_eq!(r.follow(2 * S, Some(&p), None), Follow::Planned(p));
    assert!(matches!(
        r.plan().unwrap().state,
        StepState::Answered { ok: true, .. }
    ));
}

#[test]
fn a_step_given_up_after_passing_refusals_shows_the_last_one() {
    let mut r = Renamer::default();
    r.take("rename 7 choir", 0);
    r.follow(0, None, None);
    let soon = RenameResult {
        id: 7,
        ok: false,
        name: "nb-bridge".into(),
        rerouted: Vec::new(),
        reason: Some(dstack_far::rename::TOO_SOON.into()),
    };
    r.follow(S, None, Some(&soon));
    assert!(matches!(
        r.follow(ASK_TIMEOUT_NS, None, Some(&soon)),
        Follow::GaveUp { .. }
    ));
    assert_eq!(
        r.rename().unwrap().rename_json()["reason"],
        dstack_far::rename::TOO_SOON
    );
}

/// A step given up still shows its answer when it comes late (a host
/// that held the step past 20 s renamed the device).
#[test]
fn a_late_answer_of_a_step_given_up_is_shown() {
    let mut r = Renamer::default();
    r.take("rename 7 choir", 0);
    r.follow(0, None, None);
    r.follow(ASK_TIMEOUT_NS, None, None);
    assert_eq!(r.rename().unwrap().state, StepState::NoAnswer);
    // Another id's answer is not its.
    assert_eq!(
        r.follow(ASK_TIMEOUT_NS + S, None, Some(&renamed(6, "x", &[]))),
        Follow::Nothing
    );
    let late = renamed(7, "choir", &[]);
    assert_eq!(
        r.follow(ASK_TIMEOUT_NS + 2 * S, None, Some(&late)),
        Follow::Renamed(late)
    );
    assert!(matches!(
        r.rename().unwrap().state,
        StepState::Answered { ok: true, .. }
    ));
    // Once.
    assert_eq!(
        r.follow(
            ASK_TIMEOUT_NS + 3 * S,
            None,
            Some(&renamed(7, "choir", &[]))
        ),
        Follow::Nothing
    );
}

/// A request of the other kind replaces the step in flight: that step
/// shows it was replaced, never "sending" for ever.
#[test]
fn a_step_replaced_by_the_other_kind_shows_it() {
    let mut r = Renamer::default();
    r.take("plan 7 choir", 0);
    r.take("rename 7 choir", S);
    assert_eq!(
        r.plan().unwrap().state,
        StepState::Refused {
            reason: REPLACED.into()
        }
    );
    assert_eq!(r.rename().unwrap().state, StepState::Sending);
}

/// A rename given up still shows its late answer after a plan of another
/// name was asked meanwhile (the other kind does not clear it).
#[test]
fn a_late_rename_answer_is_shown_after_a_new_plan() {
    let mut r = Renamer::default();
    r.take("rename 7 choir", 0);
    r.follow(0, None, None);
    r.follow(ASK_TIMEOUT_NS, None, None);
    r.take("plan 8 band", ASK_TIMEOUT_NS + S);
    // The plan's step runs; once it is answered, the late rename shows.
    let p = planned(8, &[], None);
    assert_eq!(
        r.follow(ASK_TIMEOUT_NS + S, Some(&p), None),
        Follow::Planned(p.clone())
    );
    let late = renamed(7, "choir", &[]);
    assert_eq!(
        r.follow(ASK_TIMEOUT_NS + 2 * S, Some(&p), Some(&late)),
        Follow::Renamed(late)
    );
    // A new rename clears it.
    let mut r = Renamer::default();
    r.take("rename 7 choir", 0);
    r.follow(0, None, None);
    r.follow(ASK_TIMEOUT_NS, None, None);
    r.take("rename 9 band", ASK_TIMEOUT_NS + S);
    r.take("plan 10 band", ASK_TIMEOUT_NS + S);
    assert_eq!(
        r.follow(
            ASK_TIMEOUT_NS + 2 * S,
            None,
            Some(&renamed(7, "choir", &[]))
        ),
        Follow::Send {
            req: plan_req(10, "band"),
            first: true
        }
    );
}
