// SPDX-License-Identifier: MIT OR Apache-2.0

use std::net::{Ipv4Addr, SocketAddrV4};

use dstack::arc::control::Settings;

use super::*;
use crate::menu::Known;
use crate::model::Tracker;
use crate::output::OutputChoice;
use crate::{hub, latency};

// Documentation addresses (RFC 5737) only.
const A: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 10), 4440);
const B: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 10), 4441);

fn status(app: &str) -> String {
    format!(
        r#"{{"clock":{{"ready":1,"source":"dsync"}},"channels":[{{"status":{RECEIVING}}}],"app":{app}}}"#,
        RECEIVING = 0x0101_0009
    )
}

fn settings(configured: u32) -> Settings {
    Settings {
        latency_min_ns: Some(1_000_000),
        latency_max_ns: Some(5_000_000),
        latency_configured_ns: Some(configured),
        ..Settings::default()
    }
}

fn shape(arc: SocketAddrV4, s: Option<Settings>) -> Shape {
    Shape {
        arc,
        choices: s.as_ref().map(latency::choices).unwrap_or_default(),
        outputs: Vec::<OutputChoice>::new(),
    }
}

fn not_on() -> SignIn {
    sign_in(false, false)
}

/// Two devices (a dlisten and a dasio instance's), an expected one not
/// running, and the switch file's items.
struct Fixture {
    readings: Vec<Reading>,
    view: View,
    shapes: Vec<Shape>,
    switches: Result<Vec<Item>, String>,
}

fn fixture() -> Fixture {
    let readings: Vec<Reading> = vec![
        (
            "NB-dlisten".into(),
            Ok(status(
                r#"{"line":"x","state":"ok","outputs":["Speakers","Headphones"],"output":0}"#,
            )),
        ),
        (
            "NB-dasio".into(),
            Ok(status(r#"{"line":"in 7.67 / out 13.00 ms","state":"ok"}"#)),
        ),
    ];
    let view = Tracker::default().update_with(&readings, &["Stopped one".to_string()]);
    let mut known = Known::default();
    known.record(A, Some(settings(2_000_000)), 0);
    let shapes = vec![shape(A, known.get(&A).cloned()), shape(B, None)];
    let switches = Ok(vec![Item {
        text: "Stage: Band".into(),
        sources: vec![("Band".into(), true), ("Choir".into(), false)],
        note: None,
    }]);
    Fixture {
        readings,
        view,
        shapes,
        switches,
    }
}

/// A hub with nothing to offer (the tests about other parts).
static NO_HUB: hub::Shown = hub::Shown {
    line: String::new(),
    colour: Colour::Grey,
    install: false,
};

fn input<'a>(f: &'a Fixture, dasio: Option<&'a [String]>, s: &'a SignIn) -> Input<'a> {
    Input {
        readings: &f.readings,
        view: &f.view,
        far: &[],
        shapes: &f.shapes,
        switches: &f.switches,
        dasio,
        hub: &NO_HUB,
        sign_in: s,
        version: "0.6.269",
    }
}

/// dstack #565: the header holds the summary (the tooltip's text) and
/// dtray's version, as the native menu's top line did.
#[test]
fn the_header_holds_the_summary_and_the_version() {
    let f = fixture();
    let s = not_on();
    let c = content(&input(&f, None, &s));
    assert_eq!(c.summary, f.view.tooltip);
    assert_eq!(c.colour, f.view.colour);
    assert_eq!(c.version, "dtray v0.6.269");
    assert_eq!(c.empty, None);
    assert_eq!(c.rows.len(), 3);
}

/// dstack #565: a PC with no device says so in one grey row's place.
#[test]
fn a_pc_with_no_device_says_so() {
    let view = Tracker::default().update(&[]);
    let switches = Ok(Vec::new());
    let s = not_on();
    let c = content(&Input {
        readings: &[],
        view: &view,
        far: &[],
        shapes: &[],
        switches: &switches,
        dasio: None,
        hub: &NO_HUB,
        sign_in: &s,
        version: "1",
    });
    assert_eq!(c.empty.as_deref(), Some("No dstack device on this PC"));
    assert!(c.rows.is_empty());
    assert!(c.switches.is_empty());
    assert_eq!(c.switch_error, None);
}

