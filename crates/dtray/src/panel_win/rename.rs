// SPDX-License-Identifier: MIT OR Apache-2.0

//! The far row's rename dialog (Win32 glue; dstack #543 shape v3,
//! dcontroller#217, built in the far row's place by dstack #565): the new
//! Dante name in a field, "Check" (the plan), the planned receivers,
//! "Rename and re-route" / "Rename only" / "Cancel". Every decision is
//! `dtray::panel::rename`'s (`dialog_view`: what is shown and offered,
//! `choose`: what a button writes; a re-route only from its own button and
//! only when offered, the owner's ruling); this file shows the view,
//! writes the words to the sender's `<stem>.far.rename` and follows what
//! dsend reports each tick ([`feed`]).
//!
//! One dialog at a time, a plain top-level window, DPI unaware (fixed
//! pixels, Windows scales it), on the thread of the tray's message loop;
//! outside the mutation gate, as the rest of `panel_win`.

use std::cell::RefCell;

use dtray::far;
use dtray::panel::rename::{Choice, RenameRow, Stage, choose, dialog_view, next_id};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{COLOR_BTNFACE, HFONT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::EM_SETREADONLY;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BS_PUSHBUTTON, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, EN_CHANGE,
    ES_AUTOHSCROLL, GetWindowTextLengthW, GetWindowTextW, IDC_ARROW, IsDialogMessageW, LoadCursorW,
    MSG, RegisterClassW, SW_SHOW, SendMessageW, SetForegroundWindow, SetWindowTextW, ShowWindow,
    WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_SETFONT, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_EX_TOPMOST, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

/// The window's class.
const CLASS: &str = "dtray-rename";
/// A static's styles: wraps, `&` as itself.
const TEXT: u32 = 0x80;
/// The client area, pixels.
const W: i32 = 480;
const H: i32 = 300;

// Control ids. Esc and the closing button are IDCANCEL (`IsDialogMessageW`).
const ID_CLOSE: usize = 2;
const ID_HEAD: usize = 100;
const ID_NAME: usize = 101;
const ID_MESSAGE: usize = 102;
const ID_RECEIVERS: usize = 103;
const ID_CHECK: usize = 110;
const ID_REROUTE: usize = 111;
const ID_RENAME_ONLY: usize = 112;

thread_local! {
    static DIALOG: RefCell<Option<Dialog>> = const { RefCell::new(None) };
}

struct Dialog {
    hwnd: HWND,
    stage: Stage,
    /// The sender's rename part as dsend last showed it (none: gone).
    row: Option<RenameRow>,
    sender: String,
    /// The last plan id this dialog used, and its start's second (a new
    /// plan's id is past both, `next_id`).
    last_id: Option<u32>,
    seed: u32,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn item(h: HWND, id: usize) -> HWND {
    // SAFETY: plain call on our window.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetDlgItem(h, i32::try_from(id).unwrap_or(0))
    }
}

fn set_text(c: HWND, text: &str) {
    let t = wide(text);
    // SAFETY: our control, a NUL-terminated string.
    unsafe { SetWindowTextW(c, t.as_ptr()) };
}

fn text_of(c: HWND) -> String {
    // SAFETY: our control; the buffer holds the length and its NUL.
    unsafe {
        let len = GetWindowTextLengthW(c).max(0);
        let mut buf = vec![0u16; usize::try_from(len).unwrap_or(0) + 1];
        let n = GetWindowTextW(c, buf.as_mut_ptr(), len + 1);
        String::from_utf16_lossy(&buf[..usize::try_from(n).unwrap_or(0)])
    }
}

/// Opens the dialog for the far row `row` (or brings it up, now for that
/// sender), its field holding the bridge's Dante name now.
pub fn open(row: &RenameRow, font: HFONT) -> Result<(), String> {
    let open = DIALOG.with(|d| d.borrow().as_ref().map(|d| d.hwnd));
    if let Some(h) = open {
        DIALOG.with(|d| {
            if let Some(d) = d.borrow_mut().as_mut() {
                if d.sender != row.sender {
                    d.sender = row.sender.clone();
                    d.stage = Stage::Edit;
                    set_text(item(h, ID_NAME), row.dante_name.as_deref().unwrap_or(""));
                }
                d.row = Some(row.clone());
            }
        });
        refresh();
        // SAFETY: our window.
        unsafe { SetForegroundWindow(h) };
        return Ok(());
    }
    let h = create(font)?;
    let seed = u32::try_from(far::now_ms() / 1000).unwrap_or(u32::MAX);
    DIALOG.with(|d| {
        *d.borrow_mut() = Some(Dialog {
            hwnd: h,
            stage: Stage::Edit,
            row: Some(row.clone()),
            sender: row.sender.clone(),
            last_id: None,
            seed,
        })
    });
    set_text(item(h, ID_NAME), row.dante_name.as_deref().unwrap_or(""));
    refresh();
    // SAFETY: our window.
    unsafe {
        ShowWindow(h, SW_SHOW);
        SetForegroundWindow(h);
    }
    Ok(())
}

/// The tray's tick: the dialog's sender as dsend shows it now (`far`, the
/// tick's far senders; gone when none has its name).
pub fn feed(far: &[far::Shown]) {
    let found = DIALOG.with(|d| {
        let mut d = d.try_borrow_mut().ok()?;
        let d = d.as_mut()?;
        d.row = far
            .iter()
            .filter_map(|s| s.rename.as_ref())
            .find(|r| r.sender == d.sender)
            .cloned();
        Some(())
    });
    if found.is_some() {
        refresh();
    }
}

/// The dialog's keyboard handling (Tab, Enter, Esc).
pub fn dialog_message(msg: &MSG) -> bool {
    let Some(h) = DIALOG.with(|d| d.try_borrow().ok()?.as_ref().map(|d| d.hwnd)) else {
        return false;
    };
    // SAFETY: our window and a message GetMessageW filled.
    unsafe { IsDialogMessageW(h, msg) != 0 }
}

fn create(font: HFONT) -> Result<HWND, String> {
    // SAFETY: this program's module.
    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let class = wide(CLASS);
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: hinst,
        // SAFETY: a system cursor.
        hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
        hbrBackground: (COLOR_BTNFACE + 1) as usize as _,
        lpszClassName: class.as_ptr(),
        // SAFETY: the rest is plain data.
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: a filled class; registering twice fails harmlessly.
    unsafe { RegisterClassW(&wc) };
    let title = wide("dtray: rename the far bridge's Dante name");
    // The outer size for the client area: a caption and thin borders.
    let (ow, oh) = (W + 16, H + 39);
    // SAFETY: the class registered above; shown by `open`.
    let h = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            class.as_ptr(),
            title.as_ptr(),
            WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            ow,
            oh,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        )
    };
    if h.is_null() {
        return Err("the rename dialog was not created".into());
    }
    let ctl = |class: &str, text: &str, style: u32, id: usize, x, y, w, hh| {
        let (c, t) = (wide(class), wide(text));
        // SAFETY: a child of our window, its id as its menu handle.
        let c = unsafe {
            CreateWindowExW(
                0,
                c.as_ptr(),
                t.as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                x,
                y,
                w,
                hh,
                h,
                id as _,
                hinst,
                std::ptr::null(),
            )
        };
        if !c.is_null() && !font.is_null() {
            // SAFETY: our control and the panel's font.
            unsafe { SendMessageW(c, WM_SETFONT, font as WPARAM, 0) };
        }
    };
    let button = BS_PUSHBUTTON as u32 | WS_TABSTOP;
    ctl("STATIC", "", TEXT, ID_HEAD, 12, 12, W - 24, 36);
    ctl(
        "EDIT",
        "",
        WS_BORDER | WS_TABSTOP | ES_AUTOHSCROLL as u32,
        ID_NAME,
        12,
        52,
        W - 24 - 110,
        24,
    );
    ctl(
        "BUTTON",
        "Check",
        button,
        ID_CHECK,
        W - 12 - 100,
        51,
        100,
        26,
    );
    ctl("STATIC", "", TEXT, ID_MESSAGE, 12, 88, W - 24, 56);
    ctl("STATIC", "", TEXT, ID_RECEIVERS, 24, 146, W - 36, 96);
    let y = H - 12 - 28;
    ctl(
        "BUTTON",
        "Rename and re-route",
        button,
        ID_REROUTE,
        12,
        y,
        170,
        28,
    );
    ctl(
        "BUTTON",
        "Rename only",
        button,
        ID_RENAME_ONLY,
        190,
        y,
        130,
        28,
    );
    ctl(
        "BUTTON",
        "Cancel",
        button,
        ID_CLOSE,
        W - 12 - 100,
        y,
        100,
        28,
    );
    Ok(h)
}

