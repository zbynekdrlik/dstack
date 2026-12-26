use super::*;

fn ev(t: u64, w: &str, c: &str, l: &str, a: Action) -> Event {
    Event {
        t,
        w: w.into(),
        c: c.into(),
        l: l.into(),
        a,
    }
}

fn line(e: &Event) -> String {
    format!("{}\n", serde_json::to_string(e).unwrap())
}

#[test]
fn a_control_s_notification_is_its_action_by_its_code_alone() {
    assert_eq!(action_of(0), Some(Action::Click));
    assert_eq!(action_of(9), Some(Action::Choose));
    assert_eq!(action_of(0x0300), Some(Action::Edit));
    // CBN_SELCHANGE (1), CBN_DROPDOWN (7), EN_UPDATE (0x400), focus codes.
    for code in [1, 3, 4, 7, 8, 10, 0x0100, 0x0200, 0x0400] {
        assert_eq!(action_of(code), None, "{code:#x}");
    }
}

#[test]
fn an_event_is_one_json_line_with_short_keys() {
    let e = ev(
        1_765_300_000_000,
        "panel",
        "1005",
        "Output: Speakers",
        Action::Choose,
    );
    assert_eq!(
        serde_json::to_string(&e).unwrap(),
        r#"{"t":1765300000000,"w":"panel","c":"1005","l":"Output: Speakers","a":"choose"}"#
    );
}

#[test]
fn an_edit_is_one_use_per_control_within_its_span() {
    let mut r = Recorder::default();
    let e = |t, c: &str| ev(t, "settings", c, "", Action::Edit);
    assert!(r.admits(&e(1_000, "10")));
    assert!(!r.admits(&e(1_000 + EDIT_EVERY_MS - 1, "10")));
    assert!(r.admits(&e(1_000 + EDIT_EVERY_MS, "10")));
    // Another control is a use of its own; back to the first within its
    // span is not, after it is.
    assert!(r.admits(&e(7_000, "11")));
    assert!(!r.admits(&e(7_001, "10")));
    assert!(!r.admits(&e(7_002, "11")));
    assert!(r.admits(&e(1_000 + 2 * EDIT_EVERY_MS, "10")));
    assert!(r.admits(&e(7_000 + EDIT_EVERY_MS, "11")));
    // Same id in another window is another control.
    assert!(r.admits(&ev(7_002, "rename", "10", "", Action::Edit)));
    // Clicks are never folded.
    let c = ev(9_000, "panel", "301", "Quit", Action::Click);
    assert!(r.admits(&c) && r.admits(&c));
}

#[test]
fn the_record_appends_and_the_summary_counts_uses_days_and_the_last_label() {
    let dir = tempfile::tempdir().unwrap();
    let day = 86_400_000;
    let events = [
        ev(10 * day + 5, "panel", "1005", "Output: A", Action::Choose),
        ev(10 * day + 9, "panel", "1005", "Output: B", Action::Choose),
        ev(12 * day, "panel", "1005", "Output: C", Action::Choose),
        ev(11 * day, "panel", "301", "Quit", Action::Click),
        ev(11 * day, "settings", "40", "Inputs", Action::Edit),
        ev(11 * day + 1, "settings", "40", "Inputs", Action::Click),
    ];
    for e in &events {
        append(dir.path(), e).unwrap();
    }
    let text = std::fs::read_to_string(path_in(dir.path())).unwrap();
    assert_eq!(text.lines().count(), 6);
    let s = summary(&format!("{text}not json\n"));
    assert_eq!(s.len(), 3);
    assert_eq!(
        s[0],
        Use {
            window: "panel".into(),
            control: "1005".into(),
            label: "Output: C".into(),
            actions: vec![Action::Choose],
            count: 3,
            days: 2,
            first: 10 * day + 5,
            last: 12 * day,
        }
    );
    assert_eq!(s[1].window, "settings");
    assert_eq!(s[1].actions, vec![Action::Click, Action::Edit]);
    assert_eq!((s[1].count, s[1].days), (2, 1));
    assert_eq!(
        (s[2].window.as_str(), s[2].control.as_str(), s[2].count),
        ("panel", "301", 1)
    );
    // Equal counts: by window, then control.
    let tie = summary(
        &(line(&ev(1, "w", "b", "", Action::Click)) + &line(&ev(2, "w", "a", "", Action::Click))),
    );
    assert_eq!(
        (tie[0].control.as_str(), tie[1].control.as_str()),
        ("a", "b")
    );
    let t = table(&s);
    assert!(
        t.lines()
            .nth(1)
            .unwrap()
            .contains("panel/1005  (choose) Output: C"),
        "{t}"
    );
    assert!(
        t.lines()
            .nth(1)
            .unwrap()
            .starts_with("   3     2  1970-01-11 00:00  1970-01-13 00:00"),
        "{t}"
    );
    assert_eq!(table(&[]), "no control used yet\n");
}

