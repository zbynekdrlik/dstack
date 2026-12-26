// SPDX-License-Identifier: MIT OR Apache-2.0

//! The readings as the tray shows them (pure, every platform).
//!
//! A device's status line ([`dstack::ctl::status`]) gives:
//! - its clock: `clock.ready`, `clock.source` (`dsync` or `system`),
//!   `clock.holdover`;
//! - its RX channels: `channels[].status`, ARC 0x3000's word (0 without a
//!   subscription), receiving when [`SubStatus::from_code`] says
//!   [`SubState::Connected`];
//! - its late counts, cumulative since the device started: the RX flows'
//!   `rx[].late` summed, and the engine's `engine.missed` and
//!   `engine.overruns` (only once an engine is attached), and its
//!   `engine.writes_after_send` (blocks whose output came after the TX
//!   thread sent their stamps as silence, dstack #688), named `TX late`;
//! - its TX lanes' refused sends, cumulative: `tx[].send_errors` summed
//!   (packets lost after their retries; the retries themselves are the
//!   healthy case and not shown);
//! - the app's own part, once the app sets one
//!   ([`dstack::daemon::media::Media::set_app_status`]): `app.line`, a
//!   short text shown after the device's line, and `app.state`, `"ok"`,
//!   `"warn"` (orange) or `"error"` (red). Its other keys are the app's;
//! - where its mDNS runs, `mdns_via` (dstack #612: `service` through the
//!   PC's hub, `service_down` while the hub's link is down, `process` in
//!   the app), shown at the end of its line; it never colours the device
//!   (a PC with no hub yet is today's normal case: the hub's own line,
//!   [`crate::hub`], says what to do).
//!
//! The devices this PC should have ([`crate::expected`]) that no reading
//! names show as "expected, not running", red ([`Tracker::update_with`]).
//! dsend's far senders ([`crate::far`], no Dante device) add a line each
//! after them ([`Tracker::update_all`]).
//!
//! [`Tracker::update`] keeps each device's counts from the update before,
//! so the view shows how much they grew since (the first sight of a device
//! and a device that restarted show 0; while a status cannot be read, the
//! counts before it are kept). The colour is the worst device's
//! ([`Colour`]).

use std::collections::BTreeMap;

use dstack::announce::link::Via;

use dstack::subscribe::{SubState, SubStatus};
use serde_json::Value;

use crate::discover::Reading;

/// The icon's colour, worst last: the view's colour is the largest of its
/// devices'.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Colour {
    /// No dstack device on this PC.
    Grey,
    /// Every device is fine.
    Green,
    /// A subscribed channel receives nothing, a late count or the refused
    /// sends grew, or the app warns.
    Orange,
    /// A device's status cannot be read, its clock is not ready, the app
    /// reports an error, or an expected device is not running.
    Red,
}

/// What the tray shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub colour: Colour,
    /// One short line (a tray tooltip holds at most [`TOOLTIP_MAX`]).
    pub tooltip: String,
    /// One line per device, in the readings' order, then one per expected
    /// device not running; an app's part cut to [`APP_LINE_MAX`] (the
    /// menu's width is its longest item).
    pub lines: Vec<String>,
    /// The same lines with each app's part whole (dstack #507: the panel
    /// wraps them), in `lines`' order.
    pub whole: Vec<String>,
    /// Each line's colour (dstack #507: the panel's row), in `lines`' order.
    pub colours: Vec<Colour>,
}

impl View {
    /// The tooltip as the icon shows it: how many devices on its first line,
    /// which the icon's log has, and below what is wrong, whose counts may
    /// change every second.
    pub fn over(&self) -> String {
        self.tooltip.replacen(", ", "\n", 1)
    }
}

/// The longest tooltip, in UTF-16 units (Windows keeps 127 and a NUL).
pub const TOOLTIP_MAX: usize = 127;

