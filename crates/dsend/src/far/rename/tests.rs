// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

use dstack_far::rename::{ASK_EVERY_NS, ASK_TIMEOUT_NS, NOT_A_NAME};

const S: i64 = 1_000_000_000;

fn ok(id: u32, name: &str) -> RenameResult {
    RenameResult {
        id,
        ok: true,
        name: name.to_string(),
        reason: None,
    }
}

fn state(r: &Renamer) -> Option<RenameState> {
    r.shown().map(|s| s.state.clone())
}

/// dstack #543: a good request is sent at once, again at each 1 s wake,
/// and its answer ends it.
#[test]
fn a_request_is_sent_until_its_answer_comes() {
    let mut r = Renamer::default();
    assert_eq!(r.shown(), None);
    assert_eq!(r.follow(0, None), Follow::Nothing, "nothing in flight");
    assert_eq!(
        r.take("rename 7 choir\n", 10 * S),
        Took::Asked {
            id: 7,
            name: "choir".into(),
            replaced: None
        }
    );
    assert_eq!(state(&r), Some(RenameState::Sending));
    assert_eq!(
        r.shown().map(|s| (s.id, s.asked.as_str())),
        Some((7, "choir"))
    );
    assert_eq!(
        r.follow(10 * S, None),
        Follow::Send {
            id: 7,
            name: "choir".into(),
            first: true
        }
    );
    assert_eq!(r.follow(10 * S + ASK_EVERY_NS - 1, None), Follow::Nothing);
    // dsend's wake is 1 s: every wake sends again.
    assert_eq!(
        r.follow(11 * S, Some(&ok(6, "old"))),
        Follow::Send {
            id: 7,
            name: "choir".into(),
            first: false
        }
    );
    assert_eq!(
        r.follow(12 * S, Some(&ok(7, "choir"))),
        Follow::Answered(ok(7, "choir"))
    );
    assert_eq!(
        state(&r),
        Some(RenameState::Renamed {
            name: "choir".into()
        })
    );
    // Done: nothing more is sent, the answer stays shown.
    assert_eq!(r.follow(13 * S, Some(&ok(7, "choir"))), Follow::Nothing);
    assert!(matches!(state(&r), Some(RenameState::Renamed { .. })));
}

#[test]
fn a_request_with_no_answer_is_given_up_and_shown_so() {
    let mut r = Renamer::default();
    r.take("rename 7 choir", 0);
    for k in 0..20 {
        assert!(matches!(r.follow(k * S, None), Follow::Send { .. }), "{k}");
    }
    assert_eq!(
        r.follow(ASK_TIMEOUT_NS, None),
        Follow::GaveUp {
            id: 7,
            name: "choir".into(),
            sends: 20
        }
    );
    assert_eq!(state(&r), Some(RenameState::NoAnswer));
    assert_eq!(r.follow(ASK_TIMEOUT_NS + S, None), Follow::Nothing);
}

#[test]
fn a_newer_request_replaces_the_one_in_flight() {
    let mut r = Renamer::default();
    r.take("rename 7 choir", 0);
    r.follow(0, None);
    assert_eq!(
        r.take("rename 8 band", S),
        Took::Asked {
            id: 8,
            name: "band".into(),
            replaced: Some((7, "choir".into()))
        }
    );
    // The old one's answer is not the new one's.
    assert_eq!(
        r.follow(S, Some(&ok(7, "choir"))),
        Follow::Send {
            id: 8,
            name: "band".into(),
            first: true
        }
    );
}

#[test]
fn a_bad_name_is_refused_here_and_never_sent() {
    let mut r = Renamer::default();
    r.take("rename 7 choir", 0);
    assert_eq!(
        r.take("rename 8 -bad", S),
        Took::Refused {
            id: 8,
            why: NOT_A_NAME.into(),
            replaced: Some((7, "choir".into()))
        }
    );
    assert_eq!(
        r.shown().cloned(),
        Some(RenameShown {
            id: 8,
            asked: "-bad".into(),
            state: RenameState::Refused {
                name: None,
                reason: NOT_A_NAME.into()
            }
        })
    );
    assert_eq!(r.follow(2 * S, None), Follow::Nothing);
}

/// A request whose words are wrong but whose id reads is refused under
/// that id (dtray's dialog waits for its id); one with no id changes
/// nothing.
#[test]
fn words_that_are_no_request_are_refused_under_their_id_if_any() {
    let mut r = Renamer::default();
    r.take("rename 7 choir", 0);
    let Took::Refused { id, why, replaced } = r.take("rename 9 a b", S) else {
        panic!("refused");
    };
    assert_eq!((id, replaced), (9, Some((7, "choir".into()))));
    assert!(why.contains("rename 9 a b"), "{why}");
    assert_eq!(
        r.shown().map(|s| (s.id, s.asked.as_str())),
        Some((9, "a b"))
    );
    assert!(matches!(state(&r), Some(RenameState::Refused { .. })));
    for no_id in ["rename x choir", "output 1 x", "", "rename"] {
        let before = r.shown().cloned();
        assert!(
            matches!(r.take(no_id, 2 * S), Took::NoRequest(_)),
            "{no_id:?}"
        );
        assert_eq!(r.shown().cloned(), before, "{no_id:?}");
    }
    // An id alone is refused under it.
    assert!(matches!(
        r.take("rename 10", 3 * S),
        Took::Refused { id: 10, .. }
    ));
}