/// The dialog set to its view (`dialog_view` of its stage, row and name).
fn refresh() {
    let Some((h, view, head)) = DIALOG.with(|d| {
        let d = d.try_borrow().ok()?;
        let d = d.as_ref()?;
        let typed = text_of(item(d.hwnd, ID_NAME));
        let view = dialog_view(&d.stage, d.row.as_ref(), &typed);
        let now = d
            .row
            .as_ref()
            .and_then(|r| r.dante_name.clone())
            .unwrap_or_else(|| "not known yet".to_string());
        let head = format!(
            "Far sender {}: its bridge's Dante name now is \"{now}\". The new name:",
            d.sender
        );
        Some((d.hwnd, view, head))
    }) else {
        return;
    };
    let set_if = |id: usize, text: &str| {
        let c = item(h, id);
        if text_of(c) != text {
            set_text(c, text);
        }
    };
    set_if(ID_HEAD, &head);
    set_if(ID_MESSAGE, &view.message);
    set_if(ID_RECEIVERS, &view.receivers);
    set_if(ID_CLOSE, view.close);
    // SAFETY: our controls.
    unsafe {
        EnableWindow(item(h, ID_CHECK), i32::from(view.check));
        EnableWindow(item(h, ID_REROUTE), i32::from(view.reroute));
        EnableWindow(item(h, ID_RENAME_ONLY), i32::from(view.rename_only));
        SendMessageW(
            item(h, ID_NAME),
            EM_SETREADONLY,
            usize::from(!view.editable),
            0,
        );
    }
}

