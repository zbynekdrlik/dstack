// SPDX-License-Identifier: MIT OR Apache-2.0

//! The tray on Windows: the OS's glue around [`Tray`] (the icon, shared
//! with Linux). A thread timer wakes the message loop once a second for
//! [`Tray::tick`]; a click on the icon with either button opens the panel
//! (`panel_win.rs`, dstack #507 and the one click model #565:
//! [`dtray::panel::toggles`]), and the panel's clicks are carried out
//! after each message ([`Tray::act`]).
//! One tray a desktop session (the named mutex [`MUTEX`]). Copy status goes
//! to the Windows clipboard; an error shows in a message box.
//!
//! The tray icon is never an error (dstack #571): a failed add is tried
//! again ([`Tray::keep_icon`]), and a hidden top-level window hears the
//! shell's `TaskbarCreated` broadcast (an Explorer start) so the icon is
//! added again at once ([`watch_taskbar`]). The tray logs to
//! [`dtray::tray_log_for`] (`%LOCALAPPDATA%\dstack\dtray\dtray.log`,
//! rotated as dsend's), `info` by default, `RUST_LOG` as the devices read
//! it.
//!
//! [`autostart`]: the user's Run value for `dtray --autostart on|off`.
//! [`attach_console`]: the shell's console for the command-line modes.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, GetLastError, GlobalFree, HWND,
    LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_SZ, RRF_RT_ANY, RegDeleteKeyValueW,
    RegGetValueW, RegSetKeyValueW,
};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW,
    MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MSG, MSGFLT_ALLOW, MessageBoxW, RegisterClassW,
    RegisterWindowMessageW, SetTimer, TranslateMessage, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW,
    WS_POPUP,
};

use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};

use dtray::panel::{self, Button, SignIn};

use crate::tray::{Action, Tray};

/// The single-instance mutex of a desktop session.
const MUTEX: &str = r"Local\dtray";
/// The timer's period, ms.
const TICK_MS: u32 = 1000;
/// The user's key of programs started at logon.
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Attaches to the console of the process that started dtray, when it has
/// one (cmd, PowerShell), so a command-line mode's stdout and stderr reach
/// that shell ([`dtray::wants_console`], dstack #213); a handle the caller
/// already gave (a redirect) is kept. As dlisten and dsend do
/// (`dstack_endpoint::win::attach_console`).
pub fn attach_console() {
    // SAFETY: plain call; failing (no parent console: Explorer, the Run
    // value) changes nothing.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// An error box (the tray has no console).
pub fn message(text: &str) {
    let (t, c) = (wide(text), wide("dtray"));
    // SAFETY: valid NUL-terminated strings, no owner window.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            t.as_ptr(),
            c.as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}

/// An information box (a step that went well and asks the user for one
/// more: the mDNS hub installed, the apps to restart).
pub fn note(text: &str) {
    let (t, c) = (wide(text), wide("dtray"));
    // SAFETY: valid NUL-terminated strings, no owner window.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            t.as_ptr(),
            c.as_ptr(),
            MB_OK | MB_ICONINFORMATION,
        )
    };
}

/// Sets (`on`) or removes the user's Run value [`dtray::RUN_VALUE_NAME`]
/// for this program ([`dtray::run_value`]); removing one that is not
/// there is done.
pub fn autostart(on: bool) -> Result<(), String> {
    let (key, name) = (wide(RUN_KEY), wide(dtray::RUN_VALUE_NAME));
    if on {
        let exe = std::env::current_exe().map_err(|e| format!("the program's path: {e}"))?;
        let text = dtray::run_value(&exe)
            .ok_or_else(|| "the program's path is not valid Unicode".to_string())?;
        let value = wide(&text);
        let bytes = u32::try_from(value.len() * std::mem::size_of::<u16>())
            .map_err(|_| "the program's path is too long".to_string())?;
        // SAFETY: valid NUL-terminated strings; `bytes` covers `value` and
        // its NUL.
        let r = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                value.as_ptr().cast(),
                bytes,
            )
        };
        if r != ERROR_SUCCESS {
            return Err(format!("the Run value was not set (error {r})"));
        }
    } else {
        // SAFETY: valid NUL-terminated strings.
        let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
        if r != ERROR_SUCCESS && r != ERROR_FILE_NOT_FOUND {
            return Err(format!("the Run value was not removed (error {r})"));
        }
    }
    Ok(())
}

/// Whether `root`'s Run key holds dtray's value [`dtray::RUN_VALUE_NAME`]
/// (any type).
fn run_value_set(root: HKEY) -> bool {
    let (key, name) = (wide(RUN_KEY), wide(dtray::RUN_VALUE_NAME));
    // SAFETY: valid NUL-terminated strings; no buffer: only whether it is
    // there.
    let r = unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_ANY,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    r == ERROR_SUCCESS
}

/// The start at sign-in as the panel shows it (dstack #565): the user's
/// Run value (this program's `--autostart`), and the machine's (dasio's
/// installer, read only) read now.
fn sign_in() -> SignIn {
    panel::sign_in(
        run_value_set(HKEY_CURRENT_USER),
        run_value_set(HKEY_LOCAL_MACHINE),
    )
}

