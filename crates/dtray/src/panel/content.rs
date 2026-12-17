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
use crate::latency::Choice;
use crate::menu::Shape;
use crate::model::{Colour, View};
use crate::switches::Item;
use crate::{far, hub};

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
    /// The PC's mDNS hub (dstack #612): its line above the footer, with
    /// the "Install or update the mDNS hub" button when offered.
    pub hub: hub::Shown,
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
    /// The PC's mDNS hub as last read ([`hub::shown`]).
    pub hub: &'a hub::Shown,
    pub sign_in: &'a SignIn,
    /// dtray's version.
    pub version: &'a str,
}

/// The text of a PC with no row.
const EMPTY: &str = "No dstack device on this PC";

/// The note of a machine entry (dasio's installer writes it, for every
/// user; the panel never changes it).
const MACHINE_NOTE: &str = "Started at every user's sign-in by dasio's installer (a machine \
                            entry, read only here)";

/// The panel's content for `input` (module doc).
pub fn content(input: &Input<'_>) -> Content {
    let mut rows = rows(input.readings, input.view, input.far);
    for (i, row) in rows.iter_mut().enumerate() {
        // Only a device (a reading) has an ARC; the rows after the
        // readings are expected devices and far senders.
        if i < input.readings.len()
            && let Some(shape) = input.shapes.get(i)
        {
            row.latency = Some(LatencyRow {
                arc: shape.arc,
                selected: shape.choices.iter().position(|c| c.checked),
                choices: shape.choices.clone(),
            });
        }
        row.settings = input.dasio.is_some_and(|names| {
            i < input.readings.len() && names.iter().any(|n| n.eq_ignore_ascii_case(&row.name))
        });
    }
    let footer_settings = input.dasio.is_some() && !rows.iter().any(|r| r.settings);
    let (switches, switch_error) = match input.switches {
        Ok(items) => (items.iter().map(switch_row).collect(), None),
        Err(why) => (Vec::new(), Some(format!("Switch file: {why}"))),
    };
    Content {
        colour: input.view.colour,
        summary: input.view.tooltip.clone(),
        version: format!("dtray v{}", input.version),
        empty: rows.is_empty().then(|| EMPTY.to_string()),
        rows,
        switches,
        switch_error,
        footer_settings,
        hub: input.hub.clone(),
        sign_in: input.sign_in.clone(),
    }
}

/// A switch's menu item as its picker.
fn switch_row(item: &Item) -> SwitchRow {
    SwitchRow {
        text: item.text.clone(),
        sources: item
            .sources
            .iter()
            .map(|(label, _)| label.clone())
            .collect(),
        selected: item.sources.iter().position(|(_, on)| *on),
        note: item.note.clone(),
    }
}

/// The start at sign-in: `machine` (the machine's Run entry, dasio's
/// installer) is shown checked and read only with its owner; otherwise
/// the user's own entry (`user`), which the panel switches.
pub fn sign_in(user: bool, machine: bool) -> SignIn {
    if machine {
        SignIn {
            checked: true,
            enabled: false,
            note: Some(MACHINE_NOTE.to_string()),
        }
    } else {
        SignIn {
            checked: user,
            enabled: true,
            note: None,
        }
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
    /// Install or update the PC's mDNS hub (dstack #612: `dmdns.exe
    /// service install` from beside dtray, elevated).
    InstallHub,
    /// Every device's status to the clipboard.
    Copy,
    /// End the tray (the devices keep running).
    Quit,
}

/// A pick of item `item` on `row`'s Latency picker: the write, none for
/// its configured value or no such item.
pub fn latency_command(row: &Row, item: usize) -> Option<Command> {
    let l = row.latency.as_ref()?;
    let c = l.choices.get(item)?;
    (!c.checked).then_some(Command::Latency {
        arc: l.arc,
        ns: c.ns,
    })
}

/// A pick of item `item` on switch `switch`'s picker: the source, none
/// for the current one or no such item.
pub fn switch_command(rows: &[SwitchRow], switch: usize, item: usize) -> Option<Command> {
    let sw = rows.get(switch)?;
    (item < sw.sources.len() && sw.selected != Some(item)).then_some(Command::Switch {
        switch,
        source: item,
    })
}

/// The checkbox clicked to `checked`: the change, none when it is read
/// only or already so.
pub fn sign_in_command(s: &SignIn, checked: bool) -> Option<Command> {
    (s.enabled && checked != s.checked).then_some(Command::SignIn(checked))
}

/// The hub's button clicked: the install, none when it is not offered (a
/// click that raced a refresh that took the button away).
pub fn hub_command(h: &hub::Shown) -> Option<Command> {
    h.install.then_some(Command::InstallHub)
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
    up && button != Button::Middle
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
    /// The far row's "Rename…" button (dstack #543).
    pub rename: bool,
}

/// What the panel's controls are built from; the panel builds them again
/// only when this changes, otherwise it sets their texts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentShape {
    pub rows: Vec<RowShape>,
    /// Each switch's sources.
    pub switches: Vec<Vec<String>>,
    pub footer_settings: bool,
    /// The hub's install button.
    pub hub_install: bool,
}

/// [`ContentShape`] of `c`.
pub fn content_shape(c: &Content) -> ContentShape {
    ContentShape {
        rows: super::shape(&c.rows)
            .into_iter()
            .zip(&c.rows)
            .map(|((name, output), r)| RowShape {
                name,
                output,
                latency: r
                    .latency
                    .as_ref()
                    .map(|l| l.choices.iter().map(|c| c.label.clone()).collect()),
                settings: r.settings,
                rename: r.rename.is_some(),
            })
            .collect(),
        switches: c.switches.iter().map(|s| s.sources.clone()).collect(),
        footer_settings: c.footer_settings,
        hub_install: c.hub.install,
    }
}

#[cfg(test)]
mod tests;
