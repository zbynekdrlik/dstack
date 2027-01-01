// SPDX-License-Identifier: MIT OR Apache-2.0

//! A declared source a controller took off stays off over a restart
//! (dstack #739, reported by smixer).

use super::*;

/// RX channels `rx`; each of `sources` (a channel's name) declares
/// `TX <its name>` of `peer-device`.
fn config_declaring(dir: &Path, rx: &[&str], sources: &[&str]) -> DeviceConfig {
    let subscribe = (sources.iter())
        .map(|name| {
            let at = rx.iter().position(|n| n == name).unwrap();
            declared(at + 1, &format!("TX {name}"), "peer-device")
        })
        .collect();
    DeviceConfig {
        subscribe,
        ..config_named(dir, rx, &["Out"])
    }
}

fn load(cfg: &DeviceConfig) -> DeviceState {
    DeviceState::load_or_default(cfg).unwrap()
}

/// The sources' TX channels of the state's RX channels, in order.
fn sources(state: &DeviceState) -> Vec<Option<&str>> {
    (0..state.rx.len())
        .map(|rx| state.subscription(rx).map(|s| s.tx_channel.as_str()))
        .collect()
}

#[test]
fn a_declared_source_a_controller_took_off_stays_off_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_declaring(dir.path(), &["A", "B", "C"], &["A", "B"]);
    saved_state(&cfg, |s| {
        assert_eq!(sources(s), [Some("TX A"), Some("TX B"), None]);
        assert!(s.set_subscription(&cfg, 1, None));
    });
    let log = logged(|| assert_eq!(sources(&load(&cfg)), [Some("TX A"), None, None]));
    assert!(
        log.contains("taken off by a controller") && log.contains("channels=[2]"),
        "{log}"
    );
    assert!(!log.contains("TX B") && !log.contains("peer"), "{log}");
    // A later save and start, and a new source in the config, change nothing.
    saved_state(&cfg, |_| {});
    let mut edited = cfg.clone();
    edited.subscribe[1] = declared(2, "TX other", "peer-device");
    assert_eq!(sources(&load(&edited)), [Some("TX A"), None, None]);
    // Until a controller gives the channel a source: kept, and taken off
    // again it stays off again.
    saved_state(&cfg, |s| {
        assert!(s.set_subscription(&cfg, 1, Some(sub("TX 9", "other-device"))));
    });
    let text = fs::read_to_string(&cfg.state_file).unwrap();
    assert!(!text.contains("taken_off"), "{text}");
    assert_eq!(sources(&load(&cfg)), [Some("TX A"), Some("TX 9"), None]);
    saved_state(&cfg, |s| assert!(s.set_subscription(&cfg, 1, None)));
    assert_eq!(sources(&load(&cfg)), [Some("TX A"), None, None]);
}

/// Every source taken off: the file holds no subscription at all.
#[test]
fn all_declared_sources_taken_off_stay_off() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_declaring(dir.path(), &["A", "B"], &["A", "B"]);
    saved_state(&cfg, |s| {
        assert!(s.set_subscription(&cfg, 0, None));
        assert!(s.set_subscription(&cfg, 1, None));
    });
    assert_eq!(sources(&load(&cfg)), [None, None]);
}

/// A file written by 1.7.3 cannot say what was taken off: its declared
/// channels get their sources, as at a first start.
#[test]
fn a_file_that_does_not_say_what_was_taken_off_gets_the_declared_sources() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_declaring(dir.path(), &["A", "B"], &["A", "B"]);
    saved_state(&cfg, |s| assert!(s.set_subscription(&cfg, 1, None)));
    let text = fs::read_to_string(&cfg.state_file).unwrap();
    let old: Vec<&str> = (text.lines().filter(|l| !l.contains("taken_off"))).collect();
    assert_eq!(old.len() + 1, text.lines().count(), "one line in {text}");
    fs::write(&cfg.state_file, old.join("\n")).unwrap();
    assert_eq!(sources(&load(&cfg)), [Some("TX A"), Some("TX B")]);
}