/// The late counts and refused sends of a device, cumulative.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub late: u64,
    pub missed: u64,
    pub overruns: u64,
    /// The engine's `writes_after_send`.
    pub tx_late: u64,
    /// The TX lanes' `send_errors`, summed.
    pub send_errors: u64,
}

impl Counts {
    /// How much each count grew since `before`; a count that went down
    /// (the device restarted) grew by 0.
    pub fn since(self, before: Counts) -> Counts {
        Counts {
            late: self.late.saturating_sub(before.late),
            missed: self.missed.saturating_sub(before.missed),
            overruns: self.overruns.saturating_sub(before.overruns),
            tx_late: self.tx_late.saturating_sub(before.tx_late),
            send_errors: self.send_errors.saturating_sub(before.send_errors),
        }
    }
}

/// A device's status line, the fields the tray shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// The clock is ready (a missing field: not ready).
    pub ready: bool,
    /// `dsync` or `system`; `None` when missing.
    pub source: Option<String>,
    pub holdover: bool,
    /// RX channels with a subscription.
    pub subscribed: usize,
    /// Of them, the ones receiving.
    pub connected: usize,
    pub counts: Counts,
    /// The status has an engine part.
    pub engine: bool,
    /// The app's own part, when the status has one.
    pub app: Option<App>,
    /// Where its mDNS runs (`mdns_via`), when the status says.
    pub mdns_via: Option<Via>,
    /// How long its own mDNS socket has heard nobody, seconds
    /// (`mdns_deaf_s`, dstack #703): it is out of discovery.
    pub mdns_deaf_s: Option<u64>,
}

/// The app's own part of a status (`app`), the keys the tray reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    /// `line` ([`app_line`]), when it is text and not empty.
    pub line: Option<String>,
    /// `line` whole ([`app_flat`]: its control characters spaces, never
    /// cut), when it is text and not empty (dstack #507: the panel).
    pub whole: Option<String>,
    /// `state`, when it is one of the three words.
    pub state: Option<AppState>,
    /// `stale`: dstack's mark on a part its app's hook has not refreshed
    /// for over 3 s (the hook stalls); shown as a warning.
    pub stale: bool,
}

/// The app's `state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppState {
    Ok,
    Warn,
    Error,
}

/// The longest app line shown, in UTF-16 units (what a menu item and the
/// tooltip count).
pub const APP_LINE_MAX: usize = 64;

/// An app's `line` as the menu shows it: [`app_flat`], cut to
/// [`APP_LINE_MAX`].
pub fn app_line(raw: &str) -> String {
    clip(&app_flat(raw), APP_LINE_MAX)
}

