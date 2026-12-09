// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

const S: i64 = 1_000_000_000;

fn plan(id: u32, name: &str) -> Ask {
    Ask::Plan(PlanRequest {
        id,
        name: name.to_string(),
    })
}

fn rename(id: u32, name: &str, reroute: bool) -> Ask {
    Ask::Rename(RenameRequest {
        id,
        name: name.to_string(),
        reroute,
    })
}

fn rx(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

fn planned(id: u32, receivers: &[&str]) -> Answer {
    Answer::Plan(PlanResult {
        id,
        ok: true,
        name: "nb-bridge".into(),
        receivers: rx(receivers),
        reason: None,
    })
}

fn renamed_ok(id: u32, name: &str) -> Answer {
    Answer::Rename(RenameResult {
        id,
        ok: true,
        name: name.into(),
        rerouted: Vec::new(),
        reason: None,
    })
}

fn rename_req(id: u32, name: &str, reroute: bool) -> RenameRequest {
    RenameRequest {
        id,
        name: name.into(),
        reroute,
    }
}

#[test]
fn a_refusal_carries_the_name_now_and_its_reason_for_either_step() {
    assert_eq!(
        plan(7, "choir").refused("nb-bridge", TAKEN),
        Answer::Plan(PlanResult {
            id: 7,
            ok: false,
            name: "nb-bridge".into(),
            receivers: Vec::new(),
            reason: Some(TAKEN.into()),
        })
    );
    assert_eq!(
        rename(8, "choir", true).refused("nb-bridge", BUSY),
        Answer::Rename(RenameResult {
            id: 8,
            ok: false,
            name: "nb-bridge".into(),
            rerouted: Vec::new(),
            reason: Some(BUSY.into()),
        })
    );
}

#[test]
fn a_name_that_is_no_dante_device_name_is_refused_for_either_step() {
    let mut r = Renames::default();
    for (id, bad) in ["", "-a", "a-", "a b", "a.b", "a_b", "ž", &"a".repeat(32)]
        .into_iter()
        .enumerate()
    {
        for ask in [plan(id as u32, bad), rename(id as u32, bad, false)] {
            assert_eq!(
                r.on_request(0, ask.clone(), "nb-bridge"),
                Decision::Answer(ask.refused("nb-bridge", NOT_A_NAME)),
                "{bad:?}"
            );
        }
    }
    let longest = "a".repeat(31);
    assert_eq!(
        r.on_request(0, plan(99, &longest), "nb-bridge"),
        Decision::Run(Job::Plan(PlanRequest {
            id: 99,
            name: longest
        }))
    );
}

/// The name the device has already: ok at once, nothing to re-route,
/// nothing run, no rate limit started.
#[test]
fn the_name_the_device_has_is_answered_ok_at_once() {
    let mut r = Renames::default();
    assert_eq!(
        r.on_request(0, plan(1, "nb-bridge"), "nb-bridge"),
        Decision::Answer(planned(1, &[]))
    );
    assert_eq!(
        r.on_request(0, rename(1, "nb-bridge", false), "nb-bridge"),
        Decision::Answer(renamed_ok(1, "nb-bridge"))
    );
    // A re-route to the name it has re-routes nothing, and says so (the
    // receivers are dcontroller's to re-route then).
    let mut said = renamed_ok(1, "nb-bridge");
    if let Answer::Rename(r) = &mut said {
        r.reason = Some(ALREADY_NAMED.into());
    }
    assert_eq!(
        r.on_request(0, rename(1, "nb-bridge", true), "nb-bridge"),
        Decision::Answer(said)
    );
    assert!(!r.running());
    assert!(matches!(
        r.on_request(S, rename(2, "choir", false), "nb-bridge"),
        Decision::Run(_)
    ));
    // Another case of the same letters is a rename to make.
    let mut r = Renames::default();
    assert!(matches!(
        r.on_request(0, rename(3, "NB-bridge", false), "nb-bridge"),
        Decision::Run(_)
    ));
}

#[test]
fn a_step_runs_once_and_its_retries_get_its_answer() {
    let mut r = Renames::default();
    assert_eq!(
        r.on_request(0, plan(5, "choir"), "nb-bridge"),
        Decision::Run(Job::Plan(PlanRequest {
            id: 5,
            name: "choir".into()
        }))
    );
    assert!(r.running());
    assert_eq!(
        r.on_request(S, plan(5, "choir"), "nb-bridge"),
        Decision::Running
    );
    r.answered(2 * S, plan(5, "choir"), planned(5, &["rx-a"]));
    assert!(!r.running());
    assert_eq!(
        r.on_request(3 * S, plan(5, "choir"), "nb-bridge"),
        Decision::Answer(planned(5, &["rx-a"]))
    );
}

#[test]
fn another_step_while_one_runs_is_refused() {
    let mut r = Renames::default();
    r.on_request(0, plan(5, "choir"), "nb-bridge");
    let busy = rename(5, "choir", false);
    assert_eq!(
        r.on_request(S, busy.clone(), "nb-bridge"),
        Decision::Answer(busy.refused("nb-bridge", BUSY))
    );
    // A busy refusal is not kept: once the thread is free, its retry runs
    // (the plan's rename must not stay refused).
    r.answered(2 * S, plan(5, "choir"), planned(5, &[]));
    assert!(matches!(
        r.on_request(3 * S, busy, "nb-bridge"),
        Decision::Run(Job::Rename { .. })
    ));
}

/// dstack #543 (owner: no re-route without the user's confirmation): a
/// re-route goes to exactly the receivers the plan of the same id and name
/// returned; with no such plan it is refused and nothing is renamed; a
/// rename without re-route needs no plan.
#[test]
fn a_reroute_takes_exactly_its_plan_s_receivers() {
    let mut r = Renames::default();
    let no_plan = rename(9, "choir", true);
    assert_eq!(
        r.on_request(0, no_plan.clone(), "nb-bridge"),
        Decision::Answer(no_plan.refused("nb-bridge", NO_PLAN))
    );
    r.on_request(0, plan(10, "choir"), "nb-bridge");
    r.answered(0, plan(10, "choir"), planned(10, &["rx-a", "rx-b"]));
    // Another name, or another id: not this plan.
    for other in [rename(10, "band", true), rename(11, "choir", true)] {
        assert_eq!(
            r.on_request(0, other.clone(), "nb-bridge"),
            Decision::Answer(other.refused("nb-bridge", NO_PLAN))
        );
    }
    assert_eq!(
        r.on_request(0, rename(10, "choir", true), "nb-bridge"),
        Decision::Run(Job::Rename {
            req: rename_req(10, "choir", true),
            receivers: Some(rx(&["rx-a", "rx-b"])),
            plan_reason: None
        })
    );
    // Without re-route: no plan needed, nothing re-routed.
    let mut r = Renames::default();
    assert_eq!(
        r.on_request(0, rename(12, "choir", false), "nb-bridge"),
        Decision::Run(Job::Rename {
            req: rename_req(12, "choir", false),
            receivers: None,
            plan_reason: None
        })
    );
}

/// A plan answered with the host down (ok, no receivers, a reason) is kept
/// too: its re-route goes with no receivers.
#[test]
fn a_plan_with_the_host_down_is_kept_with_no_receivers_and_a_refused_one_not() {
    let mut r = Renames::default();
    r.on_request(0, plan(1, "choir"), "nb-bridge");
    let down = Answer::Plan(PlanResult {
        id: 1,
        ok: true,
        name: "nb-bridge".into(),
        receivers: Vec::new(),
        reason: Some(HOST_DOWN.into()),
    });
    r.answered(0, plan(1, "choir"), down);
    assert_eq!(
        r.on_request(0, rename(1, "choir", true), "nb-bridge"),
        Decision::Run(Job::Rename {
            req: rename_req(1, "choir", true),
            receivers: Some(Vec::new()),
            plan_reason: Some(HOST_DOWN.into())
        })
    );
    let mut r = Renames::default();
    r.on_request(0, plan(2, "band"), "nb-bridge");
    r.answered(
        0,
        plan(2, "band"),
        plan(2, "band").refused("nb-bridge", TAKEN),
    );
    let after_taken = rename(2, "band", true);
    assert_eq!(
        r.on_request(0, after_taken.clone(), "nb-bridge"),
        Decision::Answer(after_taken.refused("nb-bridge", NO_PLAN))
    );
}

/// The rate limit: a rename is made at most once in RENAME_EVERY_NS,
/// counted from the answer that made it (a time past 0, so the arithmetic
/// is pinned); a refused rename and a plan do not start it, and plans are
/// never limited.
#[test]
fn a_rename_within_the_limit_of_the_last_one_made_is_refused() {
    let mut r = Renames::default();
    let t0 = 10 * S;
    r.on_request(t0 - S, rename(1, "taken-name", false), "nb-bridge");
    r.answered(
        t0,
        rename(1, "taken-name", false),
        rename(1, "taken-name", false).refused("nb-bridge", TAKEN),
    );
    assert!(matches!(
        r.on_request(t0, rename(2, "choir", false), "nb-bridge"),
        Decision::Run(_)
    ));
    r.answered(t0, rename(2, "choir", false), renamed_ok(2, "choir"));
    let soon = rename(3, "band", false);
    assert_eq!(
        r.on_request(t0 + RENAME_EVERY_NS - 1, soon.clone(), "choir"),
        Decision::Answer(soon.refused("choir", TOO_SOON))
    );
    // Not kept: the same request after the limit runs.
    assert!(matches!(
        r.on_request(t0 + RENAME_EVERY_NS, soon, "choir"),
        Decision::Run(_)
    ));
    r.answered(
        t0 + RENAME_EVERY_NS,
        rename(3, "band", false),
        renamed_ok(3, "band"),
    );
    let mut r = Renames::default();
    r.answered(t0, rename(2, "choir", false), renamed_ok(2, "choir"));
    assert!(matches!(
        r.on_request(t0 + 1, plan(4, "band"), "choir"),
        Decision::Run(_)
    ));
    r.answered(t0 + 1, plan(4, "band"), planned(4, &[]));
    assert!(matches!(
        r.on_request(t0 + RENAME_EVERY_NS, rename(5, "band", false), "choir"),
        Decision::Run(_)
    ));
}

#[test]
fn only_the_last_answers_and_plans_are_kept() {
    let mut r = Renames::default();
    for id in 0..ANSWERS_KEPT as u32 + 1 {
        r.answered(0, plan(id, "x"), planned(id, &["rx"]));
    }
    // The first fell out of both: its rename finds no plan.
    let gone = rename(0, "x", true);
    assert_eq!(
        r.on_request(0, gone.clone(), "nb-bridge"),
        Decision::Answer(gone.refused("nb-bridge", NO_PLAN))
    );
    // The newest are kept.
    let last = ANSWERS_KEPT as u32;
    assert_eq!(
        r.on_request(S, plan(last, "x"), "nb-bridge"),
        Decision::Answer(planned(last, &["rx"]))
    );
    // Every plan but the first is kept: the second one's rename re-routes
    // (a store that kept only its newest plan would refuse it).
    assert_eq!(
        r.on_request(S, rename(1, "x", true), "nb-bridge"),
        Decision::Run(Job::Rename {
            req: rename_req(1, "x", true),
            receivers: Some(rx(&["rx"])),
            plan_reason: None
        })
    );
    // The first plan's answer fell out too: asked again it is a new
    // request (busy now), never its old answer.
    let first = plan(0, "x");
    assert_eq!(
        r.on_request(S, first.clone(), "nb-bridge"),
        Decision::Answer(first.refused("nb-bridge", BUSY))
    );
}

#[test]
fn an_answer_of_another_request_leaves_the_running_one_running() {
    let mut r = Renames::default();
    r.on_request(0, plan(5, "choir"), "nb-bridge");
    r.answered(0, plan(9, "band"), planned(9, &[]));
    r.answered(0, plan(5, "band"), planned(5, &[]));
    r.answered(0, rename(5, "choir", false), renamed_ok(5, "choir"));
    assert_eq!(
        r.on_request(S, plan(5, "choir"), "nb-bridge"),
        Decision::Running
    );
}

#[test]
fn a_step_not_handed_to_the_thread_is_a_failure_and_frees_it() {
    let mut r = Renames::default();
    assert!(matches!(
        r.on_request(0, rename(5, "choir", false), "nb-bridge"),
        Decision::Run(_)
    ));
    let failed = rename(5, "choir", false).refused("nb-bridge", THREAD_GONE);
    assert_eq!(
        r.not_handed(0, rename(5, "choir", false), "nb-bridge"),
        failed
    );
    assert!(!r.running());
    assert_eq!(
        r.on_request(S, rename(5, "choir", false), "nb-bridge"),
        Decision::Answer(failed)
    );
    assert!(matches!(
        r.on_request(S, rename(6, "band", false), "nb-bridge"),
        Decision::Run(_)
    ));
}

/// The thread's answers: a name check, the host's plan (none, down, its
/// list), the rename and its re-route.
#[test]
fn the_rename_thread_s_answers() {
    assert!(needs_check("choir", "nb-bridge"));
    assert!(!needs_check("NB-Bridge", "nb-bridge"));
    assert_eq!(taken_reason(Ok(false)), None);
    assert_eq!(taken_reason(Ok(true)), Some(TAKEN.into()));
    assert_eq!(
        taken_reason(Err("no socket".into())),
        Some(format!("{NOT_CHECKED}: no socket"))
    );
    let req = PlanRequest {
        id: 3,
        name: "choir".into(),
    };
    let p = |refusal: Option<String>, host| plan_answer(&req, "nb-bridge", refusal, host);
    assert_eq!(
        p(Some(TAKEN.into()), Some(Ok(rx(&["rx"])))),
        PlanResult {
            id: 3,
            ok: false,
            name: "nb-bridge".into(),
            receivers: Vec::new(),
            reason: Some(TAKEN.into()),
        }
    );
    assert_eq!(
        p(None, None),
        PlanResult {
            id: 3,
            ok: true,
            name: "nb-bridge".into(),
            receivers: Vec::new(),
            reason: Some(NO_HOST.into()),
        }
    );
    // dstack #577: down and refused are said apart; a rename stays open.
    let down = p(None, Some(Err(HostError::Down("timed out".into()))));
    assert_eq!(down.reason, Some(format!("{HOST_DOWN}: timed out")));
    assert!(down.ok);
    let refused = p(
        None,
        Some(Err(HostError::Refused("a name two boxes answer to".into()))),
    );
    assert_eq!(
        refused.reason,
        Some("the host did not plan: a name two boxes answer to".into())
    );
    assert!(refused.ok);
    assert_eq!(
        p(None, Some(Ok(rx(&["rx-a"])))),
        PlanResult {
            id: 3,
            ok: true,
            name: "nb-bridge".into(),
            receivers: rx(&["rx-a"]),
            reason: None,
        }
    );
    let rq = rename_req(4, "choir", true);
    assert_eq!(
        rename_failed(&rq, "nb-bridge", "why".into()),
        RenameResult {
            id: 4,
            ok: false,
            name: "nb-bridge".into(),
            rerouted: Vec::new(),
            reason: Some("why".into()),
        }
    );
    let made = |reroute| renamed(&rq, reroute);
    assert_eq!(
        made(None),
        RenameResult {
            id: 4,
            ok: true,
            name: "choir".into(),
            rerouted: Vec::new(),
            reason: None,
        }
    );
    assert_eq!(made(Some(None)).reason, Some(format!("renamed; {NO_HOST}")));
    let down = made(Some(Some(Err(HostError::Down("gone".into())))));
    assert_eq!(
        (down.ok, down.reason),
        (true, Some(format!("renamed; {HOST_DOWN}: gone")))
    );
    // dstack #577: a refusal is the host's reason, never "unreachable".
    let refused = made(Some(Some(Err(HostError::Refused(
        "the receivers changed since the plan".into(),
    )))));
    assert_eq!(
        (refused.ok, refused.rerouted.len(), refused.reason),
        (
            true,
            0,
            Some("renamed; not re-routed: the receivers changed since the plan".into())
        )
    );
    assert_eq!(
        made(Some(Some(Ok(Rerouted::all(rx(&["rx-a"])))))),
        RenameResult {
            id: 4,
            ok: true,
            name: "choir".into(),
            rerouted: rx(&["rx-a"]),
            reason: None,
        }
    );
    // A partial re-route: those re-routed and the host's reason.
    let partial = made(Some(Some(Ok(Rerouted {
        receivers: rx(&["rx-a"]),
        reason: Some("rx-b: its subscription failed".into()),
    }))));
    assert_eq!(
        (partial.rerouted, partial.reason),
        (
            rx(&["rx-a"]),
            Some("renamed; rx-b: its subscription failed".into())
        )
    );
}

struct Panics;

impl Host for Panics {
    fn plan(&self, _: &str, _: &str) -> Result<Vec<String>, HostError> {
        panic!("the host broke")
    }
    fn reroute(&self, _: &str, _: &str, _: &[String]) -> Result<Rerouted, HostError> {
        Err(HostError::Down("down".into()))
    }
}

#[test]
fn a_host_that_panics_is_answered_as_an_error() {
    let h = RenameHost::new(Panics);
    assert_eq!(
        h.plan("a", "b"),
        Err(HostError::Refused(
            "the host panicked: the host broke".into()
        ))
    );
    assert_eq!(
        h.reroute("a", "b", &[]),
        Err(HostError::Down("down".into()))
    );
    assert_eq!(format!("{h:?}"), "RenameHost");
}

#[test]
fn a_sender_asks_at_once_again_every_second_and_gives_up_after_the_timeout() {
    let mut a = Asking::new(3, 10 * S);
    assert_eq!(a.step(10 * S, None), AskStep::Send);
    assert_eq!(a.step(10 * S + ASK_EVERY_NS - 1, None), AskStep::Wait);
    assert_eq!(a.step(10 * S + ASK_EVERY_NS, None), AskStep::Send);
    assert_eq!(a.sends(), 2);
    // Another request's answer is not this one's.
    assert_eq!(a.step(10 * S + ASK_EVERY_NS + 1, Some(2)), AskStep::Wait);
    assert_eq!(a.step(10 * S + ASK_TIMEOUT_NS - 1, Some(2)), AskStep::Send);
    assert_eq!(a.step(10 * S + ASK_TIMEOUT_NS, None), AskStep::NoAnswer);
}

#[test]
fn a_sender_s_answer_ends_its_asking() {
    let mut a = Asking::new(3, 0);
    assert_eq!(a.step(0, None), AskStep::Send);
    assert_eq!(a.step(1, Some(3)), AskStep::Answered);
    // An answer even past the timeout is the answer.
    let mut late = Asking::new(4, 0);
    assert_eq!(late.step(ASK_TIMEOUT_NS + 5, Some(4)), AskStep::Answered);
}

/// dstack #543 review: a plan's re-route holds only while the device has
/// the name it had when planned, and for PLAN_KEEP_NS: the user confirmed
/// the receivers as they were then.
#[test]
fn a_plan_too_old_or_made_under_another_name_re_routes_nothing() {
    let t0 = 10 * S;
    let keep = |r: &mut Renames| {
        r.on_request(t0, plan(3, "choir"), "nb-bridge");
        r.answered(t0, plan(3, "choir"), planned(3, &["rx-a"]));
    };
    let ask = rename(3, "choir", true);
    // Renamed since (Dante Controller): stale.
    let mut r = Renames::default();
    keep(&mut r);
    assert_eq!(
        r.on_request(t0 + S, ask.clone(), "dc-name"),
        Decision::Answer(ask.refused("dc-name", PLAN_STALE))
    );
    // Too old: stale; just in time: runs.
    let mut r = Renames::default();
    keep(&mut r);
    assert_eq!(
        r.on_request(t0 + PLAN_KEEP_NS, ask.clone(), "nb-bridge"),
        Decision::Answer(ask.refused("nb-bridge", PLAN_STALE))
    );
    let mut r = Renames::default();
    keep(&mut r);
    assert_eq!(
        r.on_request(t0 + PLAN_KEEP_NS - 1, ask, "nb-bridge"),
        Decision::Run(Job::Rename {
            req: rename_req(3, "choir", true),
            receivers: Some(rx(&["rx-a"])),
            plan_reason: None
        })
    );
}

/// A step the thread never answers is no longer waited for after
/// RUNNING_LIMIT_NS (a hung host, a dead thread): the next request runs.
#[test]
fn a_step_unanswered_past_its_limit_is_no_longer_waited_for() {
    let mut r = Renames::default();
    let t0 = 10 * S;
    r.on_request(t0, plan(1, "choir"), "nb-bridge");
    let next = plan(2, "band");
    assert_eq!(
        r.on_request(t0 + RUNNING_LIMIT_NS - 1, next.clone(), "nb-bridge"),
        Decision::Answer(next.refused("nb-bridge", BUSY))
    );
    assert!(matches!(
        r.on_request(t0 + RUNNING_LIMIT_NS, next, "nb-bridge"),
        Decision::Run(Job::Plan(_))
    ));
    // Its own retry while it runs is still nothing.
    assert_eq!(
        r.on_request(t0 + 3 * RUNNING_LIMIT_NS, plan(2, "band"), "nb-bridge"),
        Decision::Running
    );
}

/// A plan the wire cannot carry whole is no plan to re-route (the user
/// would confirm a cut list); a re-route of more than an answer shows
/// says so.
#[test]
fn a_host_list_that_does_not_fit_the_wire_is_never_re_routed() {
    let max = crate::wire::MAX_NAMES;
    let list = |n: usize| (0..n).map(|i| format!("rx-{i}")).collect::<Vec<_>>();
    assert!(carried(&list(max)));
    assert!(!carried(&list(max + 1)));
    assert!(carried(&["a".repeat(crate::wire::MAX_NAME)]));
    assert!(!carried(&["a".repeat(crate::wire::MAX_NAME + 1)]));
    assert!(!carried(&[String::new()]));
    let req = PlanRequest {
        id: 1,
        name: "choir".into(),
    };
    let p = plan_answer(&req, "nb-bridge", None, Some(Ok(list(max + 1))));
    assert_eq!(
        (p.ok, p.receivers.len(), p.reason.as_deref()),
        (true, 0, Some(TOO_MANY))
    );
    assert_eq!(
        plan_answer(&req, "nb-bridge", None, Some(Ok(list(max)))).receivers,
        list(max)
    );
    let made = renamed(
        &rename_req(2, "choir", true),
        Some(Some(Ok(Rerouted::all(list(max + 1))))),
    );
    assert!(made.ok && made.rerouted.is_empty());
    assert!(
        made.reason
            .as_deref()
            .is_some_and(|r| r.contains(&format!("{} receivers", max + 1))),
        "{made:?}"
    );
}

#[test]
fn a_name_is_free_only_when_its_query_went_out_and_nothing_answered() {
    assert_eq!(taken_of(true, 0), Ok(true));
    assert_eq!(taken_of(true, 3), Ok(true), "a record heard is heard");
    assert_eq!(taken_of(false, 0), Ok(false));
    assert!(taken_of(false, 1).is_err(), "never sent: not checked");
}

/// The test's world for `run_job`: what each effect answers, and every
/// call it got.
#[derive(Default)]
struct Fake {
    taken: Option<Result<bool, String>>,
    arc: Option<Result<(), String>>,
    host: Option<Result<Vec<String>, HostError>>,
    stopped: bool,
    /// The bridge stops as the rename is made.
    stop_after_rename: bool,
    calls: Vec<String>,
}

impl Effects for Fake {
    fn taken(&mut self, name: &str) -> Result<bool, String> {
        self.calls.push(format!("taken {name}"));
        self.taken.clone().unwrap_or(Ok(false))
    }
    fn rename(&mut self, name: &str) -> Result<(), String> {
        self.calls.push(format!("rename {name}"));
        self.stopped |= self.stop_after_rename;
        self.arc.clone().unwrap_or(Ok(()))
    }
    fn plan(&mut self, old: &str, new: &str) -> Option<Result<Vec<String>, HostError>> {
        self.calls.push(format!("plan {old} {new}"));
        self.host.clone()
    }
    fn reroute(
        &mut self,
        old: &str,
        new: &str,
        receivers: &[String],
    ) -> Option<Result<Rerouted, HostError>> {
        self.calls
            .push(format!("reroute {old} {new} {}", receivers.join(",")));
        self.host.clone().map(|r| r.map(Rerouted::all))
    }
    fn stopped(&self) -> bool {
        self.stopped
    }
}

fn job_plan(name: &str) -> Job {
    Job::Plan(PlanRequest {
        id: 1,
        name: name.into(),
    })
}

fn job_rename(name: &str, receivers: Option<&[&str]>) -> Job {
    Job::Rename {
        req: rename_req(2, name, receivers.is_some()),
        receivers: receivers.map(rx),
        plan_reason: None,
    }
}

#[test]
fn a_plan_step_asks_the_host_only_for_a_free_name() {
    let mut fx = Fake {
        host: Some(Ok(rx(&["rx-a"]))),
        ..Fake::default()
    };
    let a = run_job(&job_plan("choir"), "nb-bridge", &mut fx);
    assert_eq!(fx.calls, ["taken choir", "plan nb-bridge choir"]);
    assert!(
        matches!(a, Answer::Plan(PlanResult { ok: true, ref receivers, .. }) if *receivers == rx(&["rx-a"]))
    );
    // Taken: the host is never asked.
    let mut fx = Fake {
        taken: Some(Ok(true)),
        host: Some(Ok(rx(&["rx-a"]))),
        ..Fake::default()
    };
    let a = run_job(&job_plan("choir"), "nb-bridge", &mut fx);
    assert_eq!(fx.calls, ["taken choir"]);
    assert!(matches!(a, Answer::Plan(PlanResult { ok: false, .. })));
    // Our own name in other case: not asked of the network.
    let mut fx = Fake::default();
    run_job(&job_plan("NB-Bridge"), "nb-bridge", &mut fx);
    assert_eq!(fx.calls, ["plan nb-bridge NB-Bridge"]);
    // A stopped bridge plans nothing more.
    let mut fx = Fake {
        stopped: true,
        ..Fake::default()
    };
    let a = run_job(&job_plan("choir"), "nb-bridge", &mut fx);
    assert_eq!(fx.calls, ["taken choir"]);
    assert!(
        matches!(a, Answer::Plan(PlanResult { ok: false, ref reason, .. }) if reason.as_deref() == Some(STOPPED))
    );
}

#[test]
fn a_rename_step_renames_then_re_routes_only_what_it_was_given() {
    let mut fx = Fake {
        host: Some(Ok(rx(&["rx-a"]))),
        ..Fake::default()
    };
    let a = run_job(&job_rename("choir", Some(&["rx-a"])), "nb-bridge", &mut fx);
    assert_eq!(
        fx.calls,
        [
            "taken choir",
            "rename choir",
            "reroute nb-bridge choir rx-a"
        ]
    );
    assert_eq!(
        a,
        Answer::Rename(RenameResult {
            id: 2,
            ok: true,
            name: "choir".into(),
            rerouted: rx(&["rx-a"]),
            reason: None,
        })
    );
    // No re-route asked: the host is never called.
    let mut fx = Fake {
        host: Some(Ok(rx(&["rx-a"]))),
        ..Fake::default()
    };
    run_job(&job_rename("choir", None), "nb-bridge", &mut fx);
    assert_eq!(fx.calls, ["taken choir", "rename choir"]);
    // Asked with no receivers (a plan with the host down): nothing to call.
    let mut fx = Fake::default();
    let a = run_job(&job_rename("choir", Some(&[])), "nb-bridge", &mut fx);
    assert_eq!(fx.calls, ["taken choir", "rename choir"]);
    assert!(matches!(
        a,
        Answer::Rename(RenameResult {
            ok: true,
            reason: None,
            ..
        })
    ));
    // Taken, or the ARC refused: nothing re-routed.
    let mut fx = Fake {
        taken: Some(Ok(true)),
        ..Fake::default()
    };
    let a = run_job(&job_rename("choir", Some(&["rx-a"])), "nb-bridge", &mut fx);
    assert_eq!(fx.calls, ["taken choir"]);
    assert!(
        matches!(a, Answer::Rename(RenameResult { ok: false, ref name, .. }) if name == "nb-bridge")
    );
    let mut fx = Fake {
        arc: Some(Err("timeout".into())),
        ..Fake::default()
    };
    let a = run_job(&job_rename("choir", Some(&["rx-a"])), "nb-bridge", &mut fx);
    assert_eq!(fx.calls, ["taken choir", "rename choir"]);
    assert!(
        matches!(a, Answer::Rename(RenameResult { ok: false, ref reason, .. })
        if reason.as_deref() == Some(&format!("{RENAME_FAILED}: timeout") as &str))
    );
    // The host down after the rename: renamed, nothing re-routed, why.
    let mut fx = Fake {
        host: Some(Err(HostError::Down("gone".into()))),
        ..Fake::default()
    };
    let a = run_job(&job_rename("choir", Some(&["rx-a"])), "nb-bridge", &mut fx);
    assert!(
        matches!(a, Answer::Rename(RenameResult { ok: true, ref rerouted, .. }) if rerouted.is_empty())
    );
    // No host at all.
    let mut fx = Fake::default();
    let a = run_job(&job_rename("choir", Some(&["rx-a"])), "nb-bridge", &mut fx);
    assert!(
        matches!(a, Answer::Rename(RenameResult { ok: true, ref reason, .. })
        if reason.as_deref() == Some(&format!("renamed; {NO_HOST}") as &str))
    );
    // A stopped bridge renames nothing.
    let mut fx = Fake {
        stopped: true,
        ..Fake::default()
    };
    let a = run_job(&job_rename("choir", Some(&["rx-a"])), "nb-bridge", &mut fx);
    assert_eq!(fx.calls, ["taken choir"]);
    assert!(matches!(a, Answer::Rename(RenameResult { ok: false, .. })));
}

/// dstack #543 review round 2: a step that waited behind a held one past
/// the sender's timeout is not run.
#[test]
fn a_step_handed_too_long_ago_is_not_run() {
    let t0 = 10 * S;
    assert!(!expired(t0, t0 + ASK_TIMEOUT_NS - 1));
    assert!(expired(t0, t0 + ASK_TIMEOUT_NS));
}

/// A rename with re-route whose plan had no receivers says why nothing was
/// re-routed (the plan's reason).
#[test]
fn a_re_route_of_a_plan_with_no_receivers_says_why() {
    let mut r = Renames::default();
    r.on_request(0, plan(1, "choir"), "nb-bridge");
    let down = Answer::Plan(PlanResult {
        id: 1,
        ok: true,
        name: "nb-bridge".into(),
        receivers: Vec::new(),
        reason: Some(HOST_DOWN.into()),
    });
    r.answered(0, plan(1, "choir"), down);
    let Decision::Run(job) = r.on_request(0, rename(1, "choir", true), "nb-bridge") else {
        panic!("runs");
    };
    let mut fx = Fake::default();
    let Answer::Rename(made) = run_job(&job, "nb-bridge", &mut fx) else {
        panic!("a rename");
    };
    assert_eq!(fx.calls, ["taken choir", "rename choir"]);
    assert_eq!(
        (made.ok, made.reason),
        (
            true,
            Some(format!("renamed; nothing re-routed: {HOST_DOWN}"))
        )
    );
    // Without the re-route asked, nothing is said.
    let mut r = Renames::default();
    let Decision::Run(job) = r.on_request(0, rename(2, "choir", false), "nb-bridge") else {
        panic!("runs");
    };
    let Answer::Rename(made) = run_job(&job, "nb-bridge", &mut Fake::default()) else {
        panic!("a rename");
    };
    assert_eq!(made.reason, None);
}

/// The bridge stopped between the rename and the re-route: the host is
/// not called, the answer says renamed and why nothing was re-routed.
#[test]
fn a_stop_after_the_rename_re_routes_nothing() {
    let mut fx = Fake {
        host: Some(Ok(rx(&["rx-a"]))),
        stop_after_rename: true,
        ..Fake::default()
    };
    let a = run_job(&job_rename("choir", Some(&["rx-a"])), "nb-bridge", &mut fx);
    assert_eq!(fx.calls, ["taken choir", "rename choir"]);
    assert!(
        matches!(a, Answer::Rename(RenameResult { ok: true, ref rerouted, ref reason, .. })
        if rerouted.is_empty() && reason.as_deref() == Some(&format!("renamed; {NOT_REROUTED}: {STOPPED}") as &str))
    );
}

/// dstack #577: a host that re-routes fewer than asked and gives no reason
/// is said so; all of them, or a reason of its own, adds nothing.
#[test]
fn a_partial_re_route_without_a_reason_is_said() {
    struct Partial(Option<String>);
    impl Effects for Partial {
        fn taken(&mut self, _: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn rename(&mut self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn plan(&mut self, _: &str, _: &str) -> Option<Result<Vec<String>, HostError>> {
            None
        }
        fn reroute(
            &mut self,
            _: &str,
            _: &str,
            receivers: &[String],
        ) -> Option<Result<Rerouted, HostError>> {
            Some(Ok(Rerouted {
                receivers: receivers[..1].to_vec(),
                reason: self.0.clone(),
            }))
        }
        fn stopped(&self) -> bool {
            false
        }
    }
    let job = job_rename("choir", Some(&["rx-a", "rx-b"]));
    let Answer::Rename(made) = run_job(&job, "nb-bridge", &mut Partial(None)) else {
        panic!("a rename");
    };
    assert_eq!(
        (made.rerouted, made.reason),
        (
            rx(&["rx-a"]),
            Some("renamed; the host re-routed 1 of 2 receivers and gave no reason".into())
        )
    );
    let Answer::Rename(made) = run_job(&job, "nb-bridge", &mut Partial(Some("rx-b failed".into())))
    else {
        panic!("a rename");
    };
    assert_eq!(made.reason, Some("renamed; rx-b failed".into()));
    let one = job_rename("choir", Some(&["rx-a"]));
    let Answer::Rename(made) = run_job(&one, "nb-bridge", &mut Partial(None)) else {
        panic!("a rename");
    };
    assert_eq!((made.rerouted, made.reason), (rx(&["rx-a"]), None));
}