/// A tray-icon button as the panel's decision names it.
fn button_of(b: MouseButton) -> Button {
    match b {
        MouseButton::Left => Button::Left,
        MouseButton::Right => Button::Right,
        MouseButton::Middle => Button::Middle,
    }
}

/// The shell's `TaskbarCreated` message id (0 before [`watch_taskbar`]).
static TASKBAR_MESSAGE: AtomicU32 = AtomicU32::new(0);
/// Set by the watch window when the shell broadcast `TaskbarCreated`;
/// taken by the message loop ([`taskbar_created`]).
static TASKBAR_CREATED: AtomicBool = AtomicBool::new(false);

/// Whether the shell broadcast `TaskbarCreated` since the last call.
fn taskbar_created() -> bool {
    TASKBAR_CREATED.swap(false, Ordering::Relaxed)
}

/// The watch window's procedure: `TaskbarCreated` marks
/// [`TASKBAR_CREATED`]; every other message is the default's.
unsafe extern "system" fn taskbar_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let taskbar = TASKBAR_MESSAGE.load(Ordering::Relaxed);
    if taskbar != 0 && msg == taskbar {
        TASKBAR_CREATED.store(true, Ordering::Relaxed);
        return 0;
    }
    // SAFETY: the arguments Windows passed to this procedure.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

/// Starts hearing the shell's `TaskbarCreated` (dstack #571): Explorer
/// broadcasts it to every top-level window when its taskbar is created
/// (at sign-in, after a restart), and an icon added before is gone then.
/// A hidden top-level window of this thread (a message-only window gets
/// no broadcast), kept for the process's life; the message is allowed
/// through UIPI, so an elevated dtray hears a normal Explorer too.
fn watch_taskbar() -> Result<(), String> {
    let name = wide("TaskbarCreated");
    // SAFETY: a valid NUL-terminated string.
    let msg = unsafe { RegisterWindowMessageW(name.as_ptr()) };
    if msg == 0 {
        // SAFETY: plain call, right after the failure.
        let code = unsafe { GetLastError() };
        return Err(format!("RegisterWindowMessageW failed (error {code})"));
    }
    TASKBAR_MESSAGE.store(msg, Ordering::Relaxed);
    let class = wide("dtray_taskbar_watch");
    // SAFETY: plain call; this program's module.
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let wc = WNDCLASSW {
        lpfnWndProc: Some(taskbar_proc),
        hInstance: instance,
        lpszClassName: class.as_ptr(),
        // SAFETY: WNDCLASSW is plain data; the rest zero.
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: a filled class; Windows copies the name.
    if unsafe { RegisterClassW(&wc) } == 0 {
        // SAFETY: plain call, right after the failure.
        let code = unsafe { GetLastError() };
        return Err(format!("RegisterClassW failed (error {code})"));
    }
    // SAFETY: the class registered above; no parent (top-level), never
    // shown, never destroyed.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        // SAFETY: plain call, right after the failure.
        let code = unsafe { GetLastError() };
        return Err(format!("CreateWindowExW failed (error {code})"));
    }
    // SAFETY: the window above; no filter info asked.
    if unsafe { ChangeWindowMessageFilterEx(hwnd, msg, MSGFLT_ALLOW, std::ptr::null_mut()) } == 0 {
        // SAFETY: plain call, right after the failure.
        let code = unsafe { GetLastError() };
        tracing::warn!(
            error = code,
            "dtray: TaskbarCreated could not be allowed through UIPI; an elevated dtray may not hear it"
        );
    }
    Ok(())
}

/// The tray's log (dstack #571): [`dtray::tray_log_for`], the run before
/// kept and rotated by size ([`dlink::logfile`]); without the file the log
/// goes nowhere (a GUI-subsystem program has no stderr) and the tray still
/// runs.
fn start_log() {
    let path = dtray::tray_log_for(std::env::var_os("LOCALAPPDATA"), std::env::temp_dir());
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    // A log that does not open has nowhere to say so: the tray runs
    // without one.
    if let Ok(opened) = dlink::logfile::open(&path) {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(opened.file))
            .init();
        match dlink::logfile::start_line("dtray", &path, &opened.previous) {
            (true, line) => tracing::warn!("{line}"),
            (false, line) => tracing::info!("{line}"),
        }
    }
}

