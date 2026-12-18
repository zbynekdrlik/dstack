// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

fn out(name: &str, default: bool) -> Output {
    Output {
        name: name.into(),
        id: Some(format!("{{0.0.0.00000000}}.{{{name}}}")),
        default,
        config: "48000 Hz, 2 ch, f32".into(),
    }
}

/// The notebook of 26.11.2026: the speakers are the default; the
/// headphones are listed only while plugged in.
fn speakers() -> Output {
    out("Speakers (Realtek(R) Audio)", true)
}

fn phones() -> Output {
    out("Headphones (Realtek(R) Audio)", false)
}

fn named() -> Want {
    Want::of(Some("Headphones"))
}

#[test]
fn the_want_follows_the_command_line() {
    assert_eq!(Want::of(None), Want::Free);
    assert_eq!(
        Want::of(Some("Headphones")),
        Want::Named("Headphones".into())
    );
}

#[test]
fn a_named_output_missing_at_the_start_is_waited_for_never_the_default() {
    // Booted with the headphones out: no output plays, no error.
    assert_eq!(start(&[speakers()], &named(), None), Ok((None, None)));
    // Nothing listed at all: the same wait.
    assert_eq!(start(&[], &named(), None), Ok((None, None)));
    // A saved choice does not stand in for it either.
    assert_eq!(
        start(&[speakers()], &named(), Some("Speakers (Realtek(R) Audio)")),
        Ok((None, None))
    );
}

#[test]
fn a_named_output_there_at_the_start_plays() {
    assert_eq!(
        start(&[speakers(), phones()], &named(), None),
        Ok((Some(1), None))
    );
    assert_eq!(
        start(&[speakers(), phones()], &Want::of(Some("PHONES")), None),
        Ok((Some(1), None)),
        "any case"
    );
}

#[test]
fn an_exact_name_wins_over_one_that_holds_the_text() {
    let list = [out("Speakers (USB)", false), out("Speakers", true)];
    assert_eq!(
        start(&list, &Want::of(Some("speakers")), None),
        Ok((Some(1), None))
    );
    assert_eq!(
        next(&Want::of(Some("speakers")), None, &list),
        Step::Open(1)
    );
}

#[test]
fn the_named_output_is_opened_when_it_appears() {
    // Waiting (nothing plays): the headphones plugged in.
    assert_eq!(next(&named(), None, &[speakers()]), Step::Wait);
    assert_eq!(next(&named(), None, &[]), Step::Wait);
    assert_eq!(next(&named(), None, &[speakers(), phones()]), Step::Open(1));
}

#[test]
fn a_named_output_that_goes_away_plays_nothing_never_the_default() {
    // 26.11.2026 17:17:40: the headphones unplugged while playing.
    let p = phones();
    assert_eq!(next(&named(), Some(&p), &[speakers()]), Step::Wait);
    assert_eq!(next(&named(), Some(&p), &[]), Step::Wait);
    // 17:20:59: back.
    assert_eq!(next(&named(), None, &[speakers(), phones()]), Step::Open(1));
}

#[test]
fn the_named_output_playing_is_kept_by_its_exact_name() {
    let p = phones();
    // Moved in the list: kept, not opened again.
    assert_eq!(
        next(&named(), Some(&p), &[phones(), speakers()]),
        Step::Keep {
            index: 0,
            reopen: false
        }
    );
    // Its format changed: opened again.
    let mut other = phones();
    other.config = "44100 Hz, 2 ch, f32".into();
    assert_eq!(
        next(&named(), Some(&p), &[speakers(), other]),
        Step::Keep {
            index: 1,
            reopen: true
        }
    );
    // Gone, another output that holds the text is there: that one.
    let usb = out("Headphones (USB)", false);
    assert_eq!(next(&named(), Some(&p), &[speakers(), usb]), Step::Open(1));
}

#[test]
fn a_run_without_output_keeps_its_fallback_to_the_default() {
    // The start: the saved choice, else the default.
    assert_eq!(
        start(
            &[speakers(), phones()],
            &Want::Free,
            Some("Headphones (Realtek(R) Audio)")
        ),
        Ok((Some(1), None))
    );
    assert_eq!(
        start(&[speakers(), phones()], &Want::Free, None),
        Ok((Some(0), None))
    );
    assert!(start(&[], &Want::Free, None).is_err());
    let (index, note) = start(&[speakers()], &Want::Free, Some("Headphones")).unwrap();
    assert_eq!(index, Some(0));
    assert!(note.unwrap().contains("is not there"));
    // At run time: the output playing by name, the default when it goes.
    let p = phones();
    assert_eq!(
        next(&Want::Free, Some(&p), &[phones(), speakers()]),
        Step::Keep {
            index: 0,
            reopen: false
        }
    );
    assert_eq!(next(&Want::Free, Some(&p), &[speakers()]), Step::Open(0));
    assert_eq!(next(&Want::Free, Some(&p), &[]), Step::Wait);
    let mut none = vec![out("A", false), out("B", false)];
    assert_eq!(next(&Want::Free, Some(&p), &none), Step::Open(0));
    none[1].default = true;
    assert_eq!(next(&Want::Free, None, &none), Step::Open(1));
    assert_eq!(next(&Want::Free, None, &[]), Step::Wait);
}

