// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

const S: i64 = 1_000_000_000;

fn req(id: u32, name: &str) -> RenameRequest {
    RenameRequest {
        id,
        name: name.to_string(),
    }
}

fn ok(id: u32, name: &str) -> RenameResult {
    RenameResult {
        id,
        ok: true,
        name: name.to_string(),
        reason: None,
    }
}

#[test]
fn a_refusal_carries_the_name_now_and_its_reason() {
    assert_eq!(
        RenameResult::refused(7, "nb-bridge", BUSY),
        RenameResult {
            id: 7,
            ok: false,
            name: "nb-bridge".into(),
            reason: Some(BUSY.into()),
        }
    );
}

/// dstack #543: a bridge with no host never renames: it says so.
#[test]
fn a_bridge_with_no_host_answers_not_supported() {
    let mut r = Renames::default();
    assert_eq!(
        r.on_request(0, req(1, "choir"), false, "nb-bridge"),
        Decision::Answer(RenameResult::refused(1, "nb-bridge", NOT_SUPPORTED))
    );
    // Even a name that is no Dante name: the host is what is missing.
    assert_eq!(
        r.on_request(S, req(2, "-bad"), false, "nb-bridge"),
        Decision::Answer(RenameResult::refused(2, "nb-bridge", NOT_SUPPORTED))
    );
}

#[test]
fn a_name_that_is_no_dante_device_name_never_reaches_the_host() {
    let mut r = Renames::default();
    for (id, bad) in ["", "-a", "a-", "a b", "a.b", "a_b", "ž", &"a".repeat(32)]
        .into_iter()
        .enumerate()
    {
        assert_eq!(
            r.on_request(0, req(id as u32, bad), true, "nb-bridge"),
            Decision::Answer(RenameResult::refused(id as u32, "nb-bridge", NOT_A_NAME)),
            "{bad:?}"
        );
    }
    // The longest name is one.
    let longest = "a".repeat(31);
    assert_eq!(
        r.on_request(0, req(99, &longest), true, "nb-bridge"),
        Decision::Ask(req(99, &longest))
    );
}

#[test]
fn a_request_goes_to_the_host_once_and_its_retries_get_its_answer() {
    let mut r = Renames::default();
    assert_eq!(
        r.on_request(0, req(5, "choir"), true, "nb-bridge"),
        Decision::Ask(req(5, "choir"))
    );
    // A retry while the host runs it: nothing (its answer comes).
    assert_eq!(
        r.on_request(S, req(5, "choir"), true, "nb-bridge"),
        Decision::Running
    );
    r.answered(req(5, "choir"), ok(5, "choir"));
    // A retry after: the same answer again, never the host again.
    assert_eq!(
        r.on_request(2 * S, req(5, "choir"), true, "choir"),
        Decision::Answer(ok(5, "choir"))
    );
}

#[test]
fn another_request_while_the_host_runs_one_is_refused() {
    let mut r = Renames::default();
    r.on_request(0, req(5, "choir"), true, "nb-bridge");
    assert_eq!(
        r.on_request(10 * S, req(6, "band"), true, "nb-bridge"),
        Decision::Answer(RenameResult::refused(6, "nb-bridge", BUSY))
    );
    // Its retry gets that refusal (kept), even once the host is free.
    r.answered(req(5, "choir"), ok(5, "choir"));
    assert_eq!(
        r.on_request(11 * S, req(6, "band"), true, "choir"),
        Decision::Answer(RenameResult::refused(6, "nb-bridge", BUSY))
    );
}

/// The rate limit: a new request reaches the host at most once in
/// RENAME_EVERY_NS (counted from a time past 0, so the limit's arithmetic
/// is pinned, not only its comparison).
#[test]
fn a_new_request_within_the_limit_is_refused_and_after_it_goes() {
    let mut r = Renames::default();
    let t0 = 10 * S;
    r.on_request(t0, req(1, "choir"), true, "nb-bridge");
    r.answered(req(1, "choir"), ok(1, "choir"));
    assert_eq!(
        r.on_request(t0 + RENAME_EVERY_NS - 1, req(2, "band"), true, "choir"),
        Decision::Answer(RenameResult::refused(2, "choir", TOO_SOON))
    );
    assert_eq!(
        r.on_request(t0 + RENAME_EVERY_NS, req(3, "band"), true, "choir"),
        Decision::Ask(req(3, "band"))
    );
}

/// dstack #543 review: an id reused for another name is a new request,
/// never the kept answer of the old name; while the host runs it, the
/// same id with another name is another request (busy).
#[test]
fn a_kept_answer_is_its_request_s_id_and_name() {
    let mut r = Renames::default();
    r.on_request(0, req(5, "choir"), true, "nb-bridge");
    assert_eq!(
        r.on_request(S, req(5, "band"), true, "nb-bridge"),
        Decision::Answer(RenameResult::refused(5, "nb-bridge", BUSY))
    );
    r.answered(req(5, "choir"), ok(5, "choir"));
    assert_eq!(
        r.on_request(10 * S, req(5, "organ"), true, "choir"),
        Decision::Ask(req(5, "organ"))
    );
    // The old name's answer is still its own.
    assert_eq!(
        r.on_request(11 * S, req(5, "choir"), true, "choir"),
        Decision::Answer(ok(5, "choir"))
    );
}