/// dstack #565: each device row carries its Latency picker from its ARC
/// settings (the native menu's submenu), the configured one selected; a
/// device whose settings are not read yet says "not known" (no items); an
/// expected device not running has none.
#[test]
fn a_device_row_carries_its_latency_picker() {
    let f = fixture();
    let s = not_on();
    let c = content(&input(&f, None, &s));
    let l = c.rows[0].latency.as_ref().expect("the dlisten's latency");
    assert_eq!(l.arc, A);
    assert_eq!(
        l.choices
            .iter()
            .map(|c| c.label.as_str())
            .collect::<Vec<_>>(),
        vec!["1 ms", "2 ms", "5 ms"]
    );
    assert_eq!(l.selected, Some(1));
    let unread = c.rows[1].latency.as_ref().expect("the dasio's latency");
    assert_eq!(
        (unread.arc, unread.choices.len(), unread.selected),
        (B, 0, None)
    );
    assert_eq!(c.rows[2].name, "Stopped one");
    assert_eq!(c.rows[2].latency, None);
}

/// dstack #565: a far sender's row (no device, no ARC) has no Latency
/// picker even when a shape is left over at its index.
#[test]
fn a_far_row_has_no_latency_picker() {
    let far = vec![crate::far::Shown {
        line: "nb-dsend: far to b:7000; ok".into(),
        whole: "nb-dsend: far to b:7000; ok".into(),
        colour: Colour::Green,
        output: None,
        pick: None,
        rename: None,
    }];
    let view = Tracker::default().update_all(&[], &[], &far);
    let switches = Ok(Vec::new());
    let shapes = vec![shape(A, Some(settings(1_000_000)))];
    let s = not_on();
    let c = content(&Input {
        readings: &[],
        view: &view,
        far: &far,
        shapes: &shapes,
        switches: &switches,
        dasio: None,
        hub: &NO_HUB,
        sign_in: &s,
        version: "1",
    });
    assert_eq!(c.rows.len(), 1);
    assert_eq!(c.rows[0].name, "nb-dsend");
    assert_eq!(c.rows[0].latency, None);
}

/// dstack #565: the "dasio settings…" button sits in the row of a dasio
/// instance's device (any case); none without an instance; in the footer
/// when no row is an instance's (stopped, or its name unread).
#[test]
fn the_dasio_settings_button_sits_in_the_instance_s_row_else_the_footer() {
    let f = fixture();
    let s = not_on();
    let names = vec!["nb-DASIO".to_string()];
    let c = content(&input(&f, Some(&names), &s));
    assert_eq!(
        c.rows.iter().map(|r| r.settings).collect::<Vec<_>>(),
        vec![false, true, false]
    );
    assert!(!c.footer_settings);
    let none = content(&input(&f, None, &s));
    assert!(none.rows.iter().all(|r| !r.settings));
    assert!(!none.footer_settings);
    let other = vec!["elsewhere".to_string()];
    let c = content(&input(&f, Some(&other), &s));
    assert!(c.rows.iter().all(|r| !r.settings));
    assert!(c.footer_settings, "an instance no row shows");
    let unread: Vec<String> = Vec::new();
    assert!(content(&input(&f, Some(&unread), &s)).footer_settings);
    // A stopped instance's device (its expected row, right after the
    // readings) gets no button: the footer has it.
    let stopped = vec!["stopped ONE".to_string()];
    let c = content(&input(&f, Some(&stopped), &s));
    assert_eq!(c.rows[2].name, "Stopped one");
    assert!(c.rows.iter().all(|r| !r.settings));
    assert!(c.footer_settings);
}

