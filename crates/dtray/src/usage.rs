// SPDX-License-Identifier: MIT OR Apache-2.0

//! The use of every control of dtray's windows, recorded with no code of
//! the control's own (dstack #579, the fleet rule "UI usage data drives UI
//! layout", airuleset #1225, #1450).
//!
//! Each window procedure hands every message to one recorder (Windows:
//! `usage_win::on_message`); a control's notification becomes an
//! [`Event`] by its code alone ([`action_of`]: a click, a choice in a
//! list, an edit, a tab), keyed by the window's name and the control's id
//! (a panel row's ids folded to their part, so a picker is one control on
//! every row), labelled with the control's own text at that moment. The
//! tray icon's click is `tray`/`icon` (`open`); on Linux the menu's items.
//!
//! The record is `ui-usage.jsonl` beside the tray's log
//! (`%LOCALAPPDATA%\dstack\dtray`), one JSON line an event; lines older
//! than [`KEEP_DAYS`] are dropped when the tray starts ([`prune`]). An edit
//! is recorded once per control within [`EDIT_EVERY_MS`] (a field's
//! keystrokes are one use). Nothing is recorded while [`OFF_FILE`] sits
//! beside the record or [`OFF_ENV`] is set: tests and Claude's checks on a
//! PC run that way, so the record holds real use only.
//!
//! The read: `dtray-cli --usage` ([`summary`], [`table`]): per control its
//! uses, the days with a use (UTC), the first and the last use, and its
//! last label; `--usage --json` the same as JSON.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// The record's file name, beside the tray's log.
pub const FILE: &str = "ui-usage.jsonl";
/// A file of this name beside the record stops recording.
pub const OFF_FILE: &str = "ui-usage.off";
/// Set (to anything) in the tray's environment, recording stops.
pub const OFF_ENV: &str = "DTRAY_NO_USAGE";
/// How long an event is kept.
pub const KEEP_DAYS: u64 = 400;
/// One edit per control within this span.
pub const EDIT_EVERY_MS: u64 = 5_000;
const DAY_MS: u64 = 86_400_000;

/// `WM_COMMAND` notification codes (winuser.h; checked against
/// windows-sys on Windows in `usage_win`'s test).
pub const BN_CLICKED: u32 = 0;
pub const CBN_SELENDOK: u32 = 9;
pub const EN_CHANGE: u32 = 0x0300;

/// What was done with a control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    /// A button, a check box.
    Click,
    /// An item chosen in a list (a picker).
    Choose,
    /// A field's text changed.
    Edit,
    /// A tab chosen.
    Tab,
    /// The tray icon opened the panel.
    Open,
}

/// The action a `WM_COMMAND` notification `code` from a control is;
/// `None` for the rest (focus, a list opened or moved through, an edit's
/// update).
pub fn action_of(code: u32) -> Option<Action> {
    match code {
        BN_CLICKED => Some(Action::Click),
        CBN_SELENDOK => Some(Action::Choose),
        EN_CHANGE => Some(Action::Edit),
        _ => None,
    }
}

/// The id a control is recorded under, in a window whose controls repeat
/// in blocks: ids from `rows.0` come in blocks of `rows.1` (one a panel
/// row), ids from `switches.0` (above the rows) in blocks of `switches.1`;
/// each folds to its block's first, so a part is one control on every row.
/// Ids below both are their own.
pub fn fold(id: usize, rows: (usize, usize), switches: (usize, usize)) -> usize {
    let block = |(from, n): (usize, usize)| id.checked_sub(from).map(|k| from + k % n.max(1));
    if id >= switches.0 {
        block(switches).unwrap_or(id)
    } else {
        block(rows).unwrap_or(id)
    }
}

/// The key a control's (folded) `id` is recorded under: its number;
/// `UNNAMED` for id 0, which every control without an id shares, so
/// [`note`] warns of it (give the control an id).
pub fn key_of(id: usize) -> String {
    if id == 0 {
        UNNAMED.to_string()
    } else {
        id.to_string()
    }
}

/// The key of a control without an id.
pub const UNNAMED: &str = "unnamed";