/// A request the host's thread could not take is answered as a failed
/// host, kept, and no longer running.
#[test]
fn a_request_not_handed_to_the_host_is_a_failure_and_frees_the_host() {
    let mut r = Renames::default();
    assert_eq!(
        r.on_request(0, req(5, "choir"), true, "nb-bridge"),
        Decision::Ask(req(5, "choir"))
    );
    let failed = RenameResult::refused(5, "nb-bridge", HOST_FAILED);
    assert_eq!(r.not_handed(req(5, "choir"), "nb-bridge"), failed);
    assert_eq!(
        r.on_request(S, req(5, "choir"), true, "nb-bridge"),
        Decision::Answer(failed)
    );
    // No longer running: after the limit another one goes to the host.
    assert_eq!(
        r.on_request(RENAME_EVERY_NS, req(6, "band"), true, "nb-bridge"),
        Decision::Ask(req(6, "band"))
    );
}

#[test]
fn only_the_last_answers_are_kept() {
    let mut r = Renames::default();
    for id in 0..ANSWERS_KEPT as u32 + 1 {
        r.answered(
            req(id, "x"),
            RenameResult::refused(id, "nb-bridge", TOO_SOON),
        );
    }
    // The first fell out: asked again it is a new request.
    assert_eq!(
        r.on_request(0, req(0, "x"), true, "nb-bridge"),
        Decision::Ask(req(0, "x"))
    );
    r.answered(req(0, "x"), ok(0, "x"));
    // The newest are kept.
    assert_eq!(
        r.on_request(S, req(ANSWERS_KEPT as u32, "x"), true, "choir"),
        Decision::Answer(RenameResult::refused(
            ANSWERS_KEPT as u32,
            "nb-bridge",
            TOO_SOON
        ))
    );
}

#[test]
fn an_answer_of_another_id_leaves_the_running_one_running() {
    let mut r = Renames::default();
    r.on_request(0, req(5, "choir"), true, "nb-bridge");
    r.answered(req(9, "band"), RenameResult::refused(9, "nb-bridge", BUSY));
    // Nor does another name's answer of the same id.
    r.answered(req(5, "band"), RenameResult::refused(5, "nb-bridge", BUSY));
    assert_eq!(
        r.on_request(S, req(5, "choir"), true, "nb-bridge"),
        Decision::Running
    );
}

#[test]
fn the_host_s_answer_carries_the_request_s_id_and_a_panic_is_a_failure() {
    let host = RenameHost::new(|r: &RenameRequest| RenameResult {
        id: 0,
        ok: true,
        name: r.name.clone(),
        reason: Some("moved 2 receivers".into()),
    });
    assert_eq!(
        host.call(&req(42, "choir"), "nb-bridge"),
        RenameResult {
            id: 42,
            ok: true,
            name: "choir".into(),
            reason: Some("moved 2 receivers".into()),
        }
    );
    let panics = RenameHost::new(|_: &RenameRequest| panic!("the host broke"));
    assert_eq!(
        panics.call(&req(43, "choir"), "nb-bridge"),
        RenameResult::refused(43, "nb-bridge", HOST_FAILED)
    );
    assert_eq!(format!("{host:?}"), "RenameHost");
}

#[test]
fn a_sender_asks_at_once_again_every_second_and_gives_up_after_the_timeout() {
    let mut a = Asking::new(3, "choir".into(), 10 * S);
    assert_eq!(a.step(10 * S, None), AskStep::Send);
    assert_eq!(a.step(10 * S + ASK_EVERY_NS - 1, None), AskStep::Wait);
    assert_eq!(a.step(10 * S + ASK_EVERY_NS, None), AskStep::Send);
    assert_eq!(a.sends(), 2);
    // Another request's answer is not this one's.
    assert_eq!(
        a.step(10 * S + ASK_EVERY_NS + 1, Some(&ok(2, "x"))),
        AskStep::Wait
    );
    assert_eq!(
        a.step(10 * S + ASK_TIMEOUT_NS - 1, Some(&ok(2, "x"))),
        AskStep::Send
    );
    assert_eq!(a.step(10 * S + ASK_TIMEOUT_NS, None), AskStep::NoAnswer);
}

#[test]
fn a_sender_s_answer_ends_its_asking() {
    let mut a = Asking::new(3, "choir".into(), 0);
    assert_eq!(a.step(0, None), AskStep::Send);
    let refused = RenameResult::refused(3, "nb-bridge", TOO_SOON);
    assert_eq!(
        a.step(1, Some(&refused)),
        AskStep::Answered(refused.clone())
    );
    // An answer even past the timeout is the answer.
    let mut late = Asking::new(4, "choir".into(), 0);
    assert_eq!(
        late.step(ASK_TIMEOUT_NS + 5, Some(&ok(4, "choir"))),
        AskStep::Answered(ok(4, "choir"))
    );
}