/// An app's `line` on one line: each control character (a line break, a
/// tab) a space; never cut (the panel wraps it).
pub fn app_flat(raw: &str) -> String {
    raw.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The app part of a status's `app` value; `None` when it is no object.
pub fn app_of(v: &Value) -> Option<App> {
    let obj = v.as_object()?;
    let whole = obj
        .get("line")
        .and_then(Value::as_str)
        .map(app_flat)
        .filter(|l| !l.is_empty());
    let line = whole.as_deref().map(|w| clip(w, APP_LINE_MAX));
    let state = match obj.get("state").and_then(Value::as_str) {
        Some("ok") => Some(AppState::Ok),
        Some("warn") => Some(AppState::Warn),
        Some("error") => Some(AppState::Error),
        _ => None,
    };
    let stale = obj.get("stale") == Some(&Value::Bool(true));
    Some(App {
        line,
        whole,
        state,
        stale,
    })
}

/// A field as a number: a JSON number, or a bool as 0/1; `None` when
/// missing or neither.
fn num(v: Option<&Value>) -> Option<u64> {
    match v? {
        Value::Number(n) => n.as_u64(),
        Value::Bool(b) => Some(u64::from(*b)),
        _ => None,
    }
}

/// A flag field: a number other than 0, or `true`; missing is false.
fn flag(v: Option<&Value>) -> bool {
    num(v).is_some_and(|n| n != 0)
}

/// The status of `line`; `None` when it is no JSON object.
pub fn parse(line: &str) -> Option<Status> {
    let v: Value = serde_json::from_str(line).ok()?;
    let obj = v.as_object()?;
    let clock = obj.get("clock");
    let field = |part: Option<&Value>, key: &str| part.and_then(|p| p.get(key)).cloned();
    let statuses: Vec<u64> = obj
        .get("channels")
        .and_then(Value::as_array)
        .map(|chs| chs.iter().filter_map(|c| num(c.get("status"))).collect())
        .unwrap_or_default();
    let subscribed = statuses.iter().filter(|&&s| s != 0).count();
    let connected = statuses
        .iter()
        .filter_map(|&s| u32::try_from(s).ok())
        .filter_map(SubStatus::from_code)
        .filter(|s| s.state() == SubState::Connected)
        .count();
    let late = obj
        .get("rx")
        .and_then(Value::as_array)
        .map(|flows| flows.iter().filter_map(|f| num(f.get("late"))).sum())
        .unwrap_or(0);
    let send_errors = obj
        .get("tx")
        .and_then(Value::as_array)
        .map(|lanes| lanes.iter().filter_map(|l| num(l.get("send_errors"))).sum())
        .unwrap_or(0);
    let engine = obj.get("engine");
    Some(Status {
        ready: flag(field(clock, "ready").as_ref()),
        source: field(clock, "source").and_then(|s| s.as_str().map(str::to_string)),
        holdover: flag(field(clock, "holdover").as_ref()),
        subscribed,
        connected,
        counts: Counts {
            late,
            missed: num(field(engine, "missed").as_ref()).unwrap_or(0),
            overruns: num(field(engine, "overruns").as_ref()).unwrap_or(0),
            tx_late: num(field(engine, "writes_after_send").as_ref()).unwrap_or(0),
            send_errors,
        },
        engine: engine.is_some_and(Value::is_object),
        app: obj.get("app").and_then(app_of),
        mdns_via: obj
            .get("mdns_via")
            .and_then(Value::as_str)
            .and_then(Via::from_word),
        mdns_deaf_s: obj.get("mdns_deaf_s").and_then(Value::as_u64),
    })
}

/// The app's reason for `what` (`app error`), with its line when it has
/// one.
fn app_reason(what: &str, app: &App) -> String {
    match &app.line {
        Some(l) => format!("{what}: {l}"),
        None => what.to_string(),
    }
}

/// A device's colour and, unless green, why (the first reason by weight:
/// the clock, the app's error, a deaf mDNS socket, the subscriptions, the app's warning, its
/// stale part, the counts).
pub fn judge(status: &Status, grew: Counts) -> (Colour, Option<String>) {
    if !status.ready {
        return (Colour::Red, Some("clock not ready".into()));
    }
    let app = status.app.as_ref();
    if let Some(a) = app.filter(|a| a.state == Some(AppState::Error)) {
        return (Colour::Red, Some(app_reason("app error", a)));
    }
    if let Some(s) = status.mdns_deaf_s {
        let reason = format!("mDNS hears nobody for {s} s: others may not find the device");
        return (Colour::Orange, Some(reason));
    }
    let silent = status.subscribed.saturating_sub(status.connected);
    if silent > 0 {
        let reason = format!(
            "{silent} of {} subscriptions not connected",
            status.subscribed
        );
        return (Colour::Orange, Some(reason));
    }
    if let Some(a) = app.filter(|a| a.state == Some(AppState::Warn)) {
        return (Colour::Orange, Some(app_reason("app warning", a)));
    }
    if let Some(a) = app.filter(|a| a.stale) {
        return (Colour::Orange, Some(app_reason("app status stale", a)));
    }
    let grown = [
        ("late", grew.late),
        ("missed", grew.missed),
        ("overruns", grew.overruns),
        ("TX late", grew.tx_late),
        ("send errors", grew.send_errors),
    ];
    if let Some((what, n)) = grown.iter().find(|(_, n)| *n > 0) {
        return (Colour::Orange, Some(format!("{what} +{n}")));
    }
    (Colour::Green, None)
}

/// A device's line, its app part cut ([`App::line`]): the menu's.
pub fn line(name: &str, status: &Status, grew: Counts) -> String {
    line_with(
        name,
        status,
        grew,
        status.app.as_ref().and_then(|a| a.line.as_deref()),
    )
}

/// A device's line with its app part whole ([`App::whole`]): the panel's.
pub fn whole_line(name: &str, status: &Status, grew: Counts) -> String {
    line_with(
        name,
        status,
        grew,
        status.app.as_ref().and_then(|a| a.whole.as_deref()),
    )
}

/// A device's line ending in `app`, the app's part.
fn line_with(name: &str, status: &Status, grew: Counts, app: Option<&str>) -> String {
    let source = status.source.as_deref().unwrap_or("?");
    let ready = if status.ready { "ready" } else { "not ready" };
    let holdover = if status.holdover { ", holdover" } else { "" };
    let mut s = format!(
        "{name}: clock {source} {ready}{holdover}; RX {}/{} connected; late +{}",
        status.connected, status.subscribed, grew.late
    );
    if status.engine {
        s.push_str(&format!(
            "; missed +{}, overruns +{}",
            grew.missed, grew.overruns
        ));
    }
    if grew.tx_late > 0 {
        s.push_str(&format!("; TX late +{}", grew.tx_late));
    }
    if grew.send_errors > 0 {
        s.push_str(&format!("; send errors +{}", grew.send_errors));
    }
    if let Some(l) = app {
        s.push_str("; ");
        s.push_str(l);
    }
    if let Some(via) = status.mdns_via {
        s.push_str("; mDNS via ");
        s.push_str(via.word());
    }
    s
}

/// The line of an expected device that is not running.
pub fn missing_line(name: &str) -> String {
    format!("{name}: {NOT_RUNNING}")
}

/// Why an expected device is red.
pub const NOT_RUNNING: &str = "expected, not running";

/// Of `expected`, the names no reading has (case aside, as Dante names
/// compare), in `expected`'s order.
pub fn missing<'a>(readings: &[Reading], expected: &'a [String]) -> Vec<&'a str> {
    expected
        .iter()
        .filter(|e| !readings.iter().any(|(n, _)| n.eq_ignore_ascii_case(e)))
        .map(String::as_str)
        .collect()
}

