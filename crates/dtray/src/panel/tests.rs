// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

use crate::model::Tracker;
use std::path::PathBuf;

fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

fn inside(p: &Placement, work: Rect) -> bool {
    p.rect.left >= work.left
        && p.rect.top >= work.top
        && p.rect.right <= work.right
        && p.rect.bottom <= work.bottom
}

#[test]
fn a_bottom_taskbar_puts_the_panel_above_the_icon_its_right_edge_at_the_icon_s() {
    // The FOH notebook: 1920x1200 at 125 %, a taskbar 30 px high.
    let work = r(0, 0, 1920, 1170);
    let icon = r(1360, 1135, 1384, 1165);
    let p = place(work, icon, 600, 400, 8);
    assert_eq!(p.rect, r(784, 727, 1384, 1127));
    assert!(!p.scroll);
    assert!(inside(&p, work));
}

#[test]
fn a_small_work_area_caps_the_height_and_scrolls() {
    let work = r(0, 0, 800, 300);
    let icon = r(700, 305, 724, 329);
    let p = place(work, icon, 600, 900, 8);
    assert_eq!(p.rect, r(124, 0, 724, 300));
    assert!(p.scroll);
    assert!(inside(&p, work));
    // Exactly the work area's height: no scroll; one pixel more scrolls.
    assert!(!place(work, icon, 600, 300, 8).scroll);
    assert!(place(work, icon, 600, 301, 8).scroll);
}

#[test]
fn a_panel_wider_than_the_work_area_takes_its_width() {
    let work = r(0, 0, 640, 480);
    let p = place(work, r(600, 485, 624, 509), 1000, 200, 8);
    assert_eq!(p.rect.left, 0);
    assert_eq!(p.rect.width(), 640);
    assert!(inside(&p, work));
}

#[test]
fn an_icon_at_the_left_edge_keeps_the_panel_inside() {
    let work = r(0, 0, 1920, 1170);
    let p = place(work, r(10, 1135, 34, 1165), 600, 400, 8);
    assert_eq!(p.rect.left, 0);
    assert_eq!(p.rect.right, 600);
    assert!(inside(&p, work));
}

#[test]
fn a_taskbar_at_the_side_puts_the_panel_beside_it() {
    // Right: the panel left of the taskbar, its bottom at the icon's.
    let work = r(0, 0, 1860, 1200);
    let p = place(work, r(1880, 1100, 1904, 1124), 400, 300, 8);
    assert_eq!(p.rect, r(1460, 824, 1860, 1124));
    // An icon near the top: the panel moved down into the work area.
    let p = place(work, r(1880, 10, 1904, 34), 400, 300, 8);
    assert_eq!(p.rect.top, 0);
    assert!(inside(&p, work));
    // Left.
    let work = r(60, 0, 1920, 1200);
    let p = place(work, r(18, 1100, 42, 1124), 400, 300, 8);
    assert_eq!(p.rect, r(60, 824, 460, 1124));
}

#[test]
fn an_icon_at_the_work_area_s_edge_keeps_the_gap() {
    // A right taskbar whose icon starts right at the work area's edge: the
    // panel keeps its gap left of the icon (no clamp involved).
    let p = place(r(0, 0, 1860, 1200), r(1860, 1100, 1884, 1124), 400, 300, 8);
    assert_eq!(p.rect, r(1452, 824, 1852, 1124));
    // Left: the mirror.
    let p = place(r(60, 0, 1920, 1200), r(36, 1100, 60, 1124), 400, 300, 8);
    assert_eq!(p.rect, r(68, 824, 468, 1124));
}

#[test]
fn the_room_above_is_counted_from_the_work_area_s_top() {
    // Above: 400 px, below: 580 px, so below. Counted from 0 instead of
    // the work area's top (500), above would look larger.
    let p = place(r(0, 500, 1000, 1500), r(500, 900, 520, 920), 100, 100, 0);
    assert_eq!(p.rect.top, 920);
}