/// What the Linux menu's item `id` is: one of the `fixed` items (its
/// name), a latency choice (`ns`), an output (its request) or a switch's
/// source, with a label; `item` for none of them.
pub fn menu_item<'a, I: PartialEq + 'a>(
    id: &I,
    fixed: [(&'a I, &'static str); 2],
    latencies: impl IntoIterator<Item = (&'a I, u32)>,
    outputs: impl IntoIterator<Item = (&'a I, &'a str)>,
    switches: impl IntoIterator<Item = (&'a I, usize, usize)>,
) -> (&'static str, String) {
    if let Some((_, name)) = fixed.iter().find(|(i, _)| *i == id) {
        return (name, String::new());
    }
    if let Some((_, ns)) = latencies.into_iter().find(|(i, _)| *i == id) {
        return ("latency", format!("{} ms", f64::from(ns) / 1e6));
    }
    if let Some((_, r)) = outputs.into_iter().find(|(i, _)| *i == id) {
        return ("output", r.to_string());
    }
    if let Some((_, sw, src)) = switches.into_iter().find(|(i, _, _)| *i == id) {
        return ("switch", format!("switch {sw} source {src}"));
    }
    ("item", String::new())
}

/// One use of a control.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    /// When, ms since the Unix epoch.
    pub t: u64,
    /// The window (`panel`, `settings`, `rename`, `tray`, `menu`).
    pub w: String,
    /// The control within it: its id (a panel row's folded to its part).
    pub c: String,
    /// Its text at the time (a picker's: its label and the item chosen).
    pub l: String,
    pub a: Action,
}

/// The decision to record an event: one edit per control within
/// [`EDIT_EVERY_MS`], everything else.
#[derive(Debug, Default)]
pub struct Recorder {
    /// Each edited control's last recorded edit (window, control): time.
    last_edit: BTreeMap<(String, String), u64>,
}

impl Recorder {
    pub fn admits(&mut self, e: &Event) -> bool {
        if e.a != Action::Edit {
            return true;
        }
        let key = (e.w.clone(), e.c.clone());
        if let Some(&t) = self.last_edit.get(&key)
            && e.t.saturating_sub(t) < EDIT_EVERY_MS
        {
            return false;
        }
        self.last_edit.insert(key, e.t);
        true
    }
}

/// The record in the folder `dir`.
pub fn path_in(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

/// Recording is off for the folder `dir`: [`OFF_FILE`] there, or
/// [`OFF_ENV`] set (`env_set`).
pub fn off(dir: &Path, env_set: bool) -> bool {
    env_set || dir.join(OFF_FILE).exists()
}

/// Appends `e` to the record in `dir` (the folder made when missing).
pub fn append(dir: &Path, e: &Event) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut line = serde_json::to_string(e).map_err(io::Error::other)?;
    line.push('\n');
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path_in(dir))?;
    f.write_all(line.as_bytes())
}

/// The record's text with the events older than [`KEEP_DAYS`] at `now`
/// (ms) dropped, and every line that does not read.
pub fn prune(text: &str, now: u64) -> String {
    let oldest = now.saturating_sub(KEEP_DAYS * DAY_MS);
    text.lines()
        .filter(|l| serde_json::from_str::<Event>(l).is_ok_and(|e| e.t >= oldest))
        .map(|l| format!("{l}\n"))
        .collect()
}