/// Runs the tray until Exit; a second start in the session leaves at once.
pub fn run() -> Result<(), String> {
    let name = wide(MUTEX);
    // SAFETY: a valid name; the handle is held until the process ends.
    let _mutex = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    // SAFETY: plain call, right after CreateMutexW.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return Ok(());
    }
    // After the mutex: a second start must not rotate the first's log.
    start_log();
    tracing::info!("{} starts the tray", dtray::version_line());
    dtray::usage::start(dtray::usage::dir(), true);
    if let Err(e) = watch_taskbar() {
        tracing::warn!(
            "dtray: the shell's TaskbarCreated is not heard ({e}); an icon an Explorer restart removed comes back only at its next change of colour or tooltip"
        );
    }
    let mut tray = Tray::start()?;
    // A thread timer: WM_TIMER in this thread's queue every TICK_MS.
    // SAFETY: no window, no callback.
    unsafe { SetTimer(std::ptr::null_mut(), 0, TICK_MS, None) };
    // SAFETY: MSG is plain data.
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        // SAFETY: a valid MSG; all of this thread's messages.
        let got = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
        if got == -1 {
            // SAFETY: plain call, right after GetMessageW failed.
            let code = unsafe { GetLastError() };
            return Err(format!(
                "the message loop failed (GetMessageW, error {code})"
            ));
        }
        if got == 0 {
            tracing::info!("dtray: the message loop ended (WM_QUIT)");
            return Ok(());
        }
        let timer = msg.message == WM_TIMER && msg.hwnd.is_null();
        if timer {
            tray.tick()?;
            let (devices, readings) = tray.last_tick();
            crate::settings_win::feed(devices, readings);
            if crate::panel_win::visible() {
                crate::panel_win::feed(tray.content(&sign_in()), devices);
            }
            crate::panel_win::rename::feed(tray.far());
            // The mDNS hub's install, once it ended (dstack #612).
            if let Some(ran) = tray.hub_done() {
                let text = dtray::hub::install_result(&ran);
                if let Ok(0) = ran {
                    note(&text);
                } else {
                    message(&text);
                }
            }
        } else if !crate::settings_win::dialog_message(&msg)
            && !crate::panel_win::dialog_message(&msg)
            && !crate::panel_win::rename::dialog_message(&msg)
        {
            // SAFETY: a message GetMessageW filled.
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        // The icon (dstack #571): a try when one is due (each tick), and
        // at once when the shell's taskbar was created again.
        let created = taskbar_created();
        if timer || created {
            tray.keep_icon(created);
        }
        // A click on the icon, either button: the panel (dstack #507,
        // #565: the icon has no menu, so the right button shows none).
        while let Ok(e) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button,
                button_state,
                ..
            } = e
                && panel::toggles(button_of(button), button_state == MouseButtonState::Up)
            {
                dtray::usage::note(
                    "tray",
                    "icon",
                    &format!("{button:?}").to_lowercase(),
                    dtray::usage::Action::Open,
                );
                let (devices, _) = tray.last_tick();
                let shown = crate::panel_win::toggle(
                    || tray.icon_rect(),
                    || tray.content(&sign_in()),
                    devices,
                );
                if let Err(err) = shown {
                    message(&format!("dtray: {err}"));
                }
            }
        }
        // A far row's "Rename…": its dialog, opened from here (DPI
        // unaware), never inside the panel's handling.
        if let Some(row) = crate::panel_win::take_rename()
            && let Err(err) = crate::panel_win::rename::open(&row)
        {
            message(&format!("dtray: {err}"));
        }
        for cmd in crate::panel_win::commands() {
            match tray.act(cmd) {
                None => {}
                Some(Action::Exit) if crate::settings_win::applying() => {
                    message("dtray: a dasio settings apply is running; quit when it has ended.");
                }
                Some(Action::Exit) => {
                    tracing::info!("dtray: quit from the panel");
                    return Ok(());
                }
                Some(Action::Copy(text)) => {
                    if let Err(err) = copy(&text) {
                        message(&format!("dtray: {err}"));
                    }
                }
                Some(Action::Error(err)) => message(&err),
                Some(Action::Settings) => {
                    let (devices, readings) = tray.last_tick();
                    if let Err(err) = crate::settings_win::open(devices, readings) {
                        message(&format!("dtray: {err}"));
                    }
                }
                Some(Action::SignIn(on)) => {
                    if let Err(err) = autostart(on) {
                        message(&format!("dtray: {err}"));
                    }
                }
            }
        }
    }
}

/// `text` on the clipboard as Unicode text.
fn copy(text: &str) -> Result<(), String> {
    let w = wide(text);
    let bytes = w.len() * std::mem::size_of::<u16>();
    // SAFETY: no owner window; every path below closes the clipboard once.
    if unsafe { OpenClipboard(std::ptr::null_mut()) } == 0 {
        return Err("the clipboard could not be opened".into());
    }
    // SAFETY: the clipboard is open (above); the memory is ours until
    // SetClipboardData takes it, and freed by us when it does not.
    let result = unsafe {
        EmptyClipboard();
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if mem.is_null() {
            Err("no memory for the clipboard".to_string())
        } else {
            let dst = GlobalLock(mem).cast::<u16>();
            if dst.is_null() {
                GlobalFree(mem);
                Err("the clipboard memory could not be locked".to_string())
            } else {
                std::ptr::copy_nonoverlapping(w.as_ptr(), dst, w.len());
                GlobalUnlock(mem);
                if SetClipboardData(u32::from(CF_UNICODETEXT), mem).is_null() {
                    GlobalFree(mem);
                    Err("the clipboard did not take the text".to_string())
                } else {
                    Ok(())
                }
            }
        }
    };
    // SAFETY: opened above.
    unsafe { CloseClipboard() };
    result
}
