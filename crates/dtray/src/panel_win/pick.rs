// SPDX-License-Identifier: MIT OR Apache-2.0

//! A pick on the panel's Output picker (Win32 glue, split from
//! `panel_win.rs`): the app asked to play there, through its device's
//! status port or, for a far dsend, its pick file (dstack #543); the pick
//! shown until the app reports it (`panel::shown_selection`).

use std::time::Instant;

use dtray::{far, output, probe};
use windows_sys::Win32::UI::WindowsAndMessaging::{CB_GETCURSEL, SendMessageW};

use super::{PICK, ROW, ROW_IDS, State, item};

/// A pick on row `row`'s Output: the app asked to play there, unless it
/// already does.
pub(super) fn picked(st: &mut State, row: usize) -> Option<String> {
    let r = st.rows.get(row)?;
    let o = r.output.as_ref()?;
    let pick = item(st.hwnd, ROW + row * ROW_IDS + PICK);
    // SAFETY: our combobox.
    let sel = unsafe { SendMessageW(pick, CB_GETCURSEL, 0, 0) };
    let i = usize::try_from(sel).ok()?;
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
