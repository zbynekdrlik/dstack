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