/// dstack #565: the Switches section is the native menu's submenus: one
/// picker per switch, its current source selected, its note; or the
/// switch file's error as one line.
#[test]
fn the_switches_section_has_a_picker_per_switch_or_the_file_s_error() {
    let mut f = fixture();
    let s = not_on();
    let c = content(&input(&f, None, &s));
    assert_eq!(
        c.switches,
        vec![SwitchRow {
            text: "Stage: Band".into(),
            sources: vec!["Band".into(), "Choir".into()],
            selected: Some(0),
            note: None,
        }]
    );
    assert_eq!(c.switch_error, None);
    f.switches = Ok(vec![Item {
        text: "Stage: not read".into(),
        sources: vec![("Band".into(), false), ("Choir".into(), false)],
        note: Some("not read yet".into()),
    }]);
    let c = content(&input(&f, None, &s));
    assert_eq!(c.switches[0].selected, None);
    assert_eq!(c.switches[0].note.as_deref(), Some("not read yet"));
    f.switches = Err("line 3: no label".into());
    let c = content(&input(&f, None, &s));
    assert!(c.switches.is_empty());
    assert_eq!(
        c.switch_error.as_deref(),
        Some("Switch file: line 3: no label")
    );
}

/// dstack #565 (the owner's call 1): the user's own entry is switched in
/// the panel; a machine entry (dasio's installer) is shown checked, read
/// only, with its owner named.
#[test]
fn the_start_at_sign_in_is_the_user_s_unless_the_machine_s_owns_it() {
    assert_eq!(
        sign_in(false, false),
        SignIn {
            checked: false,
            enabled: true,
            note: None
        }
    );
    assert_eq!(
        sign_in(true, false),
        SignIn {
            checked: true,
            enabled: true,
            note: None
        }
    );
    for user in [false, true] {
        let m = sign_in(user, true);
        assert!(m.checked && !m.enabled, "{m:?}");
        let note = m.note.expect("the owner");
        assert!(note.contains("dasio's installer"), "{note}");
        assert!(note.contains("every user"), "{note}");
    }
    let f = fixture();
    let machine = sign_in(false, true);
    assert_eq!(content(&input(&f, None, &machine)).sign_in, machine);
}

/// dstack #565: the checkbox asks a change only when it may change and
/// the click changed it.
#[test]
fn the_sign_in_checkbox_asks_only_a_change() {
    let off = sign_in(false, false);
    assert_eq!(sign_in_command(&off, true), Some(Command::SignIn(true)));
    assert_eq!(sign_in_command(&off, false), None);
    let on = sign_in(true, false);
    assert_eq!(sign_in_command(&on, false), Some(Command::SignIn(false)));
    assert_eq!(sign_in_command(&on, true), None);
    let machine = sign_in(false, true);
    assert_eq!(sign_in_command(&machine, false), None);
    assert_eq!(sign_in_command(&machine, true), None);
}

/// dstack #565: a latency pick writes the value picked; the configured
/// one, or no such item, writes nothing (`menu::write_needed`'s rule).
#[test]
fn a_latency_pick_writes_only_another_value() {
    let f = fixture();
    let s = not_on();
    let c = content(&input(&f, None, &s));
    assert_eq!(
        latency_command(&c.rows[0], 2),
        Some(Command::Latency {
            arc: A,
            ns: 5_000_000
        })
    );
    assert_eq!(
        latency_command(&c.rows[0], 0),
        Some(Command::Latency {
            arc: A,
            ns: 1_000_000
        })
    );
    assert_eq!(latency_command(&c.rows[0], 1), None, "configured already");
    assert_eq!(latency_command(&c.rows[0], 3), None, "no such item");
    assert_eq!(latency_command(&c.rows[1], 0), None, "not known");
    assert_eq!(latency_command(&c.rows[2], 0), None, "no device");
}

/// dstack #565: a switch pick chooses the source picked; the current one,
/// or no such switch or item, asks nothing.
#[test]
fn a_switch_pick_chooses_only_another_source() {
    let rows = vec![SwitchRow {
        text: "Stage: Band".into(),
        sources: vec!["Band".into(), "Choir".into()],
        selected: Some(0),
        note: None,
    }];
    assert_eq!(
        switch_command(&rows, 0, 1),
        Some(Command::Switch {
            switch: 0,
            source: 1
        })
    );
    assert_eq!(switch_command(&rows, 0, 0), None);
    assert_eq!(switch_command(&rows, 0, 2), None);
    assert_eq!(switch_command(&rows, 1, 1), None);
    let unread = vec![SwitchRow {
        selected: None,
        ..rows[0].clone()
    }];
    assert_eq!(
        switch_command(&unread, 0, 0),
        Some(Command::Switch {
            switch: 0,
            source: 0
        })
    );
}