/// [`prune`] on the record in `dir`, written back only when it changed;
/// the lines dropped.
pub fn prune_in(dir: &Path, now: u64) -> io::Result<usize> {
    let path = path_in(dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let kept = prune(&text, now);
    let dropped = text.lines().count() - kept.lines().count();
    if dropped > 0 {
        let tmp = dir.join(format!("{FILE}.tmp"));
        std::fs::write(&tmp, &kept)?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(dropped)
}

/// One control's use, over the record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Use {
    pub window: String,
    pub control: String,
    /// Its label at its last use.
    pub label: String,
    /// The actions seen on it.
    pub actions: Vec<Action>,
    pub count: u64,
    /// The days (UTC) with at least one use.
    pub days: u64,
    /// The first and the last use, ms since the Unix epoch.
    pub first: u64,
    pub last: u64,
}

/// Every control's use in the record's text, the most used first (then by
/// window and control); a line that does not read is skipped.
pub fn summary(text: &str) -> Vec<Use> {
    #[derive(Default)]
    struct Acc {
        label: String,
        actions: Vec<Action>,
        count: u64,
        days: Vec<u64>,
        first: u64,
        last: u64,
    }
    let mut by: BTreeMap<(String, String), Acc> = BTreeMap::new();
    for e in text
        .lines()
        .filter_map(|l| serde_json::from_str::<Event>(l).ok())
    {
        let a = by.entry((e.w, e.c)).or_insert_with(|| Acc {
            first: e.t,
            ..Acc::default()
        });
        a.count += 1;
        a.first = a.first.min(e.t);
        if e.t >= a.last {
            a.last = e.t;
            a.label = e.l;
        }
        if !a.actions.contains(&e.a) {
            a.actions.push(e.a);
        }
        let day = e.t / DAY_MS;
        if !a.days.contains(&day) {
            a.days.push(day);
        }
    }
    let mut out: Vec<Use> = by
        .into_iter()
        .map(|((window, control), mut a)| {
            a.actions.sort();
            Use {
                window,
                control,
                label: a.label,
                actions: a.actions,
                count: a.count,
                days: a.days.len() as u64,
                first: a.first,
                last: a.last,
            }
        })
        .collect();
    out.sort_by(|x, y| {
        y.count
            .cmp(&x.count)
            .then_with(|| (&x.window, &x.control).cmp(&(&y.window, &y.control)))
    });
    out
}

/// The summary as text, one control a line: uses, days, first and last
/// (UTC), window/control, actions and label.
pub fn table(uses: &[Use]) -> String {
    if uses.is_empty() {
        return "no control used yet\n".to_string();
    }
    let mut out =
        String::from("uses  days  first             last              control  (actions) label\n");
    for u in uses {
        let actions: Vec<String> = u
            .actions
            .iter()
            .map(|a| format!("{a:?}").to_lowercase())
            .collect();
        out.push_str(&format!(
            "{:>4}  {:>4}  {}  {}  {}/{}  ({}) {}\n",
            u.count,
            u.days,
            utc_minute(u.first),
            utc_minute(u.last),
            u.window,
            u.control,
            actions.join(","),
            u.label
        ));
    }
    out
}

/// `ms` since the epoch as `YYYY-MM-DD HH:MM` (UTC).
pub fn utc_minute(ms: u64) -> String {
    let secs = ms / 1000;
    let (days, rest) = (secs / 86_400, secs % 86_400);
    let (y, m, d) = civil_from_days(days as i64);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        rest / 3600,
        rest % 3600 / 60
    )
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 to a date.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// Now, ms since the Unix epoch.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The tray's record folder (`dstack\dtray` under the user's local app
/// data, as its log: [`crate::tray_log_for`]).
pub fn dir_for(local_app_data: Option<std::ffi::OsString>, temp: PathBuf) -> PathBuf {
    let log = crate::tray_log_for(local_app_data, temp);
    log.parent().map_or(log.clone(), Path::to_path_buf)
}

/// The record's folder on this PC: [`dir_for`] on Windows; elsewhere
/// `dstack/dtray` under `XDG_STATE_HOME`, else `~/.local/state`
/// ([`state_dir_for`]).
pub fn dir() -> PathBuf {
    if cfg!(windows) {
        dir_for(std::env::var_os("LOCALAPPDATA"), std::env::temp_dir())
    } else {
        state_dir_for(
            std::env::var_os("XDG_STATE_HOME"),
            std::env::var_os("HOME"),
            std::env::temp_dir(),
        )
    }
}

/// `dstack/dtray` under `xdg` (when set and absolute), else under
/// `home/.local/state`, else under `temp`.
pub fn state_dir_for(
    xdg: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
    temp: PathBuf,
) -> PathBuf {
    let base = xdg
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            home.filter(|h| !h.is_empty())
                .map(|h| PathBuf::from(h).join(".local").join("state"))
        })
        .unwrap_or(temp);
    base.join("dstack").join("dtray")
}

/// The process's recorder: its folder and its decision.
static RECORDER: Mutex<Option<(PathBuf, Recorder)>> = Mutex::new(None);

/// Records into `dir` from now on (the tray's start), dropping the old
/// events first; a failure is logged and recording goes on.
///
/// Only the tray prunes (`prune`): the standalone settings window
/// (`dtray --settings`) records beside a running tray, and a prune there
/// (read, write, rename) would lose the tray's events appended meanwhile.
/// A poisoned recorder lock (a panic while recording) stops recording for
/// the rest of the process.
pub fn start(dir: PathBuf, prune: bool) {
    match if prune {
        prune_in(&dir, now_ms())
    } else {
        Ok(0)
    } {
        Ok(0) => {}
        Ok(n) => tracing::info!(
            dropped = n,
            "ui usage: events older than {KEEP_DAYS} days dropped"
        ),
        Err(e) => tracing::warn!(error = %e, "ui usage: the record could not be pruned"),
    }
    if let Ok(mut r) = RECORDER.lock() {
        *r = Some((dir, Recorder::default()));
    }
}

/// One use of control `control` of window `window`, labelled `label`:
/// recorded when [`start`] ran, recording is not [`off`] and the
/// recorder admits it. A failed write is logged, never shown.
pub fn note(window: &str, control: &str, label: &str, a: Action) {
    let Ok(mut r) = RECORDER.lock() else { return };
    let Some((dir, rec)) = r.as_mut() else { return };
    let e = Event {
        t: now_ms(),
        w: window.to_string(),
        c: control.to_string(),
        l: label.to_string(),
        a,
    };
    if e.c == UNNAMED {
        tracing::warn!(
            label,
            "ui usage: a control of {window} has no id; give it one"
        );
    }
    // The edits folded first: a field's keystrokes look for the off file
    // once per span, not per key.
    if rec.admits(&e)
        && !off(dir, std::env::var_os(OFF_ENV).is_some())
        && let Err(err) = append(dir, &e)
    {
        tracing::warn!(error = %err, "ui usage: the use of {window}/{control} was not recorded");
    }
}

#[cfg(test)]
mod tests;
