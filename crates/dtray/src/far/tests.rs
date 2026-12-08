// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

use std::path::{Path, PathBuf};

/// The fixture: a status as dsend writes it (dsend's
/// `dsend_writes_every_key_dtray_s_fixture_holds` keeps the keys in step).
const FIXTURE: &str = include_str!("sender.far.json");
/// The fixture's `unix_ms`.
const WRITTEN: u64 = 1_765_000_000_123;

/// dsend's state folder (`dstack_endpoint::cli::state_path`'s parent):
/// dsend's `the_state_folder_is_the_one_dtray_reads` checks the same table.
#[test]
fn the_folder_is_dsend_s_state_folder() {
    let table: Value = serde_json::from_str(include_str!("state_dirs.json")).unwrap();
    let cases = table.as_array().unwrap();
    assert!(cases.len() >= 5);
    let os = |v: &Value| v.as_str().map(OsString::from);
    for c in cases {
        let got = dir_for(
            c["windows"].as_bool().unwrap(),
            os(&c["local_app_data"]),
            os(&c["xdg_state_home"]),
            os(&c["home"]),
            PathBuf::from(c["temp"].as_str().unwrap()),
        );
        let want: PathBuf = c["dir"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap())
            .collect();
        assert_eq!(got, want, "{c}");
    }
}

fn fixture() -> Sender {
    parse(FIXTURE).expect("the fixture parses")
}

#[test]
fn the_fixture_reads_as_a_sender() {
    assert_eq!(
        fixture(),
        Sender {
            name: "nb-dsend".into(),
            bridge: "bridge.lan:7000".into(),
            line: Some(
                "Speakers (Realtek(R) Audio) (48000 Hz) to bridge.lan:7000: capturing, resent 3, unavailable 0, send errors 0"
                    .into()
            ),
            state: Some(AppState::Ok),
            unix_ms: WRITTEN,
            dante_name: Some("nb-dsend-bridge".into()),
            output: Some(picker()),
            rename_plan: Some(Step {
                id: 7,
                asked: "nb-choir".into(),
                reroute: false,
                state: rename::StepState::Done,
                name: Some("nb-dsend-bridge".into()),
                names: vec!["choir-speakers".into()],
                reason: None,
            }),
            rename: Some(Step {
                id: 7,
                asked: "nb-choir".into(),
                reroute: true,
                state: rename::StepState::Done,
                name: Some("nb-choir".into()),
                names: vec!["choir-speakers".into()],
                reason: None,
            }),
            renames: true,
        }
    );
}

/// The fixture's picker: its two outputs, the first captured.
fn picker() -> OutputRow {
    let choice = |index: usize, name: &str, checked| crate::output::OutputChoice {
        index,
        name: name.into(),
        label: name.into(),
        checked,
    };
    OutputRow {
        plays: "Captures: Speakers (Realtek(R) Audio)".into(),
        warning: None,
        choices: vec![
            choice(0, "Speakers (Realtek(R) Audio)", true),
            choice(1, "Speakers (dsend)", false),
        ],
        selected: Some(0),
        // dstack #565: the far file's top-level `volume`.
        volume: Some(
            "Volume: -12.0 dB (the captured output's Windows volume; change it in Windows)".into(),
        ),
    }
}