#[test]
fn a_late_line_out_of_order_keeps_the_newest_label_and_the_oldest_first() {
    let a = ev(500, "panel", "9", "new", Action::Click);
    let b = ev(100, "panel", "9", "old", Action::Click);
    let s = summary(&(line(&a) + &line(&b)));
    assert_eq!(
        (s[0].first, s[0].last, s[0].label.as_str()),
        (100, 500, "new")
    );
}

#[test]
fn events_past_the_kept_days_are_dropped_and_only_then_written() {
    let dir = tempfile::tempdir().unwrap();
    let day = 86_400_000;
    let now = 500 * day;
    let old = ev(now - KEEP_DAYS * day - 1, "panel", "1", "x", Action::Click);
    let edge = ev(now - KEEP_DAYS * day, "panel", "2", "y", Action::Click);
    let new = ev(now, "panel", "3", "z", Action::Click);
    let text = line(&old) + &line(&edge) + "garbage\n" + &line(&new);
    assert_eq!(prune(&text, now), line(&edge) + &line(&new));
    assert_eq!(prune_in(dir.path(), now).unwrap(), 0);
    std::fs::write(path_in(dir.path()), &text).unwrap();
    assert_eq!(prune_in(dir.path(), now).unwrap(), 2);
    assert_eq!(
        std::fs::read_to_string(path_in(dir.path())).unwrap(),
        line(&edge) + &line(&new)
    );
    let before = std::fs::metadata(path_in(dir.path()))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(prune_in(dir.path(), now).unwrap(), 0);
    assert_eq!(
        std::fs::metadata(path_in(dir.path()))
            .unwrap()
            .modified()
            .unwrap(),
        before
    );
    // A young clock (now before the kept span) keeps everything.
    assert_eq!(
        prune(&line(&ev(3, "w", "c", "", Action::Tab)), 5),
        line(&ev(3, "w", "c", "", Action::Tab))
    );
}

#[test]
fn recording_is_off_by_the_file_or_the_environment() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!off(dir.path(), false));
    assert!(off(dir.path(), true));
    std::fs::write(dir.path().join(OFF_FILE), "").unwrap();
    assert!(off(dir.path(), false));
}

#[test]
fn the_recorder_writes_only_once_started_and_not_while_off() {
    // One test owns the process's recorder (tests run in threads).
    let dir = tempfile::tempdir().unwrap();
    note("panel", "1", "before start", Action::Click);
    // Only the tray's start prunes: an event past the kept days stays for
    // the settings window's start and goes with the tray's.
    let old = line(&ev(1, "panel", "9", "old", Action::Click));
    std::fs::write(path_in(dir.path()), &old).unwrap();
    start(dir.path().to_path_buf(), false);
    assert_eq!(std::fs::read_to_string(path_in(dir.path())).unwrap(), old);
    start(dir.path().to_path_buf(), true);
    assert_eq!(std::fs::read_to_string(path_in(dir.path())).unwrap(), "");
    note("panel", "301", "Quit", Action::Click);
    note("settings", "40", "a", Action::Edit);
    note("settings", "40", "ab", Action::Edit);
    std::fs::write(dir.path().join(OFF_FILE), "").unwrap();
    note("panel", "302", "Copy status", Action::Click);
    let s = summary(&std::fs::read_to_string(path_in(dir.path())).unwrap());
    let got: Vec<(&str, &str, u64)> = s
        .iter()
        .map(|u| (u.window.as_str(), u.control.as_str(), u.count))
        .collect();
    assert_eq!(got, [("panel", "301", 1), ("settings", "40", 1)]);
}

#[test]
fn the_folder_is_the_tray_log_s() {
    let d = dir_for(Some("C:\\Users\\u\\AppData\\Local".into()), "T".into());
    assert!(d.ends_with(Path::new("dstack").join("dtray")), "{d:?}");
    assert_eq!(
        dir_for(None, "T".into()),
        Path::new("T").join("dstack").join("dtray")
    );
}

