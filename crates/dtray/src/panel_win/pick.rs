// SPDX-License-Identifier: MIT OR Apache-2.0

//! A click on the panel (Win32 glue, split from `panel_win.rs`): an
//! Output pick asks the app to play there, through its device's status
//! port or, for a far dsend, its pick file (dstack #543), and stays shown
//! until the app reports it (`panel::shown_selection`); every other click
//! (a Latency or a switch pick, the checkbox, a button) becomes the
//! `panel::Command` its pure function decides (dstack #565), for the tray
//! to carry out. A picker applies on `CBN_SELENDOK` only, never on each
//! item the arrow keys pass in the open list (`CBN_SELCHANGE`).

use std::time::Instant;

use dtray::panel::{self, Command};
use dtray::{far, output, probe};
use windows_sys::Win32::UI::Controls::BST_CHECKED;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BN_CLICKED, CB_GETCURSEL, CBN_SELENDOK, SendMessageW,
};

use super::{
    ID_COPY, ID_FOOT_SETTINGS, ID_HUB_INSTALL, ID_QUIT, ID_SIGN_IN, LAT_PICK, PICK, RENAME, ROW,
    ROW_IDS, SETTINGS, SW_IDS, SW_PICK, SWITCH, State, item,
};

/// What a click asks.
pub(super) enum Click {
    /// The tray carries it out.
    Ask(Command),
    /// It failed here: the error's text.
    Failed(String),
    /// Open the rename dialog for this far row (dstack #543).
    Rename(Box<dtray::panel::rename::RenameRow>),
    /// Nothing (the item already chosen, a notification of no interest).
    None,
}

impl From<Option<Command>> for Click {
    fn from(c: Option<Command>) -> Self {
        c.map_or(Click::None, Click::Ask)
    }
}

/// The control `id`'s notification `code`, handled.
pub(super) fn clicked(st: &mut State, id: usize, code: u32) -> Click {
    if code == CBN_SELENDOK {
        let sel = selected(st, id);
        if let Some(k) = id.checked_sub(SWITCH) {
            return match (k % SW_IDS, sel) {
                (SW_PICK, Some(i)) => {
                    panel::switch_command(&st.content.switches, k / SW_IDS, i).into()
                }
                _ => Click::None,
            };
        }
        let Some(k) = id.checked_sub(ROW) else {
            return Click::None;
        };
        let row = k / ROW_IDS;
        return match (k % ROW_IDS, sel) {
            (PICK, Some(i)) => picked(st, row, i).map_or(Click::None, Click::Failed),
            (LAT_PICK, Some(i)) => st
                .content
                .rows
                .get(row)
                .and_then(|r| panel::latency_command(r, i))
                .into(),
            _ => Click::None,
        };
    }
    if code != BN_CLICKED {
        return Click::None;
    }
    match id {
        ID_SIGN_IN => {
            // SAFETY: our check box (it checked itself on the click).
            let state = unsafe { SendMessageW(item(st.hwnd, ID_SIGN_IN), BM_GETCHECK, 0, 0) };
            let checked = state == BST_CHECKED as isize;
            panel::sign_in_command(&st.content.sign_in, checked).into()
        }
        ID_COPY => Click::Ask(Command::Copy),
        ID_QUIT => Click::Ask(Command::Quit),
        ID_FOOT_SETTINGS => Click::Ask(Command::Settings),
        ID_HUB_INSTALL => panel::hub_command(&st.content.hub).into(),
        _ if (ROW..SWITCH).contains(&id) && (id - ROW) % ROW_IDS == SETTINGS => {
            Click::Ask(Command::Settings)
        }
        _ if (ROW..SWITCH).contains(&id) && (id - ROW) % ROW_IDS == RENAME => st
            .content
            .rows
            .get((id - ROW) / ROW_IDS)
            .and_then(|r| r.rename.clone())
            .map_or(Click::None, |r| Click::Rename(Box::new(r))),
        _ => Click::None,
    }
}

/// The item picked in the combobox `id`.
fn selected(st: &State, id: usize) -> Option<usize> {
    // SAFETY: our combobox.
    let sel = unsafe { SendMessageW(item(st.hwnd, id), CB_GETCURSEL, 0, 0) };
    usize::try_from(sel).ok()
}

/// A pick of item `i` on row `row`'s Output: the app asked to play there,
/// unless it already does; the error's text when the ask failed.
fn picked(st: &mut State, row: usize, i: usize) -> Option<String> {
    let r = st.content.rows.get(row)?;
    let o = r.output.as_ref()?;
    if o.selected == Some(i) {
        return None;
    }
    let choice = o.choices.get(i)?;
    // A far dsend (dstack #543): its pick file, which it takes at its
    // next wake; a device: its status port.
    let sent = match &r.pick {
        Some(path) => far::write_pick(path, &output::pick_words(choice.index, &choice.name))
            .map_err(|e| e.to_string()),
        None => probe::ask(
            st.devices.get(row)?.port,
            &output::request(choice.index, &choice.name),
        )
        .map(|_| ())
        .map_err(|e| e.to_string()),
    };
    match sent {
        Ok(()) => {
            st.pending = Some((r.name.clone(), i, Instant::now()));
            None
        }
        Err(e) => Some(format!("dtray: the output was not chosen: {e}")),
    }
}