#[test]
fn a_missing_output_warns_once_then_a_line_a_minute() {
    let mut log = MissingLog::new("Headphones");
    let warn = log.due(0).expect("a WARN at once");
    assert_eq!(
        warn,
        Line::Warn(
            "dlisten: no output holding \"Headphones\" is there (--output): playing nothing \
             until it comes, never on another output"
                .into()
        )
    );
    // Asked every 5 s: nothing until the minute.
    for s in (5..60).step_by(5) {
        assert_eq!(log.due(s), None, "{s} s");
    }
    let minute = |m: u64| {
        Some(Line::Info(format!(
            "dlisten: still waiting for an output holding \"Headphones\" (missing {m} min): \
             playing nothing"
        )))
    };
    assert_eq!(log.due(60), minute(1));
    assert_eq!(log.due(65), None);
    assert_eq!(log.due(119), None);
    assert_eq!(log.due(120), minute(2));
    // A late ask (the list read failed meanwhile): one line, not a burst.
    assert_eq!(log.due(250), minute(4));
    assert_eq!(log.due(255), None);
    assert_eq!(log.due(300), minute(5));
}

#[test]
fn the_found_line_says_how_long_it_was_missing() {
    let log = MissingLog::new("Headphones");
    assert_eq!(
        log.found("Headphones (Realtek(R) Audio)", 199),
        "dlisten: the output \"Headphones (Realtek(R) Audio)\" is there again after 3 min 19 s: \
         playing on it"
    );
    assert_eq!(
        log.found("Headphones (Realtek(R) Audio)", 59),
        "dlisten: the output \"Headphones (Realtek(R) Audio)\" is there again after 59 s: \
         playing on it"
    );
    assert_eq!(
        log.found("Headphones (Realtek(R) Audio)", 60),
        "dlisten: the output \"Headphones (Realtek(R) Audio)\" is there again after 1 min 0 s: \
         playing on it"
    );
}

/// marek-nb, 9.12.2026: an output renamed in Sound settings is the same
/// endpoint (its id), so the one playing keeps playing, named run or not.
#[test]
fn the_output_playing_renamed_keeps_playing() {
    let mut renamed = phones();
    renamed.name = "Kopfhörer".into();
    let now = [speakers(), renamed];
    for want in [named(), Want::Free] {
        assert_eq!(
            next(&want, Some(&phones()), &now),
            Step::Keep {
                index: 1,
                reopen: false
            },
            "{want:?}"
        );
    }
}

/// dstack #598: mbc's Headphones endpoint gone for 0.11 s (12.12.2026)
/// cost 4.85 s of silence, the list read only every 5 s (20 ticks).
#[test]
fn the_list_is_read_every_tick_for_30_s_after_trouble_then_every_20_ticks() {
    // No trouble: every 20th tick only.
    let calm: Vec<u32> = (1..=40).filter(|&t| look_due(t, 20, None)).collect();
    assert_eq!(calm, vec![20, 40]);
    // A stream error just now, and the output missing up to the bound:
    // every tick.
    for t in [1, 2, 3, 19, 21] {
        assert!(look_due(t, 20, Some(0)), "tick {t}");
        assert!(look_due(t, 20, Some(QUICK_LOOK_MS - 1)), "tick {t}");
    }
    // From the bound on: back to every 20th tick.
    for ms in [QUICK_LOOK_MS, QUICK_LOOK_MS + 1, 3_600_000] {
        assert!(!look_due(21, 20, Some(ms)), "{ms} ms");
        assert!(look_due(40, 20, Some(ms)), "{ms} ms");
    }
}

/// #539, mediabox-besiedka-snv 15.12.2026: the ALSA PCM a named run plays
/// on reads busy in the next list (its own hold); that is no format
/// change, and the run never reopens it for that.
#[test]
fn the_output_playing_read_busy_is_kept_without_a_reopen() {
    let pcm = |id: &str, config: &str| Output {
        name: "HDA Intel PCH, HDMI 1".into(),
        id: Some(format!("alsa:{id}")),
        default: false,
        config: config.into(),
    };
    let want = Want::of(Some("hw:CARD=PCH,DEV=7"));
    let list = [
        pcm("hdmi:CARD=PCH,DEV=1", "48000 Hz, 2 ch, i32"),
        pcm("hw:CARD=PCH,DEV=7", "48000 Hz, 2 ch, i32"),
    ];
    // The pin names the PCM by its id, though both carry one name.
    assert_eq!(start(&list, &want, None), Ok((Some(1), None)));
    let mut now = list.clone();
    now[1].config = "no default config: The requested device is temporarily busy.".into();
    assert_eq!(
        next(&want, Some(&list[1]), &now),
        Step::Keep {
            index: 1,
            reopen: false
        }
    );
}