/// `s` cut to at most `max` UTF-16 units (what Windows counts), never
/// inside a character.
pub fn clip(s: &str, max: usize) -> String {
    let mut units = 0;
    s.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= max
        })
        .collect()
}

/// The view's counts kept between updates (see the module).
#[derive(Debug, Default)]
pub struct Tracker {
    last: BTreeMap<String, Counts>,
}

impl Tracker {
    /// The view of `readings` (name, status line or why none), each
    /// device's counts kept for the next update. A device not in
    /// `readings` is forgotten.
    pub fn update(&mut self, readings: &[Reading]) -> View {
        self.update_with(readings, &[])
    }

    /// [`Tracker::update`] with the devices this PC should have: each
    /// expected name no reading has adds a line `<name>: expected, not
    /// running` after the devices' and is red.
    pub fn update_with(&mut self, readings: &[Reading], expected: &[String]) -> View {
        self.update_all(readings, expected, &[])
    }

    /// [`Tracker::update_with`] with dsend's far senders on this PC
    /// (dstack #543, [`crate::far`]): each adds its line after the
    /// expected devices', in its colour.
    pub fn update_all(
        &mut self,
        readings: &[Reading],
        expected: &[String],
        far: &[crate::far::Shown],
    ) -> View {
        let mut last = BTreeMap::new();
        let mut lines = Vec::with_capacity(readings.len());
        let mut whole = Vec::with_capacity(readings.len());
        let mut colours = Vec::with_capacity(readings.len());
        let mut worst: Option<(Colour, String)> = None;
        for ((name, reading), key) in readings.iter().zip(keys(readings)) {
            let parsed = match reading {
                Ok(text) => parse(text).ok_or_else(|| "the status is not JSON".to_string()),
                Err(e) => Err(e.clone()),
            };
            let (colour, reason) = match parsed {
                Ok(status) => {
                    let grew = self
                        .last
                        .get(&key)
                        .map_or(Counts::default(), |&before| status.counts.since(before));
                    last.insert(key, status.counts);
                    lines.push(line(name, &status, grew));
                    whole.push(whole_line(name, &status, grew));
                    judge(&status, grew)
                }
                Err(e) => {
                    // The counts before stay: what grew meanwhile shows once
                    // the status reads again.
                    if let Some(&before) = self.last.get(&key) {
                        last.insert(key, before);
                    }
                    lines.push(format!("{name}: status unreadable ({e})"));
                    whole.push(format!("{name}: status unreadable ({e})"));
                    (Colour::Red, Some("status unreadable".to_string()))
                }
            };
            colours.push(colour);
            let text = reason.map_or_else(|| "ok".to_string(), |r| format!("{name}: {r}"));
            if worst.as_ref().is_none_or(|(c, _)| colour > *c) {
                worst = Some((colour, text));
            }
        }
        let gone = missing(readings, expected);
        for name in &gone {
            lines.push(missing_line(name));
            whole.push(missing_line(name));
            colours.push(Colour::Red);
            if worst.as_ref().is_none_or(|(c, _)| Colour::Red > *c) {
                worst = Some((Colour::Red, missing_line(name)));
            }
        }
        for f in far {
            lines.push(f.line.clone());
            whole.push(f.whole.clone());
            colours.push(f.colour);
            if worst.as_ref().is_none_or(|(c, _)| f.colour > *c) {
                let why = if f.colour == Colour::Green {
                    "ok".to_string()
                } else {
                    f.line.clone()
                };
                worst = Some((f.colour, why));
            }
        }
        self.last = last;
        let n = readings.len() + gone.len() + far.len();
        let (colour, tooltip) = match worst {
            None => (Colour::Grey, "dstack: no devices on this PC".to_string()),
            Some((c, why)) => {
                let devices = if n == 1 { "device" } else { "devices" };
                (c, format!("dstack: {n} {devices}, {why}"))
            }
        };
        View {
            colour,
            tooltip: clip(&tooltip, TOOLTIP_MAX),
            lines,
            whole,
            colours,
        }
    }
}