#[test]
fn a_top_taskbar_puts_the_panel_below_the_icon() {
    let work = r(0, 40, 1920, 1200);
    let p = place(work, r(1800, 8, 1824, 32), 400, 300, 8);
    assert_eq!(p.rect, r(1424, 40, 1824, 340));
}

#[test]
fn an_icon_inside_the_work_area_picks_the_larger_side() {
    // An auto-hidden taskbar or the overflow flyout: the icon is inside.
    let work = r(0, 0, 1920, 1200);
    let low = place(work, r(1000, 1100, 1024, 1124), 400, 300, 8);
    assert_eq!(low.rect.bottom, 1092, "above the icon");
    let high = place(work, r(1000, 100, 1024, 124), 400, 300, 8);
    assert_eq!(high.rect.top, 132, "below the icon");
    // Equal room: above.
    let mid = place(r(0, 0, 1000, 1000), r(500, 480, 520, 520), 100, 100, 0);
    assert_eq!(mid.rect.bottom, 480);
}

#[test]
fn a_second_monitor_s_work_area_holds_the_panel() {
    // The tray on a monitor right of the primary, at a negative or offset
    // origin: the panel never strays onto the other monitor.
    let work = r(1920, 0, 3840, 1040);
    let p = place(work, r(1925, 1045, 1949, 1075), 500, 2000, 8);
    assert!(inside(&p, work));
    assert_eq!(p.rect.left, 1920);
    assert!(p.scroll);
    let work = r(-1280, -200, 0, 824);
    let p = place(work, r(-40, 830, -16, 854), 500, 300, 8);
    assert!(inside(&p, work));
    assert_eq!(p.rect, r(-516, 522, -16, 822));
}

#[test]
fn an_empty_work_area_gives_a_one_pixel_window_not_a_panic() {
    let work = r(0, 0, 0, 0);
    let p = place(work, r(0, 0, 0, 0), 400, 300, 8);
    assert_eq!(p.rect, r(0, 0, 1, 1), "at the work area's corner");
    assert!(p.scroll);
}

#[test]
fn dips_scale_with_the_monitor_s_dpi() {
    assert_eq!(scaled(10, 96), 10);
    assert_eq!(scaled(100, 120), 125);
    assert_eq!(scaled(1, 144), 2, "1.5 rounds up");
    assert_eq!(scaled(3, 120), 4, "3.75");
    assert_eq!(scaled(5, 115), 6, "5.99");
    assert_eq!(scaled(5, 105), 5, "5.47");
    assert_eq!(scaled(-8, 120), -10);
    assert_eq!(scaled(i32::MAX, 960), i32::MAX);
}

fn dlisten(app: &str) -> String {
    format!(
        r#"{{"clock":{{"ready":1,"source":"dsync"}},"channels":[{{"status":{RECEIVING}}}],"app":{app}}}"#,
        RECEIVING = 0x0101_0009
    )
}

const OUTPUTS: &str = r#"["Speakers (Realtek(R) Audio)","Headphones (Realtek(R) Audio)"]"#;

#[test]
fn a_listening_app_plays_on_its_output_and_the_picker_selects_it() {
    let s = dlisten(&format!(
        r#"{{"line":"x","state":"ok","outputs":{OUTPUTS},"output":1,"pinned":"Headphones"}}"#
    ));
    let o = output_row(&s).unwrap();
    assert_eq!(o.plays, "Plays on: Headphones (Realtek(R) Audio)");
    assert_eq!(o.warning, None, "the --output one");
    assert_eq!(o.choices.len(), 2);
    assert_eq!(o.selected, Some(1));
    // Any case, exact name too.
    let s = dlisten(&format!(
        r#"{{"outputs":{OUTPUTS},"output":0,"pinned":"speakers (realtek(r) audio)"}}"#
    ));
    assert_eq!(output_row(&s).unwrap().warning, None);
}