#[test]
fn utc_minutes_are_civil_dates() {
    assert_eq!(utc_minute(0), "1970-01-01 00:00");
    // 2026-12-09 19:00:00 UTC.
    assert_eq!(utc_minute(1_796_842_800_000), "2026-12-09 19:00");
    // 2024-02-29 23:59.
    assert_eq!(utc_minute(1_709_251_140_000), "2024-02-29 23:59");
    assert_eq!(utc_minute(951_782_400_000), "2000-02-29 00:00");
}

#[test]
fn a_row_s_controls_fold_to_their_part_on_every_row() {
    let (rows, switches) = ((1000, 12), (40_000, 4));
    // Row 0 and row 3's Output picker (part 5) are one control.
    assert_eq!(fold(1005, rows, switches), 1005);
    assert_eq!(fold(1000 + 3 * 12 + 5, rows, switches), 1005);
    assert_eq!(fold(1000 + 7 * 12 + 11, rows, switches), 1011);
    assert_eq!(fold(1000, rows, switches), 1000);
    // A switch's picker (part 1) on its 5th switch.
    assert_eq!(fold(40_000 + 4 * 4 + 1, rows, switches), 40_001);
    assert_eq!(fold(40_000, rows, switches), 40_000);
    // Below the rows: as it is.
    for id in [0, 301, 305, 999] {
        assert_eq!(fold(id, rows, switches), id);
    }
    // A block of none folds nothing past itself.
    assert_eq!(fold(1003, (1000, 0), switches), 1000);
}

#[test]
fn off_windows_the_record_lives_in_the_state_folder() {
    let tail = Path::new("dstack").join("dtray");
    // Absolute on every OS (a Windows absolute path has a drive).
    let root = std::env::temp_dir();
    let (state, home) = (root.join("state"), root.join("home"));
    assert_eq!(
        state_dir_for(
            Some(state.clone().into()),
            Some(home.clone().into()),
            "T".into()
        ),
        state.join(&tail)
    );
    // A relative XDG_STATE_HOME is ignored (the spec), then HOME's.
    assert_eq!(
        state_dir_for(Some("rel".into()), Some(home.clone().into()), "T".into()),
        home.join(".local").join("state").join(&tail)
    );
    assert_eq!(
        state_dir_for(None, Some("".into()), "T".into()),
        Path::new("T").join(&tail)
    );
    assert_eq!(
        state_dir_for(None, None, "T".into()),
        Path::new("T").join(&tail)
    );
}

#[test]
fn now_is_the_clock_s() {
    // After 2026-01-01 and within a second of the system's clock.
    let sys = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let now = now_ms();
    assert!(now > 1_767_225_600_000);
    assert!(now.abs_diff(sys) < 1_000);
}

#[test]
fn a_control_without_an_id_is_unnamed_never_a_number() {
    assert_eq!(key_of(0), UNNAMED);
    assert_eq!(key_of(7), "7");
    assert_eq!(key_of(40_001), "40001");
}

#[test]
fn a_linux_menu_item_is_named_by_what_it_does() {
    let arc = std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 4440);
    let request = "output 1 Speakers".to_string();
    for (does, kind, label) in [
        (Command::Quit, "exit", ""),
        (Command::Copy, "copy", ""),
        (Command::InstallHub, "hub-install", ""),
        (Command::Latency { arc, ns: 5_000_000 }, "latency", "5 ms"),
        (
            Command::Output {
                arc,
                index: 1,
                request,
            },
            "output",
            "output 1 Speakers",
        ),
        (
            Command::Switch {
                switch: 2,
                source: 3,
            },
            "switch",
            "switch 2 source 3",
        ),
        (Command::Settings, "item", ""),
    ] {
        assert_eq!(menu_item(&does), (kind, label.to_string()));
    }
}

#[test]
fn every_day_for_five_centuries_is_the_next_civil_date() {
    // An independent walk: the Gregorian month lengths and leap rule.
    let leap = |y: i64| (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let len = |y: i64, m: u32| match m {
        2 if leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    let (mut y, mut m, mut d) = (1970i64, 1u32, 1u32);
    for z in 0..200_000i64 {
        assert_eq!(civil_from_days(z), (y, m, d), "day {z}");
        d += 1;
        if d > len(y, m) {
            d = 1;
            m += 1;
            if m > 12 {
                m = 1;
                y += 1;
            }
        }
    }
    assert!(y > 2500);
}

#[test]
fn a_record_that_does_not_read_is_an_error_not_an_empty_one() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(path_in(dir.path())).unwrap();
    assert!(prune_in(dir.path(), 1).is_err());
}
