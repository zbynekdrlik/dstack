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
//! One dialog at a time, a plain top-level window. It is DPI unaware
//! (fixed pixels, Windows scales it) with its own message font: `win.rs`
//! opens it from the message loop ([`open`], after the panel queued it),
//! never inside the per-monitor panel's message handling, whose DPI
//! context the thread would take. The planned receivers sit in a
//! read-only list that scrolls, so every receiver a re-route moves can be
//! seen (up to 16). On the thread of the tray's message loop; outside the
//! mutation gate, as the rest of `panel_win`.

use std::cell::RefCell;
use std::time::Instant;

use dtray::far;
use dtray::panel::rename::{Choice, RenameRow, Stage, choose, dialog_view, next_id};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, CreateFontIndirectW, DeleteObject, HFONT, HGDIOBJ,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{EM_SETREADONLY, EM_SETSEL};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, IsWindowEnabled, SetFocus,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, BS_PUSHBUTTON, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW,
    DestroyWindow, EN_CHANGE, ES_AUTOHSCROLL, ES_MULTILINE, ES_READONLY, GetWindowTextLengthW,
    GetWindowTextW, IDC_ARROW, IsDialogMessageW, LoadCursorW, MSG, NONCLIENTMETRICSW,
    RegisterClassW, SPI_GETNONCLIENTMETRICS, SW_SHOW, SendMessageW, SetForegroundWindow,
    ShowWindow, SystemParametersInfoW, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_SETFONT, WNDCLASSW,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_TOPMOST, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use super::{item, set_text, wide};

/// The window's class.
const CLASS: &str = "dtray-rename";
/// A static's styles: wraps, `&` as itself.
const TEXT: u32 = 0x80;
/// The client area, pixels.
const W: i32 = 480;
const H: i32 = 360;
/// The window's styles (its outer size follows them, `AdjustWindowRectEx`).
const STYLE: u32 = WS_CAPTION | WS_SYSMENU;
const EX_STYLE: u32 = WS_EX_TOPMOST;

// Control ids. Enter is IDOK (1, Check when it is offered); Esc and the
// closing button are IDCANCEL (2), as `IsDialogMessageW` sends them.
const ID_OK: usize = 1;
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
    /// Its own message font (deleted with the window).
    font: HFONT,
    stage: Stage,
    /// When the stage began (`dialog_view`'s wait for dsend to take it).
    since: Instant,
    /// The sender's rename part as dsend last showed it (none: gone).
    row: Option<RenameRow>,
    sender: String,
    /// The last plan id this dialog used, and its start's second (a new
    /// plan's id is past both, `next_id`).
    last_id: Option<u32>,
    seed: u32,
}

