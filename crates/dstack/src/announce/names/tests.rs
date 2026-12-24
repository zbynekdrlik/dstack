// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #680: the list of renamed records and what it logs.

use super::*;
use crate::test_log::{capture_at, capture_warnings, undecided};
use mdns_sd::RRType;

pub(crate) fn changed(original: &str, now: &str, ty: RRType) -> NameEvent {
    NameEvent::Changed {
        original: original.into(),
        now: now.into(),
        ty,
        ours: "ours".into(),
        theirs: "theirs".into(),
        from: "192.0.2.7:5353".parse().unwrap(),
    }
}

fn renamed(record: &str, now: &str) -> Renamed {
    Renamed {
        record: record.into(),
        now: now.into(),
        by: "192.0.2.7:5353 (SRV theirs)".into(),
    }
}

#[test]
fn a_change_is_told_once_with_who_holds_the_name() {
    undecided();
    let n = Names::default();
    assert_eq!(n.all(), []);
    let log = capture_warnings(|| n.on(changed("A._x", "A (2)._x", RRType::SRV)));
    for part in ["A._x", "A (2)._x", "192.0.2.7:5353", "theirs"] {
        assert!(log.contains(part), "{part}: {log}");
    }
    // The same clash's TXT record says nothing new.
    let log = capture_warnings(|| n.on(changed("A._x", "A (2)._x", RRType::TXT)));
    assert_eq!(log, "");
    assert_eq!(n.all(), [renamed("A._x", "A (2)._x")]);
    let log = capture_warnings(|| n.on(changed("A._x", "A (3)._x", RRType::SRV)));
    assert!(log.contains("A (3)._x"), "{log}");
    assert_eq!(n.all(), [renamed("A._x", "A (3)._x")]);
}

#[test]
fn a_long_txt_record_is_told_by_its_start() {
    undecided();
    let n = Names::default();
    let mut event = changed("A", "A (2)", RRType::TXT);
    if let NameEvent::Changed { theirs, .. } = &mut event {
        *theirs = "é".repeat(4000);
    }
    n.on(event);
    let by = format!("192.0.2.7:5353 (TXT {})", "é".repeat(120));
    assert_eq!(n.all()[0].by, by);
}

#[test]
fn a_withdrawn_record_leaves_the_list() {
    undecided();
    let n = Names::default();
    let forgotten = |o: &str| NameEvent::Forgotten { original: o.into() };
    n.on(changed("A", "A (2)", RRType::SRV));
    n.on(changed("b", "b-2", RRType::SRV));
    let log = capture_at(tracing::Level::INFO, || n.on(forgotten("A")));
    assert!(log.contains("its own name again"), "{log}");
    assert_eq!(n.all(), [renamed("b", "b-2")]);
    let log = capture_at(tracing::Level::INFO, || n.on(forgotten("A")));
    assert_eq!(log, "", "none was left");
}

#[test]
fn a_link_s_records_are_found_by_their_lower_case_names() {
    undecided();
    let n = Names::default();
    n.on(changed("TX 1@A", "TX 1@A (2)", RRType::SRV));
    n.on(changed("other", "other-2", RRType::SRV));
    assert_eq!(
        n.among(|name| name == "tx 1@a"),
        [renamed("TX 1@A", "TX 1@A (2)")]
    );
    assert_eq!(n.among(|_| false), []);
}

#[test]
fn a_hub_s_list_replaces_the_link_s_and_tells_only_what_is_new() {
    undecided();
    let n = Names::default();
    let (a, b) = (renamed("A", "A (2)"), renamed("B", "B (2)"));
    let log = capture_warnings(|| n.replace(vec![a.clone()]));
    assert!(log.contains("A (2)"), "{log}");
    let log = capture_warnings(|| n.replace(vec![a.clone(), b.clone()]));
    assert!(log.contains("B (2)") && !log.contains("A (2)"), "{log}");
    assert_eq!(n.all(), [a.clone(), b]);
    let log = capture_warnings(|| n.replace(vec![a.clone()]));
    assert_eq!(log, "");
    assert_eq!(n.all(), [a]);
    n.replace(Vec::new());
    assert_eq!(n.all(), []);
}