#[test]
fn another_output_than_the_pinned_one_is_a_warning() {
    // dtray's pick moved the run to the speakers; --output still names
    // the headphones (the 26.11.2026 service's case, by hand).
    let s = dlisten(&format!(
        r#"{{"outputs":{OUTPUTS},"output":0,"pinned":"Headphones"}}"#
    ));
    let o = output_row(&s).unwrap();
    assert_eq!(o.plays, "Plays on: Speakers (Realtek(R) Audio)");
    assert_eq!(
        o.warning.as_deref(),
        Some("Not the --output \"Headphones\" output: a restart plays on \"Headphones\" again")
    );
    assert_eq!(o.selected, Some(0));
    // Names past the shown length are compared whole: the --output text
    // past the 64th character of a long endpoint name is still its own.
    let long = format!("{} Headphones", "x".repeat(70));
    let s = dlisten(&format!(
        r#"{{"outputs":["{long}"],"output":0,"pinned":"Headphones"}}"#
    ));
    let o = output_row(&s).unwrap();
    assert_eq!(o.warning, None);
    assert_eq!(o.plays, format!("Plays on: {}", "x".repeat(64)));
    // No --output: whatever plays is the run's own pick.
    let s = dlisten(&format!(r#"{{"outputs":{OUTPUTS},"output":0}}"#));
    assert_eq!(output_row(&s).unwrap().warning, None);
}

#[test]
fn a_run_that_plays_nothing_says_so() {
    let s = dlisten(
        r#"{"outputs":["Speakers (Realtek(R) Audio)"],"waiting_for":"Headphones","pinned":"Headphones"}"#,
    );
    let o = output_row(&s).unwrap();
    assert_eq!(o.plays, "Plays on: nothing");
    assert_eq!(
        o.warning.as_deref(),
        Some(
            "Plays nothing: no output holding \"Headphones\" (its --output) is there; \
             it plays as soon as one comes"
        )
    );
    assert_eq!(o.selected, None);
    assert_eq!(o.choices.len(), 1, "a pick still works while it waits");
    // Waiting for an output picked in dtray (dlisten names the run after
    // it until the next start): never called the --output one.
    let s = dlisten(
        r#"{"outputs":["Speakers (Realtek(R) Audio)"],"waiting_for":"USB DAC","pinned":"Headphones"}"#,
    );
    assert_eq!(
        output_row(&s).unwrap().warning.as_deref(),
        Some(
            "Plays nothing: the output \"USB DAC\" chosen in dtray is not there; it plays \
             as soon as it comes (a restart plays on \"Headphones\")"
        )
    );
    let s = dlisten(r#"{"outputs":[],"waiting_for":"USB DAC"}"#);
    assert_eq!(
        output_row(&s).unwrap().warning.as_deref(),
        Some(
            "Plays nothing: the output \"USB DAC\" chosen in dtray is not there; it plays as soon as it comes"
        )
    );
    // Neither an output nor a wait: nothing is open.
    let s = dlisten(&format!(r#"{{"outputs":{OUTPUTS}}}"#));
    let o = output_row(&s).unwrap();
    assert_eq!(o.plays, "Plays on: nothing");
    assert_eq!(
        o.warning.as_deref(),
        Some("Plays nothing: no output is open")
    );
    // An index past the list: nothing named, nothing selected.
    let s = dlisten(&format!(r#"{{"outputs":{OUTPUTS},"output":7}}"#));
    let o = output_row(&s).unwrap();
    assert_eq!(o.plays, "Plays on: nothing");
    assert_eq!(o.selected, None);
    // An empty pinned or waiting text counts as none.
    let s = dlisten(&format!(
        r#"{{"outputs":{OUTPUTS},"output":0,"pinned":"","waiting_for":""}}"#
    ));
    assert_eq!(output_row(&s).unwrap().warning, None);
}

#[test]
fn a_device_without_outputs_has_no_output_part() {
    assert_eq!(output_row(&dlisten(r#"{"line":"x"}"#)), None);
    assert_eq!(output_row(&dlisten(r#"{"outputs":"Speakers"}"#)), None);
    assert_eq!(output_row(r#"{"clock":{"ready":1}}"#), None);
    assert_eq!(output_row("not json"), None);
    // An empty list is still an app with outputs: it plays nothing.
    assert!(output_row(&dlisten(r#"{"outputs":[]}"#)).is_some());
}

#[test]
fn the_rows_follow_the_readings_then_the_missing_devices() {
    let readings: Vec<Reading> = vec![
        (
            "MBC-dlisten".into(),
            Ok(dlisten(&format!(
                r#"{{"line":"Headphones","state":"ok","outputs":{OUTPUTS},"output":1}}"#
            ))),
        ),
        ("gone".into(), Err("no answer".into())),
    ];
    let expected = vec!["MBC-dlisten".to_string(), "Stopped one".to_string()];
    let view = Tracker::default().update_with(&readings, &expected);
    let rows = super::rows(&readings, &view, &[]);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].name, "MBC-dlisten");
    assert_eq!(rows[0].colour, Colour::Green);
    assert!(
        rows[0]
            .line
            .starts_with("clock dsync ready; RX 1/1 connected"),
        "{}",
        rows[0].line
    );
    assert_eq!(rows[0].output.as_ref().map(|o| o.selected), Some(Some(1)));
    assert_eq!(rows[1].name, "gone");
    assert_eq!(rows[1].colour, Colour::Red);
    assert_eq!(rows[1].line, "status unreadable (no answer)");
    assert_eq!(rows[1].output, None);
    assert_eq!(rows[2].name, "Stopped one");
    assert_eq!(rows[2].line, "expected, not running");
    assert_eq!(rows[2].colour, Colour::Red);
    assert_eq!(
        shape(&rows),
        vec![
            (
                "MBC-dlisten".to_string(),
                Some(vec![
                    "Speakers (Realtek(R) Audio)".to_string(),
                    "Headphones (Realtek(R) Audio)".to_string()
                ])
            ),
            ("gone".to_string(), None),
            ("Stopped one".to_string(), None),
        ]
    );
}

#[test]
fn a_view_shorter_than_its_lines_colours_the_rest_red() {
    let view = View {
        colour: Colour::Red,
        tooltip: String::new(),
        lines: vec!["a: x".into()],
        whole: vec!["a: x".into()],
        colours: vec![],
    };
    let got = super::rows(&[], &view, &[]);
    assert_eq!(got[0].name, "a");
    assert_eq!(got[0].line, "x");
    assert_eq!(got[0].colour, Colour::Red);
    // A line with no name in front stays whole.
    let view = View {
        lines: vec!["odd".into()],
        whole: vec!["odd".into()],
        colours: vec![Colour::Green],
        ..view
    };
    let got = super::rows(&[], &view, &[]);
    assert_eq!((got[0].name.as_str(), got[0].line.as_str()), ("odd", "odd"));
}

#[test]
fn each_colour_has_its_word() {
    assert_eq!(colour_word(Colour::Grey), "no device");
    assert_eq!(colour_word(Colour::Green), "ok");
    assert_eq!(colour_word(Colour::Orange), "warning");
    assert_eq!(colour_word(Colour::Red), "error");
}

#[test]
fn the_scroll_stays_within_the_content() {
    assert_eq!(scroll_to(0, 40, 1000, 300), 40);
    assert_eq!(scroll_to(680, 40, 1000, 300), 700, "the last page");
    assert_eq!(scroll_to(700, 1, 1000, 300), 700);
    assert_eq!(scroll_to(10, -40, 1000, 300), 0);
    assert_eq!(scroll_to(0, 40, 300, 300), 0, "it fits: no scroll");
    assert_eq!(scroll_to(0, 40, 200, 300), 0);
    assert_eq!(scroll_to(699, 1, 1000, 300), 700);
    assert_eq!(scroll_to(i32::MAX, 1, i32::MAX, 0), i32::MAX);
}

/// dstack #507 (27.11.2026): the panel wraps a device's line, so its app
/// part is shown whole; only the menu cuts it (to `APP_LINE_MAX`).
#[test]
fn a_long_app_line_is_whole_in_the_panel() {
    let long = format!(
        "waiting for an output holding \"{}\" (--output)",
        "x".repeat(90)
    );
    let readings: Vec<Reading> = vec![(
        "MBC-dlisten".into(),
        Ok(dlisten(&format!(
            r#"{{"line":{},"state":"warn"}}"#,
            serde_json::to_string(&long).unwrap()
        ))),
    )];
    let view = Tracker::default().update(&readings);
    let rows = super::rows(&readings, &view, &[]);
    assert!(
        rows[0].line.ends_with(&format!("; {long}")),
        "{}",
        rows[0].line
    );
    // Control characters still read as spaces.
    let readings: Vec<Reading> = vec![("a".into(), Ok(dlisten(r#"{"line":"one\ntwo"}"#)))];
    let view = Tracker::default().update(&readings);
    assert!(
        super::rows(&readings, &view, &[])[0]
            .line
            .ends_with("; one two")
    );
}

/// dstack #507: the text wraps in the window's own width, so a work area
/// narrower than the panel narrows the text too and no line runs past
/// the window; never under 1 pixel.
#[test]
fn the_text_wraps_in_the_window_s_width() {
    // The FOH notebook at 125 %: 460 dips = 575 px, a 21 px bar, 2 px
    // borders, 15 px margins.
    let work = r(0, 0, 1920, 1170);
    assert_eq!(text_width(work, 575 + 23, 23, 15), 545);
    // A work area 400 px wide: the window takes 400, the text 400 - 23 - 30.
    let narrow = r(100, 0, 500, 600);
    assert_eq!(text_width(narrow, 575 + 23, 23, 15), 347);
    let p = place(narrow, r(470, 605, 494, 629), 575 + 23, 300, 8);
    assert_eq!(
        text_width(narrow, 575 + 23, 23, 15) + 23 + 30,
        p.rect.width()
    );
    // Exactly the work area's width, and one pixel less.
    assert_eq!(text_width(r(0, 0, 598, 600), 598, 23, 15), 545);
    assert_eq!(text_width(r(0, 0, 597, 600), 598, 23, 15), 544);
    // Nothing left: 1.
    assert_eq!(text_width(r(0, 0, 40, 600), 598, 23, 15), 1);
    assert_eq!(text_width(r(0, 0, 0, 0), 598, 23, 15), 1);
}

/// dstack #507: only the menu's line cuts the app part; the panel's keeps
/// it whole, and both carry the same device part before it.
#[test]
fn the_menu_cuts_the_app_part_the_panel_does_not() {
    let long = "y".repeat(200);
    let readings: Vec<Reading> =
        vec![("d".into(), Ok(dlisten(&format!(r#"{{"line":"{long}"}}"#))))];
    let view = Tracker::default().update(&readings);
    let menu = &view.lines[0];
    let whole = &view.whole[0];
    let cut = "y".repeat(crate::model::APP_LINE_MAX);
    assert!(menu.ends_with(&format!("; {cut}")), "{menu}");
    assert!(!menu.contains(&format!("{cut}y")), "{menu}");
    assert_eq!(whole, &menu.replace(&cut, &long));
}

/// dstack #543: a far dsend's row (the view's last) gets its picker and
/// the pick file it writes; a device's row has no pick file.
#[test]
fn a_far_sender_s_row_picks_through_its_file() {
    let readings: Vec<Reading> = vec![(
        "MBC-dlisten".into(),
        Ok(dlisten(&format!(
            r#"{{"line":"x","state":"ok","outputs":{OUTPUTS},"output":0}}"#
        ))),
    )];
    let status: serde_json::Value = serde_json::from_str(
        r#"{"outputs":["Speakers (Realtek(R) Audio)","Speakers (dsend)"],"output":1}"#,
    )
    .unwrap();
    let picker = output_part(&status);
    let far = vec![
        crate::far::Shown {
            line: "nb-dsend: far to b:7000; ok".into(),
            whole: "nb-dsend: far to b:7000; ok".into(),
            colour: Colour::Green,
            output: picker.clone(),
            pick: Some(PathBuf::from("/s/nb-dsend.far.pick")),
            rename: Some(crate::panel::rename::RenameRow {
                sender: "nb-dsend".into(),
                request: PathBuf::from("/s/nb-dsend.far.rename"),
                dante_name: None,
                plan: None,
                rename: None,
            }),
        },
        crate::far::Shown {
            line: "old-dsend: far sender stopped (9 s ago)".into(),
            whole: "old-dsend: far sender stopped (9 s ago)".into(),
            colour: Colour::Red,
            output: None,
            pick: None,
            rename: None,
        },
    ];
    let view = Tracker::default().update_all(&readings, &["gone".to_string()], &far);
    let rows = super::rows(&readings, &view, &far);
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].pick, None);
    assert!(rows[0].output.is_some());
    assert_eq!((&rows[1].output, &rows[1].pick), (&None, &None));
    assert_eq!(rows[2].name, "nb-dsend");
    assert_eq!(rows[2].line, "far to b:7000; ok");
    assert_eq!(rows[2].output, picker);
    assert_eq!(
        rows[2]
            .output
            .as_ref()
            .map(|o| (o.plays.as_str(), o.selected)),
        Some(("Plays on: Speakers (dsend)", Some(1)))
    );
    assert_eq!(rows[2].pick, Some(PathBuf::from("/s/nb-dsend.far.pick")));
    // dstack #565: the far row's rename part, the stopped one none.
    assert_eq!(
        rows[2].rename.as_ref().map(|r| r.request.clone()),
        Some(PathBuf::from("/s/nb-dsend.far.rename"))
    );
    assert_eq!(rows[3].rename, None);
    assert_eq!(rows[0].rename, None, "a device's row");
    assert_eq!(rows[3].name, "old-dsend");
    assert_eq!((&rows[3].output, &rows[3].pick), (&None, &None));
    // The picker's shape: the far row's outputs too.
    assert_eq!(
        shape(&rows)[2],
        (
            "nb-dsend".to_string(),
            Some(vec![
                "Speakers (Realtek(R) Audio)".to_string(),
                "Speakers (dsend)".to_string()
            ])
        )
    );
}

/// dstack #543 (review): a pick stays shown until the app reports it (a
/// far dsend's takes up to ~2 s), never longer than the hold.
#[test]
fn a_pick_stays_shown_until_the_app_reports_it() {
    assert_eq!(shown_selection(Some(0), None), (Some(0), false));
    assert_eq!(shown_selection(None, None), (None, false));
    assert_eq!(shown_selection(Some(0), Some((1, 0))), (Some(1), true));
    assert_eq!(
        shown_selection(Some(0), Some((1, PICK_HOLD_MS - 1))),
        (Some(1), true)
    );
    assert_eq!(
        shown_selection(Some(0), Some((1, PICK_HOLD_MS))),
        (Some(0), false),
        "the hold is over: what the app reports"
    );
    assert_eq!(shown_selection(Some(1), Some((1, 10))), (Some(1), false));
    assert_eq!(shown_selection(None, Some((2, 10))), (Some(2), true));
}

/// A view that holds no far line (built before the far senders were read)
/// never lends a far sender's picker, pick file or rename to a device's
/// row: only a row with no reading is a far row.
#[test]
fn a_device_row_never_takes_a_far_sender_s_parts() {
    let readings: Vec<Reading> = vec![(
        "MBC-dlisten".into(),
        Ok(dlisten(&format!(
            r#"{{"line":"x","state":"ok","outputs":{OUTPUTS},"output":0}}"#
        ))),
    )];
    let view = Tracker::default().update_with(&readings, &[]);
    let far = vec![crate::far::Shown {
        line: "nb-dsend: far to b:7000; ok".into(),
        whole: "nb-dsend: far to b:7000; ok".into(),
        colour: Colour::Green,
        output: None,
        pick: Some(PathBuf::from("/s/nb-dsend.far.pick")),
        rename: Some(crate::panel::rename::RenameRow {
            sender: "nb-dsend".into(),
            request: PathBuf::from("/s/nb-dsend.far.rename"),
            dante_name: None,
            plan: None,
            rename: None,
        }),
    }];
    let rows = super::rows(&readings, &view, &far);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].output.is_some(), "the device's own picker");
    assert_eq!((&rows[0].pick, &rows[0].rename), (&None, &None));
}

/// dstack #565 (the owner's call 3): dsend's row says what it CAPTURES in
/// Dante mode too (its app part holds `capturing`), as the far row does;
/// dlisten's says what it plays on.
#[test]
fn dsend_s_row_says_captures_in_dante_mode_too() {
    let dsend = dlisten(&format!(
        r#"{{"line":"x","state":"ok","capturing":true,"outputs":{OUTPUTS},"output":1}}"#
    ));
    let o = output_row(&dsend).unwrap();
    assert_eq!(o.plays, "Captures: Headphones (Realtek(R) Audio)");
    assert_eq!(o.warning, None);
    let none = dlisten(r#"{"line":"x","state":"warn","capturing":false,"outputs":["A"]}"#);
    let o = output_row(&none).unwrap();
    assert_eq!(o.plays, "Captures: nothing");
    assert_eq!(
        o.warning.as_deref(),
        Some("Captures nothing: no output is open")
    );
    // dlisten keeps its word.
    let plays = output_row(&dlisten(&format!(
        r#"{{"line":"x","state":"ok","outputs":{OUTPUTS},"output":0}}"#
    )))
    .unwrap();
    assert_eq!(plays.plays, "Plays on: Speakers (Realtek(R) Audio)");
}

/// dstack #565 (the owner's call 2): dsend's `volume` (level in dB and
/// mute) shows read only on its row, with where to change it; an app
/// without the key (dlisten, an older dsend) shows none.
#[test]
fn dsend_s_volume_shows_read_only_in_db_and_mute() {
    let v = |text: &str| serde_json::from_str::<Value>(text).unwrap();
    assert_eq!(
        volume_text(Some(&v(r#"{"db":-10.04,"muted":false}"#))).as_deref(),
        Some("Volume: -10.0 dB (the captured output's Windows volume; change it in Windows)")
    );
    assert_eq!(
        volume_text(Some(&v(r#"{"db":0,"muted":true}"#))).as_deref(),
        Some("Volume: muted (0.0 dB) (the captured output's Windows volume; change it in Windows)")
    );
    assert_eq!(volume_text(Some(&v("null"))), None, "not read yet");
    assert_eq!(volume_text(None), None);
    assert_eq!(
        volume_text(Some(&v(r#"{"muted":false}"#))),
        None,
        "no level"
    );
    assert_eq!(volume_text(Some(&v(r#"{"db":-3.0}"#))), None, "no mute");
    let dsend = dlisten(&format!(
        r#"{{"line":"x","state":"ok","capturing":true,"outputs":{OUTPUTS},"output":0,"volume":{{"db":-6.5,"muted":false}}}}"#
    ));
    assert_eq!(
        output_row(&dsend).unwrap().volume.as_deref(),
        Some("Volume: -6.5 dB (the captured output's Windows volume; change it in Windows)")
    );
    let old = dlisten(&format!(
        r#"{{"line":"x","state":"ok","capturing":true,"outputs":{OUTPUTS},"output":0}}"#
    ));
    assert_eq!(output_row(&old).unwrap().volume, None);
}