impl Dialog {
    fn waited_ms(&self) -> u64 {
        u64::try_from(self.since.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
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

/// The message font at the system's DPI (the dialog is DPI unaware).
fn message_font() -> HFONT {
    // SAFETY: plain data.
    let mut m: NONCLIENTMETRICSW = unsafe { std::mem::zeroed() };
    m.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
    // SAFETY: a sized, writable structure.
    let ok =
        unsafe { SystemParametersInfoW(SPI_GETNONCLIENTMETRICS, m.cbSize, (&raw mut m).cast(), 0) };
    if ok == 0 {
        return std::ptr::null_mut();
    }
    // SAFETY: the font the system returned.
    unsafe { CreateFontIndirectW(&m.lfMessageFont) }
}

/// Opens the dialog for the far row `row` (or brings it up, now for that
/// sender), its field holding the bridge's Dante name now. From the
/// message loop only (module doc).
pub fn open(row: &RenameRow) -> Result<(), String> {
    let open = DIALOG.with(|d| {
        let mut d = d.borrow_mut();
        let d = d.as_mut()?;
        let other = d.sender != row.sender;
        if other {
            d.sender = row.sender.clone();
            d.stage = Stage::Edit;
            d.since = Instant::now();
        }
        d.row = Some(row.clone());
        Some((d.hwnd, other))
    });
    let h = match open {
        Some((h, other)) => {
            if other {
                set_text(item(h, ID_NAME), row.dante_name.as_deref().unwrap_or(""));
            }
            h
        }
        None => {
            let font = message_font();
            let h = create(font).inspect_err(|_| {
                if !font.is_null() {
                    // SAFETY: the font made above, set on no control.
                    unsafe { DeleteObject(font as HGDIOBJ) };
                }
            })?;
            let seed = u32::try_from(far::now_ms() / 1000).unwrap_or(u32::MAX);
            DIALOG.with(|d| {
                *d.borrow_mut() = Some(Dialog {
                    hwnd: h,
                    font,
                    stage: Stage::Edit,
                    since: Instant::now(),
                    row: Some(row.clone()),
                    sender: row.sender.clone(),
                    last_id: None,
                    seed,
                })
            });
            set_text(item(h, ID_NAME), row.dante_name.as_deref().unwrap_or(""));
            // SAFETY: our window.
            unsafe { ShowWindow(h, SW_SHOW) };
            h
        }
    };
    refresh();
    let name = item(h, ID_NAME);
    // SAFETY: our window and field: the name selected, ready to type over.
    unsafe {
        SetForegroundWindow(h);
        SetFocus(name);
        SendMessageW(name, EM_SETSEL, 0, -1);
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
    // The outer size for the client area, at this thread's DPI (unaware).
    let mut outer = RECT {
        left: 0,
        top: 0,
        right: W,
        bottom: H,
    };
    // SAFETY: a valid RECT; the window's own styles.
    unsafe { AdjustWindowRectEx(&mut outer, STYLE, 0, EX_STYLE) };
    // SAFETY: the class registered above; shown by `open`.
    let h = unsafe {
        CreateWindowExW(
            EX_STYLE,
            class.as_ptr(),
            title.as_ptr(),
            STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            outer.right - outer.left,
            outer.bottom - outer.top,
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
            // SAFETY: our control and the dialog's font.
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
    ctl("STATIC", "", TEXT, ID_MESSAGE, 12, 88, W - 24, 92);
    ctl(
        "EDIT",
        "",
        WS_BORDER | WS_VSCROLL | WS_TABSTOP | (ES_MULTILINE | ES_READONLY) as u32,
        ID_RECEIVERS,
        12,
        184,
        W - 24,
        116,
    );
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

/// The dialog set to its view (`dialog_view` of its stage, row, name and
/// wait).
fn refresh() {
    let Some((h, view, head)) = DIALOG.with(|d| {
        let d = d.try_borrow().ok()?;
        let d = d.as_ref()?;
        let typed = text_of(item(d.hwnd, ID_NAME));
        let view = dialog_view(&d.stage, d.row.as_ref(), &typed, d.waited_ms());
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
    // A multiline edit breaks lines at CR LF.
    set_if(ID_RECEIVERS, &view.receivers.replace('\n', "\r\n"));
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
        // A button that held the focus and is no longer offered: the
        // keyboard goes on from the closing button.
        let focus = GetFocus();
        if !focus.is_null() && IsWindowEnabled(focus) == 0 {
            SetFocus(item(h, ID_CLOSE));
        }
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
        let (stage, words) = choose(&d.stage, choice, d.row.as_ref(), &typed, id, d.waited_ms())?;
        let path = d.row.as_ref()?.request.clone();
        match far::write_pick(&path, &words) {
            Ok(()) => {
                if choice == Choice::Check {
                    d.last_id = Some(id);
                }
                d.stage = stage;
                d.since = Instant::now();
                None
            }
            Err(e) => Some(format!("dtray: the rename request was not written: {e}")),
        }
    });
    refresh();
    failed
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Every control's use (dstack #579): by its notification alone.
    dtray::usage_win::on_message("rename", dtray::usage_win::same, msg, wp, lp);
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
                // Enter: Check, when the view offers it (`choose` decides).
                (ID_OK, 0) | (ID_CHECK, 0) => clicked(Choice::Check),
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
            let font = DIALOG.with(|d| {
                let mut d = d.try_borrow_mut().ok()?;
                if d.as_ref().is_some_and(|d| d.hwnd == h) {
                    d.take().map(|d| d.font)
                } else {
                    None
                }
            });
            if let Some(f) = font.filter(|f| !f.is_null()) {
                // SAFETY: the dialog's own font; its controls are going.
                unsafe { DeleteObject(f as HGDIOBJ) };
            }
            0
        }
        // SAFETY: the default handling.
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}