/// dstack #565 (owner 8.12.2026: "lave prave tlacitko"): the left and the
/// right button open the same panel, on their release; the middle button
/// and a press do nothing.
#[test]
fn both_buttons_open_the_panel_on_their_release() {
    assert!(toggles(Button::Left, true));
    assert!(toggles(Button::Right, true));
    assert!(!toggles(Button::Left, false));
    assert!(!toggles(Button::Right, false));
    assert!(!toggles(Button::Middle, true));
    assert!(!toggles(Button::Middle, false));
}

/// dstack #565: the controls are rebuilt when a picker's items, a button
/// or a switch change; a text alone does not.
#[test]
fn the_shape_follows_the_pickers_and_buttons() {
    let f = fixture();
    let s = not_on();
    let names = vec!["nb-dasio".to_string()];
    let c = content(&input(&f, Some(&names), &s));
    let sh = content_shape(&c);
    assert_eq!(
        sh.rows,
        vec![
            RowShape {
                name: "NB-dlisten".into(),
                output: Some(vec!["Speakers".into(), "Headphones".into()]),
                latency: Some(vec!["1 ms".into(), "2 ms".into(), "5 ms".into()]),
                settings: false,
                rename: false,
            },
            RowShape {
                name: "NB-dasio".into(),
                output: None,
                latency: Some(Vec::new()),
                settings: true,
                rename: false,
            },
            RowShape {
                name: "Stopped one".into(),
                output: None,
                latency: None,
                settings: false,
                rename: false,
            },
        ]
    );
    assert_eq!(
        sh.switches,
        vec![vec!["Band".to_string(), "Choir".to_string()]]
    );
    assert!(!sh.footer_settings);
    // A new summary or line keeps the shape.
    let mut texts = c.clone();
    texts.summary = "dstack: 3 devices, NB-dlisten: late".into();
    texts.rows[0].line = "another".into();
    assert_eq!(content_shape(&texts), sh);
    let mut picked = c.clone();
    picked.rows[0].latency.as_mut().unwrap().selected = Some(2);
    assert_eq!(content_shape(&picked), sh, "a selection is not a shape");
    let other = content(&input(&f, None, &s));
    assert_ne!(content_shape(&other), sh);
    assert!(
        content_shape(&Content {
            footer_settings: true,
            ..other.clone()
        })
        .footer_settings
    );
}

/// dstack #612: the panel shows the hub's line as read, its install
/// button only when offered, and the button is a shape (built or not).
#[test]
fn the_hub_s_line_and_button_come_from_its_read() {
    let f = fixture();
    let s = not_on();
    let offered = hub::Shown {
        line: "mDNS hub: not installed (each app runs its own mDNS)".into(),
        colour: Colour::Grey,
        install: true,
    };
    let c = content(&Input {
        hub: &offered,
        ..input(&f, None, &s)
    });
    assert_eq!(c.hub, offered);
    assert_eq!(hub_command(&c.hub), Some(Command::InstallHub));
    assert!(content_shape(&c).hub_install);
    let quiet = content(&input(&f, None, &s));
    assert_eq!(hub_command(&quiet.hub), None, "not offered: no install");
    assert!(!content_shape(&quiet).hub_install);
    assert_ne!(content_shape(&c), content_shape(&quiet));
    // A new line alone is no shape: its text is set in place.
    let other_line = hub::Shown {
        line: "mDNS hub: running v0.6.305".into(),
        ..offered.clone()
    };
    let c2 = content(&Input {
        hub: &other_line,
        ..input(&f, None, &s)
    });
    assert_eq!(content_shape(&c2), content_shape(&c));
}

/// dstack #565: Quit's note says the devices keep running, as the native
/// menu's "Exit (the devices keep running)" did.
#[test]
fn quit_s_note_says_the_devices_keep_running() {
    assert!(QUIT_NOTE.starts_with("Quit dtray ends the tray only"));
    assert!(QUIT_NOTE.contains("keep running"));
}
