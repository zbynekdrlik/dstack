// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

use crate::model::Colour;
use crate::panel::{Row, SignIn};

fn texts(all: &[(usize, &str)]) -> Vec<(usize, String)> {
    all.iter().map(|(id, t)| (*id, t.to_string())).collect()
}

fn row(name: &str, colour: Colour) -> Row {
    Row {
        name: name.to_string(),
        colour,
        line: "sync, 2 RX".to_string(),
        output: None,
        pick: None,
        latency: None,
        settings: false,
        rename: None,
    }
}

fn content(colour: Colour, rows: Vec<Row>) -> Content {
    Content {
        colour,
        summary: "dstack: 2 devices".to_string(),
        version: "dtray v0.6.270".to_string(),
        empty: None,
        rows,
        switches: Vec::new(),
        switch_error: None,
        footer_settings: false,
        hub: crate::hub::Shown::default(),
        sign_in: SignIn {
            checked: true,
            enabled: true,
            note: None,
        },
    }
}

#[test]
fn an_unchanged_status_sets_no_text() {
    // The owner's open panel (8.12.2026): the same status a second later.
    let shown = texts(&[
        (1, "\u{25CF} dstack: 2 devices"),
        (2, "dtray v0.6.269"),
        (100, "\u{25CF} nb-dsend  \u{2014}  OK"),
        (101, "far to dsg, capturing"),
        (3, ""),
    ]);
    assert_eq!(texts_to_set(&shown, &shown.clone()), Vec::new());
}

#[test]
fn only_the_texts_that_changed_are_set() {
    let was = texts(&[
        (1, "header"),
        (100, "a line"),
        (101, "volume -6.0 dB"),
        (3, ""),
    ]);
    let now = texts(&[
        (1, "header"),
        (100, "a new line"),
        (101, "volume -6.0 dB"),
        (3, "an error"),
    ]);
    assert_eq!(
        texts_to_set(&was, &now),
        vec![(100, "a new line"), (3, "an error")]
    );
}

#[test]
fn a_text_the_panel_does_not_show_yet_is_set() {
    // Ids are compared by id, never by place: a list in another order
    // with the same texts sets nothing, a new id is set.
    let was = texts(&[(1, "header"), (100, "a line")]);
    let now = texts(&[(100, "a line"), (1, "header"), (7, "")]);
    assert_eq!(texts_to_set(&was, &now), vec![(7, "")]);
}

#[test]
fn a_text_that_moved_to_another_id_is_set_on_both() {
    // Two rows' lines swapped (a row order changed): each id's text
    // changed, though both texts were shown.
    let was = texts(&[(100, "x"), (101, "y")]);
    let now = texts(&[(100, "y"), (101, "x")]);
    assert_eq!(texts_to_set(&was, &now), vec![(100, "y"), (101, "x")]);
}

#[test]
fn a_refresh_after_nothing_shown_sets_every_text() {
    let now = texts(&[(1, "header"), (2, "")]);
    assert_eq!(texts_to_set(&[], &now), vec![(1, "header"), (2, "")]);
}

#[test]
fn the_same_colours_are_no_change() {
    let was = content(
        Colour::Green,
        vec![row("a", Colour::Green), row("b", Colour::Orange)],
    );
    let mut now = was.clone();
    now.summary = "dstack: 2 devices, one late".to_string();
    now.rows[0].line = "another line".to_string();
    assert!(!colours_changed(&was, &now));
}

#[test]
fn the_header_s_colour_is_a_change() {
    let was = content(Colour::Green, vec![row("a", Colour::Green)]);
    let now = content(Colour::Red, vec![row("a", Colour::Green)]);
    assert!(colours_changed(&was, &now));
}

#[test]
fn a_row_s_colour_is_a_change() {
    let was = content(
        Colour::Orange,
        vec![row("a", Colour::Green), row("b", Colour::Orange)],
    );
    let now = content(
        Colour::Orange,
        vec![row("a", Colour::Green), row("b", Colour::Red)],
    );
    assert!(colours_changed(&was, &now));
}

#[test]
fn a_row_added_or_gone_is_a_change() {
    let one = content(Colour::Green, vec![row("a", Colour::Green)]);
    let two = content(
        Colour::Green,
        vec![row("a", Colour::Green), row("b", Colour::Green)],
    );
    assert!(colours_changed(&one, &two));
    assert!(colours_changed(&two, &one));
}

#[test]
fn an_unchanged_status_plans_nothing() {
    let shown = content(Colour::Green, vec![row("a", Colour::Green)]);
    let t = texts(&[(1, "header"), (100, "a line")]);
    assert_eq!(
        plan(false, &shown, &shown.clone(), &t, &t.clone()),
        Plan {
            texts: Vec::new(),
            layout: false,
            recolour: false,
        }
    );
}

#[test]
fn a_changed_text_is_set_and_laid_out() {
    let shown = content(Colour::Green, vec![row("a", Colour::Green)]);
    let was = texts(&[(1, "header"), (100, "a line")]);
    let now = texts(&[(1, "header"), (100, "a longer line that wraps")]);
    assert_eq!(
        plan(false, &shown, &shown.clone(), &was, &now),
        Plan {
            texts: vec![(100, "a longer line that wraps")],
            layout: true,
            recolour: false,
        }
    );
}

#[test]
fn a_colour_alone_repaints_without_a_layout() {
    let was = content(Colour::Green, vec![row("a", Colour::Green)]);
    let now = content(Colour::Red, vec![row("a", Colour::Green)]);
    let t = texts(&[(1, "header")]);
    assert_eq!(
        plan(false, &was, &now, &t, &t.clone()),
        Plan {
            texts: Vec::new(),
            layout: false,
            recolour: true,
        }
    );
}

#[test]
fn a_rebuild_is_laid_out_and_sets_no_text() {
    // The new controls were made with their texts and paint anyway.
    let was = content(Colour::Green, vec![row("a", Colour::Green)]);
    let now = content(Colour::Red, vec![row("b", Colour::Red)]);
    let (old, new) = (texts(&[(1, "x")]), texts(&[(1, "y")]));
    assert_eq!(
        plan(true, &was, &now, &old, &new),
        Plan {
            texts: Vec::new(),
            layout: true,
            recolour: false,
        }
    );
}

#[test]
fn a_picker_is_set_only_to_another_item() {
    // CB_GETCURSEL answers -1 (CB_ERR) for no selection.
    assert!(!selection_differs(2, Some(2)));
    assert!(!selection_differs(-1, None));
    assert!(selection_differs(1, Some(2)));
    assert!(selection_differs(3, Some(2)));
    assert!(selection_differs(-1, Some(0)));
    assert!(selection_differs(0, None));
    assert!(selection_differs(-2, None));
}