/// intercom#85, strih-pp 18.12.2026: NVIDIA's HDMI PCMs follow the
/// monitors (their ELD), and alsa-lib names each PCM by the monitor it
/// drives now. An OBS output start can move the vestibule's Blackmagic
/// from DEV=7 to DEV=8: a run named by the monitor follows it, and the
/// PCM it played on, now another monitor's or none, is no longer the
/// named output.
#[test]
fn a_named_alsa_run_follows_its_monitor_to_another_pcm() {
    let pcm = |dev: u32, monitor: &str| Output {
        name: format!("HDA NVidia, {monitor}"),
        id: Some(format!("alsa:hw:CARD=NVidia,DEV={dev}")),
        default: false,
        config: "48000 Hz, 2 ch, i32".into(),
    };
    let want = Want::of(Some("Blackmagic"));
    let before = [pcm(3, "BenQ LCD"), pcm(7, "Blackmagic"), pcm(8, "HDMI 2")];
    assert_eq!(start(&before, &want, None), Ok((Some(1), None)));
    // The map moved: DEV=7 drives no Blackmagic now, DEV=8 does.
    let moved = [pcm(3, "BenQ LCD"), pcm(7, "HDMI 1"), pcm(8, "Blackmagic")];
    assert_eq!(next(&want, Some(&before[1]), &moved), Step::Open(2));
    // The monitor on no PCM (the TV off, or one ELD read between two
    // monitors): DEV=7 is kept, so a read without the name is no gap.
    let gone = [pcm(3, "BenQ LCD"), pcm(7, "HDMI 1"), pcm(8, "HDMI 2")];
    assert_eq!(
        next(&want, Some(&before[1]), &gone),
        Step::Keep {
            index: 1,
            reopen: false
        }
    );
    // The name back on DEV=7 on the next read: still kept, no reopen.
    assert_eq!(
        next(&want, Some(&gone[1]), &before),
        Step::Keep {
            index: 1,
            reopen: false
        }
    );
    // Kept without the name, then the monitor on DEV=8: followed.
    assert_eq!(next(&want, Some(&gone[1]), &moved), Step::Open(2));
    // Another monitor on DEV=7 and the Blackmagic on none: nothing plays,
    // never another screen; back on its PCM, opened again.
    let other = [pcm(3, "BenQ LCD"), pcm(7, "LG TV"), pcm(8, "HDMI 2")];
    assert_eq!(next(&want, Some(&before[1]), &other), Step::Wait);
    assert_eq!(next(&want, Some(&gone[1]), &other), Step::Wait);
    assert_eq!(next(&want, None, &before), Step::Open(1));
    // A monitor whose own name starts like the card's (`HDMI Capture`)
    // is a monitor, not an empty connector.
    let capture = [pcm(3, "BenQ LCD"), pcm(7, "HDMI Capture"), pcm(8, "HDMI 2")];
    assert_eq!(next(&want, Some(&before[1]), &capture), Step::Wait);
    // A run pinned by the card's own connector name (`HDMI 2`) pins the
    // slot: a monitor plugged in there keeps it, as a pin by the id does.
    let slot = Want::of(Some("HDMI 2"));
    let plugged = [pcm(3, "BenQ LCD"), pcm(7, "Blackmagic"), pcm(8, "LG TV")];
    assert_eq!(
        next(&slot, Some(&before[2]), &plugged),
        Step::Keep {
            index: 2,
            reopen: false
        }
    );
    // In any case, as the pin's matching is.
    assert_eq!(
        next(&Want::of(Some("hdmi 2")), Some(&before[2]), &plugged),
        Step::Keep {
            index: 2,
            reopen: false
        }
    );
    // The monitor still on DEV=7: kept, no reopen.
    assert_eq!(
        next(&want, Some(&before[1]), &before),
        Step::Keep {
            index: 1,
            reopen: false
        }
    );
    // A run pinned by the PCM's id keeps the PCM, whatever it drives.
    let by_id = Want::of(Some("hw:CARD=NVidia,DEV=7"));
    assert_eq!(
        next(&by_id, Some(&before[1]), &moved),
        Step::Keep {
            index: 1,
            reopen: false
        }
    );
}