/// A button `choice` clicked: what `choose` decides written to the
/// sender's rename file, the stage moved on; the error's text when the
/// write failed.
fn clicked(choice: Choice) -> Option<String> {
    let failed = DIALOG.with(|d| {
        let mut d = d.try_borrow_mut().ok()?;
        let d = d.as_mut()?;
        let typed = text_of(item(d.hwnd, ID_NAME));
        let id = next_id(d.last_id, d.row.as_ref(), d.seed);
        let (stage, words) = choose(&d.stage, choice, d.row.as_ref(), &typed, id)?;
        let path = d.row.as_ref()?.request.clone();
        match far::write_pick(&path, &words) {
            Ok(()) => {
                if choice == Choice::Check {
                    d.last_id = Some(id);
                }
                d.stage = stage;
                None
            }
            Err(e) => Some(format!("dtray: the rename request was not written: {e}")),
        }
    });
    refresh();
    failed
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = wp & 0xffff;
            let code = (wp >> 16) as u32;
            let failed = match (id, code) {
                (ID_CLOSE, _) => {
                    // SAFETY: our window.
                    unsafe { DestroyWindow(h) };
                    None
                }
                (ID_NAME, EN_CHANGE) => {
                    refresh();
                    None
                }
                (ID_CHECK, 0) => clicked(Choice::Check),
                (ID_REROUTE, 0) => clicked(Choice::Reroute),
                (ID_RENAME_ONLY, 0) => clicked(Choice::RenameOnly),
                _ => None,
            };
            if let Some(err) = failed {
                crate::win::message(&err);
            }
            0
        }
        WM_CLOSE => {
            // SAFETY: our window.
            unsafe { DestroyWindow(h) };
            0
        }
        WM_DESTROY => {
            DIALOG.with(|d| {
                if let Ok(mut d) = d.try_borrow_mut()
                    && d.as_ref().is_some_and(|d| d.hwnd == h)
                {
                    *d = None;
                }
            });
            0
        }
        // SAFETY: the default handling.
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}
