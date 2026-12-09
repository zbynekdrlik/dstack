// SPDX-License-Identifier: MIT OR Apache-2.0

//! The Win32 side of the usage record (dstack #579, [`crate::usage`]):
//! every window procedure with controls hands each message to
//! [`on_message`] first, so a control is recorded by its notification
//! alone, with no code of its own. Glue: the decisions are
//! [`crate::usage::action_of`] and [`crate::usage::Recorder`] (tested on
//! every OS); this file is excluded from the mutation gate (Windows only)
//! and tested on Windows CI (`tests/usage_win.rs`).
//!
//! - `WM_COMMAND` from a control (its handle in `lParam`): the action by
//!   the code, the control by its id folded by the window's `fold` (a
//!   panel row's ids to their part), the label: a button's own text; a
//!   picker's the label beside it (the STATIC created just before it) and
//!   the item chosen; an edit's the label beside it only (the text typed
//!   is never recorded).
//! - `WM_NOTIFY` `TCN_SELCHANGE`: the tab chosen, by its text.

use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::UI::Controls::{
    NMHDR, TCIF_TEXT, TCITEMW, TCM_GETCURSEL, TCM_GETITEMW, TCN_SELCHANGE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GW_HWNDPREV, GetClassNameW, GetWindow, GetWindowTextLengthW, GetWindowTextW, SendMessageW,
    WM_COMMAND, WM_NOTIFY,
};

use crate::usage::{self, Action};

/// Records the use `msg` is, if any, of a control of the window named
/// `window`; `fold` turns a control id into the id it is recorded under.
pub fn on_message(window: &str, fold: fn(usize) -> usize, msg: u32, wp: WPARAM, lp: LPARAM) {
    match msg {
        WM_COMMAND if lp != 0 => {
            let id = wp & 0xffff;
            let code = ((wp >> 16) & 0xffff) as u32;
            let Some(a) = usage::action_of(code) else {
                return;
            };
            let ctl = lp as HWND;
            let label = match a {
                Action::Click => text_of(ctl),
                Action::Choose => joined(&label_beside(ctl), &text_of(ctl)),
                _ => label_beside(ctl),
            };
            if id == 0 {
                tracing::warn!(
                    label,
                    "ui usage: a control of {window} has no id; give it one"
                );
            }
            usage::note(window, &usage::key_of(fold(id)), &label, a);
        }
        WM_NOTIFY if lp != 0 => {
            // SAFETY: the system's header for this message.
            let n = unsafe { &*(lp as *const NMHDR) };
            if n.code == TCN_SELCHANGE {
                usage::note(
                    window,
                    &usage::key_of(fold(n.idFrom)),
                    &tab_text(n.hwndFrom),
                    Action::Tab,
                );
            }
        }
        _ => {}
    }
}

/// Every id as it is.
pub fn same(id: usize) -> usize {
    id
}

fn joined(label: &str, item: &str) -> String {
    match (label.is_empty(), item.is_empty()) {
        (true, _) => item.to_string(),
        (false, true) => label.to_string(),
        (false, false) => format!("{label} {item}"),
    }
}

/// The window's text (a button's label, a picker's item shown).
fn text_of(h: HWND) -> String {
    // SAFETY: plain call on a window handle the system gave.
    let n = unsafe { GetWindowTextLengthW(h) };
    let Ok(n) = usize::try_from(n) else {
        return String::new();
    };
    let mut buf = vec![0u16; n + 1];
    // SAFETY: a buffer of the length given.
    let got = unsafe { GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..usize::try_from(got).unwrap_or(0).min(n)])
}

/// The text of the STATIC created just before `h` (its label), or none.
fn label_beside(h: HWND) -> String {
    // SAFETY: plain call; the sibling above in z-order is the one created
    // before it.
    let prev = unsafe { GetWindow(h, GW_HWNDPREV) };
    if prev.is_null() {
        return String::new();
    }
    let mut class = [0u16; 32];
    // SAFETY: a buffer of the length given.
    let n = unsafe { GetClassNameW(prev, class.as_mut_ptr(), class.len() as i32) };
    let class = String::from_utf16_lossy(&class[..usize::try_from(n).unwrap_or(0)]);
    if class.eq_ignore_ascii_case("static") {
        text_of(prev)
    } else {
        String::new()
    }
}

/// The text of the tab control `h`'s chosen tab.
fn tab_text(h: HWND) -> String {
    // SAFETY: a tab control's message.
    let i = unsafe { SendMessageW(h, TCM_GETCURSEL, 0, 0) };
    let Ok(i) = usize::try_from(i) else {
        return String::new();
    };
    let mut buf = [0u16; 128];
    // SAFETY: plain data, then the text buffer it names.
    let mut item: TCITEMW = unsafe { std::mem::zeroed() };
    item.mask = TCIF_TEXT;
    item.pszText = buf.as_mut_ptr();
    item.cchTextMax = buf.len() as i32;
    // SAFETY: a tab control and an item whose buffer outlives the call.
    let ok = unsafe { SendMessageW(h, TCM_GETITEMW, i, (&raw mut item) as LPARAM) };
    if ok == 0 || item.pszText.is_null() {
        return format!("tab {i}");
    }
    // The control may point the item at its own text instead of copying
    // it into ours: read where it points, at most our buffer's length.
    let mut text = Vec::new();
    for k in 0..buf.len() {
        // SAFETY: a NUL-terminated text (the control's or ours), read one
        // unit at a time and never past its NUL.
        let c = unsafe { *item.pszText.add(k) };
        if c == 0 {
            break;
        }
        text.push(c);
    }
    String::from_utf16_lossy(&text)
}
