// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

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
        }
    );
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