/// dstack #543: a running far sender's line carries its picker; a
/// stopped one's none.
#[test]
fn a_running_sender_offers_its_outputs() {
    let s = fixture();
    assert_eq!(shown(&s, WRITTEN).output, Some(picker()));
    assert_eq!(shown(&s, WRITTEN + STALE_MS + 1).output, None);
    // A status that lists no outputs (a start still waiting): no picker.
    let waiting = parse(r#"{"name": "a", "unix_ms": 7, "picker": {"outputs": []}}"#).unwrap();
    assert_eq!(waiting.output, None);
    // A list beside the picker is not the picker's.
    let loose = parse(r#"{"name": "a", "unix_ms": 7, "outputs": ["x"], "output": 0}"#).unwrap();
    assert_eq!(loose.output, None);
    let none = parse(r#"{"name": "a", "unix_ms": 7}"#).unwrap();
    assert_eq!(none.output, None);
}

/// dstack #565: the far file's `volume` (dsend's level in dB and mute)
/// reaches the row's picker read only; none before dsend read it.
#[test]
fn a_far_sender_s_volume_reaches_its_picker() {
    let with = |volume: &str| {
        parse(&format!(
            r#"{{"name": "a", "unix_ms": 7, "volume": {volume}, "picker": {{"outputs": ["x"], "output": 0}}}}"#
        ))
        .unwrap()
        .output
        .unwrap()
        .volume
    };
    assert_eq!(
        with(r#"{"db": -3.0, "muted": true}"#).as_deref(),
        Some(
            "Volume: muted (-3.0 dB) (the captured output's Windows volume; change it in Windows)"
        )
    );
    assert_eq!(with("null"), None);
}

/// dstack #565: a running sender's rename part names its request file
/// (dsend's `far::rename_path` of the same state file:
/// `nb-dsend.far.rename`); a stopped one has none.
#[test]
fn a_running_sender_renames_through_its_file() {
    assert_eq!(
        rename_for(Path::new("/s/dstack/dsend/nb-dsend.far.json")),
        PathBuf::from("/s/dstack/dsend/nb-dsend.far.rename")
    );
    let s = fixture();
    let status = Path::new("/s/nb-dsend.far.json");
    assert_eq!(
        rename_row(&s, WRITTEN, status),
        Some(RenameRow {
            sender: "nb-dsend".into(),
            request: PathBuf::from("/s/nb-dsend.far.rename"),
            dante_name: Some("nb-dsend-bridge".into()),
            plan: s.rename_plan.clone(),
            rename: s.rename.clone(),
        })
    );
    assert!(rename_row(&s, WRITTEN + STALE_MS, status).is_some());
    assert_eq!(rename_row(&s, WRITTEN + STALE_MS + 1, status), None);
    // The review's finding: nothing takes a request from a dsend without
    // renames (no `rename_plan` key; null is a dsend that has them) or one
    // still in its start's wait (no outputs listed).
    let old = Sender {
        renames: false,
        ..s.clone()
    };
    assert_eq!(rename_row(&old, WRITTEN, status), None);
    let waiting = Sender {
        output: None,
        ..s.clone()
    };
    assert_eq!(rename_row(&waiting, WRITTEN, status), None);
    let null = parse(
        r#"{"name": "a", "unix_ms": 7, "rename_plan": null, "picker": {"outputs": ["x"], "output": 0}}"#,
    )
    .unwrap();
    assert!(null.renames && null.rename_plan.is_none());
    assert!(rename_row(&null, 7, status).is_some());
}

#[test]
fn the_pick_file_sits_beside_the_status() {
    assert_eq!(
        pick_for(Path::new("/s/dstack/dsend/nb-dsend.far.json")),
        PathBuf::from("/s/dstack/dsend/nb-dsend.far.pick")
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nb-dsend.far.pick");
    write_pick(&path, "output 1 Speakers (dsend)").unwrap();
    write_pick(&path, "output 0 Speakers (Realtek(R) Audio)").unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "output 0 Speakers (Realtek(R) Audio)"
    );
    // Only the file: the temporary one was renamed over it.
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["nb-dsend.far.pick"]);
    assert!(write_pick(&dir.path().join("no/such/x.far.pick"), "output 0").is_err());
    // A rename that fails (a folder in the pick's place) leaves no tmp.
    let held = dir.path().join("held.far.pick");
    std::fs::create_dir(&held).unwrap();
    std::fs::write(held.join("x"), "x").unwrap();
    assert!(write_pick(&held, "output 0").is_err());
    assert!(!dir.path().join("held.far.pick.tmp").exists());
}

#[test]
fn a_fresh_status_shows_its_line_in_its_state_s_colour() {
    let s = fixture();
    let shown_at = shown(&s, WRITTEN + STALE_MS);
    assert_eq!(shown_at.colour, Colour::Green);
    assert_eq!(
        shown_at.whole,
        "nb-dsend: far to bridge.lan:7000 (Dante \"nb-dsend-bridge\"); Speakers (Realtek(R) Audio) (48000 Hz) to bridge.lan:7000: capturing, resent 3, unavailable 0, send errors 0"
    );
    // The menu's part is cut to 64 units, the panel's whole.
    assert_eq!(
        shown_at.line,
        format!(
            "nb-dsend: far to bridge.lan:7000 (Dante \"nb-dsend-bridge\"); {}",
            model::app_line(s.line.as_deref().unwrap())
        )
    );
    assert_ne!(shown_at.line, shown_at.whole);
    let colour = |state| shown(&Sender { state, ..fixture() }, WRITTEN).colour;
    assert_eq!(colour(Some(AppState::Warn)), Colour::Orange);
    assert_eq!(colour(Some(AppState::Error)), Colour::Red);
    assert_eq!(colour(None), Colour::Orange);
    let bare = shown(
        &Sender {
            line: None,
            ..fixture()
        },
        WRITTEN,
    );
    assert_eq!(
        bare.line,
        "nb-dsend: far to bridge.lan:7000 (Dante \"nb-dsend-bridge\")"
    );
    assert_eq!(bare.whole, bare.line);
    // No name from the bridge yet: the line says nothing of it.
    let unnamed = shown(
        &Sender {
            dante_name: None,
            ..fixture()
        },
        WRITTEN,
    );
    assert!(
        unnamed
            .whole
            .starts_with("nb-dsend: far to bridge.lan:7000; Speakers"),
        "{}",
        unnamed.whole
    );
    // A name with a control character is shown flat.
    let odd = shown(
        &Sender {
            dante_name: Some("a\nb".into()),
            line: None,
            ..fixture()
        },
        WRITTEN,
    );
    assert_eq!(odd.line, "nb-dsend: far to bridge.lan:7000 (Dante \"a b\")");
}

#[test]
fn a_status_older_than_5_s_is_a_stopped_sender_in_red() {
    assert!(!stale(WRITTEN, WRITTEN + STALE_MS));
    assert!(stale(WRITTEN, WRITTEN + STALE_MS + 1));
    // A clock set back: from the future, not stale.
    assert!(!stale(WRITTEN, WRITTEN - 60_000));
    let s = shown(&fixture(), WRITTEN + 12_345);
    assert_eq!(
        s,
        Shown {
            line: "nb-dsend: far sender stopped (12 s ago)".into(),
            whole: "nb-dsend: far sender stopped (12 s ago)".into(),
            colour: Colour::Red,
            output: None,
            pick: None,
            rename: None,
        }
    );
}

#[test]
fn what_is_no_far_status_does_not_parse() {
    assert_eq!(parse("not json"), None);
    assert_eq!(parse("[1]"), None);
    assert_eq!(parse(r#"{"unix_ms": 1}"#), None);
    assert_eq!(parse(r#"{"name": "a"}"#), None);
    assert_eq!(parse(r#"{"name": "a", "unix_ms": "1"}"#), None);
    let least = parse(r#"{"name": "a\nb", "unix_ms": 7, "line": "", "state": "odd"}"#).unwrap();
    assert_eq!(
        least,
        Sender {
            name: "a b".into(),
            bridge: "?".into(),
            line: None,
            state: None,
            unix_ms: 7,
            dante_name: None,
            output: None,
            rename_plan: None,
            rename: None,
            renames: false,
        }
    );
    let named = parse(r#"{"name": "a", "unix_ms": 7, "dante_name": "b"}"#).unwrap();
    assert_eq!(named.dante_name.as_deref(), Some("b"));
    let blank = parse(r#"{"name": "a", "unix_ms": 7, "dante_name": " "}"#).unwrap();
    assert_eq!(blank.dante_name, None);
}

#[test]
fn the_folder_s_status_files_are_read_in_name_order() {
    let dir = tempfile::tempdir().unwrap();
    let fresh = FIXTURE.replace(&WRITTEN.to_string(), &(WRITTEN + 9_000).to_string());
    std::fs::write(dir.path().join("b-dsend.far.json"), &fresh).unwrap();
    std::fs::write(dir.path().join("a-dsend.far.json"), FIXTURE).unwrap();
    std::fs::write(dir.path().join("c-dsend.far.json"), "{").unwrap();
    // Not a far status: the state file, its log, a folder of that name.
    std::fs::write(dir.path().join("a-dsend.toml"), "x").unwrap();
    std::fs::write(dir.path().join("a-dsend.far.json.tmp"), "{").unwrap();
    std::fs::create_dir(dir.path().join("d.far.json")).unwrap();
    let all = read(dir.path(), WRITTEN + 10_000);
    let lines: Vec<(&str, Colour)> = all.iter().map(|s| (s.line.as_str(), s.colour)).collect();
    assert_eq!(lines.len(), 3, "{lines:?}");
    // The fixture, written 10 s before: stopped.
    assert_eq!(
        lines[0],
        ("nb-dsend: far sender stopped (10 s ago)", Colour::Red)
    );
    // Written 1 s before: its line, green.
    assert!(
        lines[1]
            .0
            .starts_with("nb-dsend: far to bridge.lan:7000 (Dante \"nb-dsend-bridge\"); ")
    );
    assert_eq!(lines[1].1, Colour::Green);
    assert_eq!(
        lines[2],
        (
            "c-dsend: far status unreadable (not a far status)",
            Colour::Red
        )
    );
    // The running one picks through its own file; the stopped and the
    // unreadable one offer nothing.
    assert_eq!(all[1].pick, Some(dir.path().join("b-dsend.far.pick")));
    assert_eq!(all[1].output, Some(picker()));
    assert_eq!((&all[0].pick, &all[0].output), (&None, &None));
    assert_eq!((&all[2].pick, &all[2].output), (&None, &None));
    // dstack #565: the running one renames through its own file; the
    // stopped and the unreadable one offer no rename.
    let r = all[1]
        .rename
        .as_ref()
        .expect("the running sender's rename part");
    assert_eq!(r.request, dir.path().join("b-dsend.far.rename"));
    assert_eq!(r.sender, "nb-dsend");
    assert_eq!(r.dante_name.as_deref(), Some("nb-dsend-bridge"));
    assert_eq!(r.plan.as_ref().map(|p| p.id), Some(7));
    assert_eq!((&all[0].rename, &all[2].rename), (&None, &None));
    // No folder: no sender.
    assert!(read(&dir.path().join("none"), WRITTEN).is_empty());
}

#[test]
fn an_unreadable_file_is_named_without_its_suffix() {
    assert_eq!(
        unreadable("x-dsend.far.json", "denied"),
        Shown {
            line: "x-dsend: far status unreadable (denied)".into(),
            whole: "x-dsend: far status unreadable (denied)".into(),
            colour: Colour::Red,
            output: None,
            pick: None,
            rename: None,
        }
    );
    assert_eq!(
        unreadable("odd", "e").line,
        "odd: far status unreadable (e)"
    );
}

#[test]
fn now_is_unix_ms() {
    let t = now_ms();
    assert!((1_767_225_600_000..4_102_444_800_000).contains(&t), "{t}");
}

#[test]
fn only_a_folder_that_is_there_and_unreadable_is_warned() {
    let e = |k| std::io::Error::new(k, "x");
    assert_eq!(folder_unreadable(&e(ErrorKind::NotFound)), None);
    assert_eq!(
        folder_unreadable(&e(ErrorKind::PermissionDenied)),
        Some("dsend's state folder could not be read")
    );
}
