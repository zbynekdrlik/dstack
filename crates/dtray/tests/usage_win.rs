// SPDX-License-Identifier: MIT OR Apache-2.0

//! A program of its own: it changes an environment variable, and the usage
//! recorder is the process's.
//!
//! dstack #579 on Windows: real Win32 controls in a window whose procedure
//! hands every message to `dtray::usage_win::on_message`, as dtray's
//! windows do; each use shows in the record's summary (the read
//! `dtray-cli --usage` prints), labelled as the user saw it, and nothing a
//! control does not do (focus, the list opening, typed text) is recorded.
//! The Win32 stand-in of a Playwright test.
#![cfg(windows)]

use std::ptr::null;

use dtray::usage::{self, Action};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    NMHDR, TCIF_TEXT, TCITEMW, TCM_INSERTITEMW, TCM_SETCURSEL, TCN_SELCHANGE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BM_CLICK, BN_CLICKED, CB_ADDSTRING, CB_SETCURSEL, CBN_DROPDOWN, CBN_SELENDOK, CBS_DROPDOWNLIST,
    CreateWindowExW, DefWindowProcW, DestroyWindow, EN_CHANGE, RegisterClassW, SendMessageW,
    SetWindowTextW, WM_COMMAND, WM_NOTIFY, WNDCLASSW, WS_CHILD, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    dtray::usage_win::on_message("test", dtray::usage_win::same, msg, wp, lp);
    // SAFETY: the default handling.
    unsafe { DefWindowProcW(h, msg, wp, lp) }
}

fn child(parent: HWND, class: &str, text: &str, style: u32, id: usize) -> HWND {
    let (class, text) = (wide(class), wide(text));
    // SAFETY: valid strings and parent; the id rides in the menu handle.
    let h = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            text.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            0,
            0,
            200,
            200,
            parent,
            id as _,
            GetModuleHandleW(null()),
            null(),
        )
    };
    assert!(!h.is_null(), "{class:?} not created");
    h
}

fn command(parent: HWND, id: usize, code: u32, ctl: HWND) {
    // SAFETY: our window; the notification a control sends its parent.
    unsafe {
        SendMessageW(
            parent,
            WM_COMMAND,
            (code as usize) << 16 | id,
            ctl as LPARAM,
        )
    };
}

#[test]
fn every_control_s_use_shows_in_the_summary_by_its_notification_alone() {
    // The codes the pure classifier knows are winuser.h's.
    assert_eq!(usage::BN_CLICKED, BN_CLICKED);
    assert_eq!(usage::CBN_SELENDOK, CBN_SELENDOK);
    assert_eq!(usage::EN_CHANGE, EN_CHANGE);

    // SAFETY: plain calls (this test is its process's only one).
    unsafe { std::env::remove_var(usage::OFF_ENV) };
    let dir = tempfile::tempdir().unwrap();
    usage::start(dir.path().to_path_buf(), true);

    let class = wide("dtray_usage_test");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(proc_),
        // SAFETY: plain call.
        hInstance: unsafe { GetModuleHandleW(null()) },
        lpszClassName: class.as_ptr(),
        // SAFETY: plain data.
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: a filled class.
    assert_ne!(unsafe { RegisterClassW(&wc) }, 0);
    let title = wide("usage test");
    // SAFETY: the class registered above.
    let top = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            400,
            400,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            GetModuleHandleW(null()),
            null(),
        )
    };
    assert!(!top.is_null());

    // A button: its own text.
    let apply = child(top, "BUTTON", "Apply", 0, 7);
    // SAFETY: our button; BM_CLICK sends BN_CLICKED to the parent.
    unsafe { SendMessageW(apply, BM_CLICK, 0, 0) };

    // A picker after its label: the label and the item chosen.
    child(top, "STATIC", "Output:", 0, 4);
    let pick = child(top, "COMBOBOX", "", CBS_DROPDOWNLIST as u32, 5);
    for item in ["Speakers A", "Speakers B"] {
        let w = wide(item);
        // SAFETY: our combobox, a NUL-terminated string.
        unsafe { SendMessageW(pick, CB_ADDSTRING, 0, w.as_ptr() as LPARAM) };
    }
    // SAFETY: our combobox.
    unsafe { SendMessageW(pick, CB_SETCURSEL, 1, 0) };
    command(top, 5, CBN_DROPDOWN, pick);
    command(top, 5, CBN_SELENDOK, pick);

    // A field after its label: two edits within the span are one use, and
    // the text typed is not recorded.
    child(top, "STATIC", "Name:", 0, 8);
    let name = child(top, "EDIT", "", 0, 9);
    for text in ["secret-a", "secret-ab"] {
        let w = wide(text);
        // SAFETY: our edit.
        unsafe { SetWindowTextW(name, w.as_ptr()) };
        // The notification a typed key sends (a single-line edit sends one
        // for WM_SETTEXT too: then two a round, still one use).
        command(top, 9, EN_CHANGE, name);
    }

    // A tab: its text.
    let tabs = child(top, "SysTabControl32", "", 0, 11);
    for (i, t) in ["First", "Second"].iter().enumerate() {
        let mut w = wide(t);
        // SAFETY: plain data.
        let mut ti: TCITEMW = unsafe { std::mem::zeroed() };
        ti.mask = TCIF_TEXT;
        ti.pszText = w.as_mut_ptr();
        // SAFETY: our tab control and a filled item.
        unsafe { SendMessageW(tabs, TCM_INSERTITEMW, i, (&raw const ti) as LPARAM) };
    }
    // SAFETY: our tab control.
    unsafe { SendMessageW(tabs, TCM_SETCURSEL, 1, 0) };
    let n = NMHDR {
        hwndFrom: tabs,
        idFrom: 11,
        code: TCN_SELCHANGE,
    };
    // SAFETY: our window; the header the tab control sends.
    unsafe { SendMessageW(top, WM_NOTIFY, 11, (&raw const n) as LPARAM) };

    // A command with no control (a menu, an accelerator) is no use.
    // SAFETY: our window.
    unsafe { SendMessageW(top, WM_COMMAND, 2, 0) };

    let text = std::fs::read_to_string(usage::path_in(dir.path())).unwrap();
    assert!(!text.contains("secret"), "{text}");
    let mut got: Vec<(String, String, Vec<Action>, u64)> = usage::summary(&text)
        .into_iter()
        .map(|u| (u.control, u.label, u.actions, u.count))
        .collect();
    got.sort();
    assert_eq!(
        got,
        [
            ("11".into(), "Second".into(), vec![Action::Tab], 1),
            (
                "5".into(),
                "Output: Speakers B".into(),
                vec![Action::Choose],
                1
            ),
            ("7".into(), "Apply".into(), vec![Action::Click], 1),
            ("9".into(), "Name:".into(), vec![Action::Edit], 1),
        ],
        "{text}"
    );
    // SAFETY: our window.
    unsafe { DestroyWindow(top) };
}
