// SPDX-License-Identifier: MIT OR Apache-2.0

//! The one panel's whole content (dstack #565, owner 8.12.2026: both
//! mouse buttons open the same panel, which holds everything the native
//! menu had). Pure, every platform; the binary's `panel_win.rs` only
//! renders a [`Content`] and turns a click into a [`Command`].
//!
//! - [`content`]: the header (the summary and dtray's version), a row per
//!   device ([`super::rows`], plus a device's Latency picker and the
//!   "dasio settings…" button on a dasio instance's row), the Switches
//!   section and the footer (start at sign-in, Copy status, Quit dtray).
//! - [`sign_in`]: the start at sign-in: the user's own entry is switched
//!   in the panel; a machine entry (dasio's installer) is shown read only.
//! - [`latency_command`], [`switch_command`], [`sign_in_command`]: what a
//!   pick asks of the tray; none for the item already chosen.
//! - [`toggles`]: which clicks on the icon open or close the panel.

use std::net::SocketAddrV4;

use crate::discover::Reading;
use crate::far;
use crate::latency::Choice;
use crate::menu::Shape;
use crate::model::{Colour, View};
use crate::switches::Item;

use super::{Row, rows};

/// A device's Latency picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatencyRow {
    /// The device's ARC (where a pick writes).
    pub arc: SocketAddrV4,
    /// Its values ([`crate::latency::choices`]); empty while its settings
    /// are not read ("Latency: not known").
    pub choices: Vec<Choice>,
    /// The item of its configured latency.
    pub selected: Option<usize>,
}

/// One switch of the PC's switch file ([`crate::switches::items`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchRow {
    /// `<label>: <state>`.
    pub text: String,
    /// Its sources' labels, the picker's items.
    pub sources: Vec<String>,
    /// The item of its current source.
    pub selected: Option<usize>,
    /// Why its receiver is unread, when it is.
    pub note: Option<String>,
}

/// The start at sign-in's checkbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignIn {
    pub checked: bool,
    /// The panel may change it (the user's own entry); a machine entry is
    /// shown read only.
    pub enabled: bool,
    /// Who owns a read-only entry.
    pub note: Option<String>,
}

/// The note under Quit dtray.
pub const QUIT_NOTE: &str =
    "Quit dtray ends the tray only: dsend, dlisten, dasio and the other devices keep running.";

/// What the panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Content {
    /// The worst state's colour and the summary (the tooltip's text).
    pub colour: Colour,
    pub summary: String,
    /// `dtray v<version>`.
    pub version: String,
    /// "No dstack device on this PC" when there is no row.
    pub empty: Option<String>,
    pub rows: Vec<Row>,
    /// The Switches section, or the switch file's error.
    pub switches: Vec<SwitchRow>,
    pub switch_error: Option<String>,
    /// The "dasio settings…" button in the footer: the PC has a dasio
    /// instance whose device no row shows.
    pub footer_settings: bool,
    pub sign_in: SignIn,
}

/// What [`content`] is built from: the tray's last tick.
#[derive(Debug, Clone, Copy)]
pub struct Input<'a> {
    pub readings: &'a [Reading],
    pub view: &'a View,
    pub far: &'a [far::Shown],
    /// Each device's menu shape, in the readings' order
    /// ([`crate::menu::shapes_of`]): its ARC and latency values.
    pub shapes: &'a [Shape],
    /// The switches' items, or the switch file's error.
    pub switches: &'a Result<Vec<Item>, String>,
    /// The device names of the PC's dasio instances; `None` when it has
    /// none (no "dasio settings…" button at all).
    pub dasio: Option<&'a [String]>,
    pub sign_in: &'a SignIn,
    /// dtray's version.
    pub version: &'a str,
}

/// The panel's content for `input` (module doc).
pub fn content(input: &Input<'_>) -> Content {
    Content {
        colour: input.view.colour,
        summary: String::new(),
        version: String::new(),
        empty: None,
        rows: rows(input.readings, input.view, input.far),
        switches: Vec::new(),
        switch_error: None,
        footer_settings: false,
        sign_in: input.sign_in.clone(),
    }
}

/// The start at sign-in: `machine` (the machine's Run entry, dasio's
/// installer) is shown checked and read only with its owner; otherwise
/// the user's own entry (`user`), which the panel switches.
pub fn sign_in(user: bool, machine: bool) -> SignIn {
    let _ = machine;
    SignIn {
        checked: user,
        enabled: true,
        note: None,
    }
}

/// What a click on the panel asks of the tray.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Write this latency to the device at `arc`.
    Latency { arc: SocketAddrV4, ns: u32 },
    /// Choose source `source` on switch `switch`.
    Switch { switch: usize, source: usize },
    /// Open the dasio settings window.
    Settings,
    /// Set (`true`) or remove the user's start at sign-in.
    SignIn(bool),
    /// Every device's status to the clipboard.
    Copy,
    /// End the tray (the devices keep running).
    Quit,
}

/// A pick of item `item` on `row`'s Latency picker: the write, none for
/// its configured value or no such item.
pub fn latency_command(row: &Row, item: usize) -> Option<Command> {
    let _ = (row, item);
    None
}

/// A pick of item `item` on switch `switch`'s picker: the source, none
/// for the current one or no such item.
pub fn switch_command(rows: &[SwitchRow], switch: usize, item: usize) -> Option<Command> {
    let _ = (rows, switch, item);
    None
}

/// The checkbox clicked to `checked`: the change, none when it is read
/// only or already so.
pub fn sign_in_command(s: &SignIn, checked: bool) -> Option<Command> {
    let _ = (s, checked);
    None
}

/// A mouse button on the tray icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

/// Whether a click opens or closes the panel: the left or the right
/// button let go (one surface for both, dstack #565).
pub fn toggles(button: Button, up: bool) -> bool {
    button == Button::Left && up
}

/// One row's part of the controls ([`content_shape`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowShape {
    pub name: String,
    /// The Output picker's labels.
    pub output: Option<Vec<String>>,
    /// The Latency picker's labels (empty: "not known").
    pub latency: Option<Vec<String>>,
    pub settings: bool,
}

/// What the panel's controls are built from; the panel builds them again
/// only when this changes, otherwise it sets their texts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentShape {
    pub rows: Vec<RowShape>,
    /// Each switch's sources.
    pub switches: Vec<Vec<String>>,
    pub footer_settings: bool,
}

/// [`ContentShape`] of `c`.
pub fn content_shape(c: &Content) -> ContentShape {
    let _ = c;
    ContentShape {
        rows: Vec::new(),
        switches: Vec::new(),
        footer_settings: false,
    }
}

#[cfg(test)]
mod tests;