/// Going back to 1.7.3: its reader takes the record with the new line, and
/// the file's keys are those it knows.
#[test]
fn a_version_before_reads_the_record_with_what_was_taken_off() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_declaring(dir.path(), &["A", "B"], &["A", "B"]);
    saved_state(&cfg, |s| assert!(s.set_subscription(&cfg, 1, None)));
    let text = fs::read_to_string(&cfg.state_file).unwrap();
    let table: toml::Table = toml::from_str(&text).unwrap();
    let keys: Vec<&str> = table.keys().map(String::as_str).collect();
    assert_eq!(keys, ["config_name", "name", "rx", "tx"], "{text}");
    // 1.7.3's `ConfigNames::read`, as it stood.
    let record: Vec<&str> = (text.lines().filter_map(|l| l.strip_prefix("#@ "))).collect();
    assert!(record.contains(&"taken_off = [2]"), "{text}");
    let names: ConfigNames = toml::from_str(&record.join("\n")).unwrap();
    assert_eq!(names, ConfigNames::of(&cfg));
}

/// What was taken off belongs to the channel's name, as its subscription
/// does (#726).
#[test]
fn what_was_taken_off_goes_with_its_channel_when_the_list_changes() {
    let dir = tempfile::tempdir().unwrap();
    let old = config_declaring(dir.path(), &["A", "B", "C"], &["A", "B", "C"]);
    saved_state(&old, |s| assert!(s.set_subscription(&old, 1, None)));
    // A new channel before it.
    let more = config_declaring(dir.path(), &["New", "A", "B", "C"], &["New", "A", "B", "C"]);
    let want = [Some("TX New"), Some("TX A"), None, Some("TX C")];
    assert_eq!(sources(&load(&more)), want);
    // That start saved it under the new number.
    assert_eq!(sources(&load(&more)), want);
    // The channel leaves the list: nothing is left of it for the one that
    // takes its number.
    let fewer = config_declaring(dir.path(), &["New", "A", "C"], &["New", "A", "C"]);
    let log = logged(|| {
        assert_eq!(
            sources(&load(&fewer)),
            [Some("TX New"), Some("TX A"), Some("TX C")]
        );
    });
    assert!(
        log.contains(" WARN ") && log.contains("rx=[3] tx=[]"),
        "{log}"
    );
}

/// Renamed at its number it is the same channel (#726): still taken off,
/// whatever source the config declares for the new name.
#[test]
fn what_was_taken_off_stays_off_when_the_channel_is_renamed() {
    let dir = tempfile::tempdir().unwrap();
    let old = config_declaring(dir.path(), &["A", "B"], &["A", "B"]);
    saved_state(&old, |s| assert!(s.set_subscription(&old, 1, None)));
    let renamed = config_declaring(dir.path(), &["A", "X"], &["A", "X"]);
    assert_eq!(sources(&load(&renamed)), [Some("TX A"), None]);
}

/// A source written into the file by hand counts, and ends the memory.
#[test]
fn a_source_in_the_file_wins_over_what_was_taken_off() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_declaring(dir.path(), &["A", "B"], &["A", "B"]);
    saved_state(&cfg, |s| assert!(s.set_subscription(&cfg, 1, None)));
    let mut text = fs::read_to_string(&cfg.state_file).unwrap();
    text += "\n[[subscriptions]]\nrx = 2\ntx_channel = \"TX 9\"\ntx_device = \"other-device\"\n";
    fs::write(&cfg.state_file, text).unwrap();
    let log = logged(|| assert_eq!(sources(&load(&cfg)), [Some("TX A"), Some("TX 9")]));
    assert!(!log.contains("taken off"), "{log}");
    let text = fs::read_to_string(&cfg.state_file).unwrap();
    assert!(!text.contains("taken_off"), "{text}");
}

/// A config that stops declaring the channel ends it: declared again later,
/// the source is wanted anew.
#[test]
fn a_channel_declared_anew_gets_its_source() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_declaring(dir.path(), &["A", "B"], &["A", "B"]);
    saved_state(&cfg, |s| assert!(s.set_subscription(&cfg, 1, None)));
    let without = config_declaring(dir.path(), &["A", "B"], &["A"]);
    assert_eq!(sources(&load(&without)), [Some("TX A"), None]);
    assert_eq!(sources(&load(&cfg)), [Some("TX A"), Some("TX B")]);
    // Nor is a source remembered that the config never declared.
    saved_state(&without, |s| {
        assert!(s.set_subscription(&without, 1, Some(sub("TX 9", "other-device"))));
        assert!(s.set_subscription(&without, 1, None));
    });
    assert_eq!(sources(&load(&cfg)), [Some("TX A"), Some("TX B")]);
}