/// The view as `dtray --print` writes it: the tooltip, then each line.
pub fn print_text(view: &View) -> String {
    let mut s = view.tooltip.clone();
    s.push('\n');
    for l in &view.lines {
        s.push_str(l);
        s.push('\n');
    }
    s
}

/// Every reading as one JSON object (the menu's Copy status): each name to
/// its status object, or to `{"error": <why>}`.
pub fn copy_json(readings: &[Reading]) -> String {
    let mut all = serde_json::Map::new();
    for ((_, reading), key) in readings.iter().zip(keys(readings)) {
        let v = match reading {
            Ok(text) => serde_json::from_str::<Value>(text)
                .unwrap_or_else(|_| serde_json::json!({ "error": "the status is not JSON" })),
            Err(e) => serde_json::json!({ "error": e }),
        };
        all.insert(key, v);
    }
    Value::Object(all).to_string()
}

/// Each reading's key: its name, and for a name already seen in
/// `readings` (two devices of one name on the PC) the name and its count,
/// `name (2)`, so neither device's counts or status hide the other's.
pub fn keys(readings: &[Reading]) -> Vec<String> {
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    readings
        .iter()
        .map(|(name, _)| {
            let n = seen.entry(name.as_str()).or_insert(0);
            *n += 1;
            if *n == 1 {
                name.clone()
            } else {
                format!("{name} ({n})")
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
