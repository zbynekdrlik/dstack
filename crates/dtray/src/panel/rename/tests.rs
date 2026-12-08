// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn step(id: u32, asked: &str, state: StepState, names: &[&str], reason: Option<&str>) -> Step {
    Step {
        id,
        asked: asked.into(),
        reroute: false,
        state,
        name: Some("nb-dsend-bridge".into()),
        names: names.iter().map(|n| n.to_string()).collect(),
        reason: reason.map(Into::into),
    }
}

fn row(plan: Option<Step>, rename: Option<Step>) -> RenameRow {
    RenameRow {
        sender: "nb-dsend".into(),
        request: PathBuf::from("/s/nb-dsend.far.rename"),
        dante_name: Some("nb-dsend-bridge".into()),
        plan,
        rename,
    }
}

fn planning(id: u32, name: &str) -> Stage {
    Stage::Planning {
        id,
        name: name.into(),
    }
}

/// dsend's `rename_plan` and `rename` (dstack #543's shapes) read as
/// steps; null, a missing key or an unknown state is none.
#[test]
fn dsend_s_steps_read_from_its_status() {
    let plan = json(
        r#"{"id":7,"asked":"nb-choir","state":"planned","name":"nb-dsend-bridge","receivers":["choir-speakers"],"reason":null}"#,
    );
    assert_eq!(
        step_of(Some(&plan), "planned"),
        Some(Step {
            id: 7,
            asked: "nb-choir".into(),
            reroute: false,
            state: StepState::Done,
            name: Some("nb-dsend-bridge".into()),
            names: vec!["choir-speakers".into()],
            reason: None,
        })
    );
    let rename = json(
        r#"{"id":7,"asked":"nb-choir","reroute":true,"state":"renamed","name":"nb-choir","rerouted":["choir-speakers"],"reason":"the host is unreachable"}"#,
    );
    let r = step_of(Some(&rename), "renamed").unwrap();
    assert!(r.reroute);
    assert_eq!(r.state, StepState::Done);
    assert_eq!(r.names, vec!["choir-speakers".to_string()]);
    assert_eq!(r.reason.as_deref(), Some("the host is unreachable"));
    let state = |s: &str| {
        step_of(
            Some(&json(&format!(
                r#"{{"id":1,"asked":"a","state":"{s}","name":null,"receivers":[],"reason":null}}"#
            ))),
            "planned",
        )
        .map(|s| s.state)
    };
    assert_eq!(state("sending"), Some(StepState::Sending));
    assert_eq!(state("refused"), Some(StepState::Refused));
    assert_eq!(state("no answer"), Some(StepState::NoAnswer));
    assert_eq!(state("planned"), Some(StepState::Done));
    assert_eq!(state("renamed"), None, "a plan is never renamed");
    assert_eq!(state("odd"), None);
    assert_eq!(step_of(Some(&Value::Null), "planned"), None);
    assert_eq!(step_of(None, "planned"), None);
    assert_eq!(
        step_of(Some(&json(r#"{"asked":"a","state":"sending"}"#)), "planned"),
        None,
        "no id"
    );
    assert_eq!(
        step_of(Some(&json(r#"{"id":1,"state":"sending"}"#)), "planned"),
        None,
        "no name asked"
    );
    // A step with no name yet reads none.
    let sending = step_of(
        Some(&json(
            r#"{"id":2,"asked":"x","state":"sending","name":null,"receivers":[],"reason":null}"#,
        )),
        "planned",
    )
    .unwrap();
    assert_eq!((sending.name, sending.names.len()), (None, 0));
}

/// The name field: a valid Dante name that is not the bridge's own may be
/// checked; anything else says why, and nothing is offered.
#[test]
fn the_name_is_checked_before_it_is_asked() {
    let r = row(None, None);
    let v = dialog_view(&Stage::Edit, Some(&r), "nb-choir", 0);
    assert!(v.check && v.editable && !v.reroute && !v.rename_only);
    assert_eq!(v.close, "Cancel");
    assert!(v.message.contains("\"nb-choir\""), "{}", v.message);
    for bad in ["", "-x", "x-", "has space", &"a".repeat(32)] {
        let v = dialog_view(&Stage::Edit, Some(&r), bad, 0);
        assert!(!v.check, "{bad:?}");
        assert!(v.editable);
    }
    assert!(
        dialog_view(&Stage::Edit, Some(&r), "x y", 0)
            .message
            .contains("Not a Dante device name")
    );
    let same = dialog_view(&Stage::Edit, Some(&r), "nb-dsend-bridge", 0);
    assert!(!same.check);
    assert!(same.message.contains("already"), "{}", same.message);
}

/// dstack #565 (the owner's ruling): a plan the host could make offers
/// [Rename and re-route] and [Rename only] and lists its receivers.
#[test]
fn a_plan_the_host_made_offers_both_renames() {
    let r = row(
        Some(step(
            9,
            "nb-choir",
            StepState::Done,
            &["choir-speakers", "foyer"],
            None,
        )),
        None,
    );
    let v = dialog_view(&planning(9, "nb-choir"), Some(&r), "nb-choir", 0);
    assert!(v.reroute && v.rename_only, "{v:?}");
    assert!(v.editable && !v.check, "{v:?}");
    assert_eq!(v.receivers, "choir-speakers\nfoyer");
    assert_eq!(v.close, "Cancel");
    // No receiver to move: said so.
    let none = row(Some(step(9, "nb-choir", StepState::Done, &[], None)), None);
    let v = dialog_view(&planning(9, "nb-choir"), Some(&none), "nb-choir", 0);
    assert!(v.rename_only);
    assert!(v.message.contains("No receiver"), "{}", v.message);
}

/// dstack #565 (the owner's ruling): a plan whose reason says the host
/// could not plan (unreachable, none, too many) offers only [Rename only]
/// and [Cancel], and says why.
#[test]
fn a_plan_without_the_host_offers_rename_only() {
    for reason in [
        "the host is unreachable: connection refused",
        "the bridge has no host to re-route receivers",
    ] {
        let r = row(
            Some(step(9, "nb-choir", StepState::Done, &[], Some(reason))),
            None,
        );
        let v = dialog_view(&planning(9, "nb-choir"), Some(&r), "nb-choir", 0);
        assert!(!v.reroute, "{reason}");
        assert!(v.rename_only, "{reason}");
        assert!(v.message.contains(reason), "{}", v.message);
        assert_eq!(v.close, "Cancel");
    }
}

/// A plan not answered yet, another plan's answer, a refusal or no
/// answer offers no rename.
#[test]
fn only_this_plan_s_answer_offers_a_rename() {
    let ours = planning(9, "nb-choir");
    let sending = row(
        Some(step(9, "nb-choir", StepState::Sending, &[], None)),
        None,
    );
    let v = dialog_view(&ours, Some(&sending), "nb-choir", 0);
    assert!(!v.reroute && !v.rename_only && !v.check);
    assert!(v.message.contains("Checking"), "{}", v.message);
    for other in [
        step(8, "nb-choir", StepState::Done, &["a"], None),
        step(9, "nb-other", StepState::Done, &["a"], None),
    ] {
        let v = dialog_view(&ours, Some(&row(Some(other), None)), "nb-choir", 0);
        assert!(!v.reroute && !v.rename_only, "{v:?}");
    }
    let v = dialog_view(&ours, Some(&row(None, None)), "nb-choir", 0);
    assert!(!v.reroute && !v.rename_only);
    for state in [StepState::Refused, StepState::NoAnswer] {
        let r = row(
            Some(step(9, "nb-choir", state, &[], Some("the name is taken"))),
            None,
        );
        let v = dialog_view(&ours, Some(&r), "nb-choir", 0);
        assert!(!v.reroute && !v.rename_only, "{state:?}");
        assert!(v.check && v.editable, "{state:?}: check again");
        assert!(v.message.contains("the name is taken"), "{}", v.message);
    }
    // The name changed after the plan: check it again.
    let done = row(
        Some(step(9, "nb-choir", StepState::Done, &["a"], None)),
        None,
    );
    let v = dialog_view(&ours, Some(&done), "nb-choirs", 0);
    assert!(!v.reroute && !v.rename_only && v.check);
}

/// The rename's answer: renamed (with what was re-routed), or why not; the
/// dialog then closes with "Close".
#[test]
fn the_rename_s_answer_shows() {
    let stage = Stage::Renaming {
        id: 9,
        name: "nb-choir".into(),
        reroute: true,
    };
    let mut done = step(9, "nb-choir", StepState::Done, &["choir-speakers"], None);
    done.reroute = true;
    done.name = Some("nb-choir".into());
    let v = dialog_view(&stage, Some(&row(None, Some(done.clone()))), "nb-choir", 0);
    assert!(
        v.message.starts_with("Renamed to \"nb-choir\""),
        "{}",
        v.message
    );
    assert_eq!(v.receivers, "choir-speakers");
    assert!(!v.check && !v.reroute && !v.rename_only && !v.editable);
    assert_eq!(v.close, "Close");
    let mut partial = done.clone();
    partial.names.clear();
    partial.reason = Some("the host is unreachable".into());
    let v = dialog_view(&stage, Some(&row(None, Some(partial))), "nb-choir", 0);
    assert!(
        v.message.contains("the host is unreachable"),
        "{}",
        v.message
    );
    let sending = Step {
        state: StepState::Sending,
        ..done.clone()
    };
    let v = dialog_view(&stage, Some(&row(None, Some(sending))), "nb-choir", 0);
    assert!(v.message.starts_with("Renaming"), "{}", v.message);
    assert_eq!(v.close, "Close");
    let refused = Step {
        state: StepState::Refused,
        reason: Some("renamed less than 5 s ago".into()),
        ..done.clone()
    };
    let v = dialog_view(&stage, Some(&row(None, Some(refused))), "nb-choir", 0);
    assert!(v.message.starts_with("Not renamed"), "{}", v.message);
    assert!(v.message.contains("5 s ago"));
    // Another rename's answer is not this one's.
    let other = Step {
        reroute: false,
        ..done
    };
    let v = dialog_view(&stage, Some(&row(None, Some(other))), "nb-choir", 0);
    assert!(v.message.starts_with("Renaming"), "{}", v.message);
}

/// The sender gone (stopped, or its status unreadable): nothing offered.
#[test]
fn a_gone_sender_offers_nothing() {
    for stage in [Stage::Edit, planning(9, "nb-choir")] {
        let v = dialog_view(&stage, None, "nb-choir", 0);
        assert!(!v.check && !v.reroute && !v.rename_only, "{stage:?}");
        assert!(v.message.contains("stopped"), "{}", v.message);
    }
}

/// What each button writes: a plan with a new id, a rename with the
/// plan's id and name; the re-route ONLY from [Rename and re-route] and
/// only when offered (the owner's ruling).
#[test]
fn only_the_reroute_button_writes_a_reroute() {
    let r = row(None, None);
    assert_eq!(
        choose(&Stage::Edit, Choice::Check, Some(&r), "nb-choir", 12, 0),
        Some((planning(12, "nb-choir"), "plan 12 nb-choir".to_string()))
    );
    assert_eq!(
        choose(&Stage::Edit, Choice::Check, Some(&r), "bad name", 12, 0),
        None
    );
    assert_eq!(
        choose(&Stage::Edit, Choice::Reroute, Some(&r), "nb-choir", 12, 0),
        None
    );
    assert_eq!(
        choose(
            &Stage::Edit,
            Choice::RenameOnly,
            Some(&r),
            "nb-choir",
            12,
            0
        ),
        None
    );
    let made = row(
        Some(step(12, "nb-choir", StepState::Done, &["a"], None)),
        None,
    );
    let stage = planning(12, "nb-choir");
    assert_eq!(
        choose(&stage, Choice::Reroute, Some(&made), "nb-choir", 13, 0),
        Some((
            Stage::Renaming {
                id: 12,
                name: "nb-choir".into(),
                reroute: true
            },
            "rename 12 nb-choir reroute".to_string()
        ))
    );
    assert_eq!(
        choose(&stage, Choice::RenameOnly, Some(&made), "nb-choir", 13, 0),
        Some((
            Stage::Renaming {
                id: 12,
                name: "nb-choir".into(),
                reroute: false
            },
            "rename 12 nb-choir".to_string()
        ))
    );
    // A plan the host could not make: the re-route is never written.
    let down = row(
        Some(step(
            12,
            "nb-choir",
            StepState::Done,
            &[],
            Some("the host is unreachable"),
        )),
        None,
    );
    assert_eq!(
        choose(&stage, Choice::Reroute, Some(&down), "nb-choir", 13, 0),
        None
    );
    assert_eq!(
        choose(&stage, Choice::RenameOnly, Some(&down), "nb-choir", 13, 0).map(|(_, w)| w),
        Some("rename 12 nb-choir".to_string())
    );
    // Not answered yet: nothing.
    let sending = row(
        Some(step(12, "nb-choir", StepState::Sending, &[], None)),
        None,
    );
    assert_eq!(
        choose(
            &stage,
            Choice::RenameOnly,
            Some(&sending),
            "nb-choir",
            13,
            0
        ),
        None
    );
    // A check again after a refusal takes a new id.
    let refused = row(
        Some(step(12, "nb-choir", StepState::Refused, &[], Some("taken"))),
        None,
    );
    assert_eq!(
        choose(&stage, Choice::Check, Some(&refused), "nb-choir2", 13, 0),
        Some((planning(13, "nb-choir2"), "plan 13 nb-choir2".to_string()))
    );
    // After the rename: nothing more.
    let renaming = Stage::Renaming {
        id: 12,
        name: "nb-choir".into(),
        reroute: false,
    };
    for c in [Choice::Check, Choice::Reroute, Choice::RenameOnly] {
        assert_eq!(choose(&renaming, c, Some(&made), "nb-choir", 13, 0), None);
    }
    // The sender gone: nothing.
    assert_eq!(
        choose(&Stage::Edit, Choice::Check, None, "nb-choir", 12, 0),
        None
    );
}

/// A new plan's id is past every id used and shown, never under the seed.
#[test]
fn a_new_plan_takes_an_id_never_used() {
    assert_eq!(next_id(None, None, 1000), 1000);
    assert_eq!(next_id(Some(1000), None, 1000), 1001);
    assert_eq!(next_id(Some(5), None, 1000), 1000);
    let shown = row(
        Some(step(2000, "a", StepState::Done, &[], None)),
        Some(step(1500, "a", StepState::Done, &[], None)),
    );
    assert_eq!(next_id(Some(1000), Some(&shown), 1000), 2001);
    let later = row(
        Some(step(10, "a", StepState::Done, &[], None)),
        Some(step(3000, "a", StepState::Done, &[], None)),
    );
    assert_eq!(next_id(None, Some(&later), 1000), 3001);
    assert_eq!(next_id(Some(u32::MAX), None, 0), 0, "wraps");
}

/// The review's finding: the plan's message counts every receiver a
/// re-route moves (the list may need scrolling), and the rename's answer
/// says exactly what was re-routed.
#[test]
fn the_messages_count_what_a_re_route_moves() {
    let names: Vec<String> = (1..=16).map(|i| format!("rx-{i}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let r = row(
        Some(step(9, "nb-choir", StepState::Done, &refs, None)),
        None,
    );
    let v = dialog_view(&planning(9, "nb-choir"), Some(&r), "nb-choir", 0);
    assert!(v.message.contains("these 16 receivers"), "{}", v.message);
    assert_eq!(v.receivers.lines().count(), 16);
    let one = row(
        Some(step(9, "nb-choir", StepState::Done, &["a"], None)),
        None,
    );
    let v = dialog_view(&planning(9, "nb-choir"), Some(&one), "nb-choir", 0);
    assert!(
        v.message.contains("re-route this receiver to"),
        "{}",
        v.message
    );
    let answer = |reroute: bool, names: &[&str]| {
        let mut s = step(9, "nb-choir", StepState::Done, names, None);
        s.reroute = reroute;
        s.name = Some("nb-choir".into());
        let stage = Stage::Renaming {
            id: 9,
            name: "nb-choir".into(),
            reroute,
        };
        dialog_view(&stage, Some(&row(None, Some(s))), "nb-choir", 0).message
    };
    assert_eq!(
        answer(true, &["a", "b"]),
        "Renamed to \"nb-choir\". Re-routed 2 receivers:"
    );
    assert_eq!(
        answer(true, &[]),
        "Renamed to \"nb-choir\". No receiver was re-routed."
    );
    assert_eq!(
        answer(false, &[]),
        "Renamed to \"nb-choir\". No receiver was re-routed (rename only)."
    );
}

/// The review's finding: a request dsend never shows (an older dsend, one
/// starting) is said so after `TAKE_MS`, and the name can be checked
/// again; before it the dialog waits.
#[test]
fn a_request_dsend_did_not_take_is_said_so() {
    let stage = planning(9, "nb-choir");
    let r = row(None, None);
    let v = dialog_view(&stage, Some(&r), "nb-choir", TAKE_MS);
    assert!(v.message.starts_with("Checking"), "{}", v.message);
    assert!(!v.check);
    let v = dialog_view(&stage, Some(&r), "nb-choir", TAKE_MS + 1);
    assert!(v.message.contains("did not take"), "{}", v.message);
    assert!(v.check && v.editable && !v.reroute && !v.rename_only);
    // An answer of this plan wins over the wait.
    let planned = row(
        Some(step(9, "nb-choir", StepState::Done, &["a"], None)),
        None,
    );
    assert!(dialog_view(&stage, Some(&planned), "nb-choir", 60_000).reroute);
    let renaming = Stage::Renaming {
        id: 9,
        name: "nb-choir".into(),
        reroute: true,
    };
    assert!(
        dialog_view(&renaming, Some(&r), "nb-choir", TAKE_MS)
            .message
            .starts_with("Renaming")
    );
    assert!(
        dialog_view(&renaming, Some(&r), "nb-choir", TAKE_MS + 1)
            .message
            .contains("did not take")
    );
    const _: () = assert!(TAKE_MS == 5_000);
}
