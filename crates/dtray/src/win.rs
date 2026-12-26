// SPDX-License-Identifier: MIT OR Apache-2.0

//! The tray on Windows: the glue between the shared icon (`wstack_tray`,
//! dstack #698) and the PC's devices ([`Tray`]). The icon's thread calls
//! [`Turn::take`] with each click on it, which opens the panel
//! (`panel_win.rs`, dstack #507 and the one click model #565: the left and
//! the right button), and after its messages, at least every 100 ms: the
//! panel's clicks are carried out ([`Tray::act`]) and once a second the
//! devices are read. An error shows in a message box.
//!
//! The tray logs to [`dtray::tray_log_for`]
//! (`%LOCALAPPDATA%\dstack\dtray\dtray.log`, rotated as dsend's), `info`
//! by default, `RUST_LOG` as the devices read it.
//!
//! [`autostart`]: the user's Run value for `dtray --autostart on|off`.
//! [`attach_console`]: the shell's console for the command-line modes.

use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_SZ, RRF_RT_ANY, RegDeleteKeyValueW,
    RegGetValueW, RegSetKeyValueW,
};
use windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MSG, MessageBoxW,
};
use wstack_tray::{Button, Ended, Event, Message, Next, Place};

use dtray::panel::{self, Command, SignIn};

use crate::panel_win::Dpi;
use crate::tray::{Action, Tray};

/// How often the devices are read.
const TICK: Duration = Duration::from_secs(1);
/// What the log holds without `RUST_LOG`. The icon's own text has counts
/// that may change every second, and a copy holds every device's status.
const LOG: &str = "info,wstack_tray::bar=warn,wstack_tray::windows=warn";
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

/// The tray's log (dstack #571): [`dtray::tray_log_for`], the run before
/// kept and rotated by size ([`dlink::logfile`]); without the file the log
/// goes nowhere (a GUI-subsystem program has no stderr) and the tray still
/// runs.
fn start_log() {
    let path = dtray::tray_log_for(std::env::var_os("LOCALAPPDATA"), std::env::temp_dir());
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(LOG));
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

/// Runs the tray until Quit; a second start in the session leaves at once.
pub fn run() -> Result<(), String> {
    // The icon's window tells its place in physical pixels, as the panel
    // stands beside it; everything of dtray's own runs as before.
    let dpi = Dpi::per_monitor();
    let outer = dpi.outer();
    let mut turn = Turn {
        tray: None,
        next: Instant::now(),
        outer,
    };
    let ended = wstack_tray::Tray::new("dtray", dtray::icon::starting())
        .before(move |m| {
            let _dpi = Dpi::before(outer);
            dialogs_take(m)
        })
        .drive(move |event| turn.take(event))
        .map_err(|e| format!("the tray icon: {e}"))?;
    match ended {
        Ended::ByHand => tracing::info!("dtray: quit from the panel"),
        Ended::ByProgram => tracing::info!("dtray: another program ended the tray"),
        // Its log is the first one's.
        Ended::ThereIsOne => {}
    }
    Ok(())
}

/// Whether a window of dtray's own takes the message (`IsDialogMessage`).
fn dialogs_take(m: &Message) -> bool {
    let msg = MSG {
        hwnd: m.hwnd.0,
        message: m.message,
        wParam: m.wParam.0,
        lParam: m.lParam.0,
        time: m.time,
        pt: windows_sys::Win32::Foundation::POINT {
            x: m.pt.x,
            y: m.pt.y,
        },
    };
    crate::settings_win::dialog_message(&msg)
        || crate::panel_win::dialog_message(&msg)
        || crate::panel_win::rename::dialog_message(&msg)
}

/// What the icon's thread does for dtray.
struct Turn {
    /// None before the first turn, which only the session's one tray gets.
    tray: Option<Tray>,
    /// When the devices are read again.
    next: Instant,
    /// The thread's DPI awareness for dtray's own windows.
    outer: DPI_AWARENESS_CONTEXT,
}

impl Turn {
    fn take(&mut self, event: Option<Event<Command>>) -> Next<Command> {
        let _dpi = Dpi::before(self.outer);
        let now = Instant::now();
        let Some(tray) = &mut self.tray else {
            // Not earlier: a second start must not rotate the first's log.
            start_log();
            tracing::info!("{} starts the tray", dtray::version_line());
            dtray::usage::start(dtray::usage::dir(), true);
            let shown = self.tray.insert(Tray::start()).shown();
            self.next = now + TICK;
            return Next::Show(shown);
        };
        // Before the reads, which may take long: the panel tells a click
        // that closes it by the time since it lost the focus.
        if let Some(Event::Click(button, place)) = event {
            clicked(tray, button, place);
        }
        let ticked = now >= self.next;
        if ticked {
            self.next = now + TICK;
            tray.tick();
            feed(tray);
        }
        // A far row's "Rename…": its dialog, opened from here (DPI
        // unaware), never inside the panel's handling.
        if let Some(row) = crate::panel_win::take_rename()
            && let Err(err) = crate::panel_win::rename::open(&row)
        {
            message(&format!("dtray: {err}"));
        }
        for cmd in crate::panel_win::commands() {
            if carried_out(tray, cmd) {
                return Next::End;
            }
        }
        if ticked {
            Next::Show(tray.shown())
        } else {
            Next::Stay
        }
    }
}

/// The tick handed to dtray's open windows.
fn feed(tray: &mut Tray) {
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
}

/// A click on the icon: the left and the right button open or close the
/// panel (dstack #507, #565).
fn clicked(tray: &Tray, button: Button, place: Place) {
    if button == Button::Middle {
        return;
    }
    dtray::usage::note(
        "tray",
        "icon",
        &format!("{button:?}").to_lowercase(),
        dtray::usage::Action::Open,
    );
    let (devices, _) = tray.last_tick();
    if let Err(err) = crate::panel_win::toggle(place, || tray.content(&sign_in()), devices) {
        message(&format!("dtray: {err}"));
    }
}

/// A click on the panel carried out; `true` when the tray is to end.
fn carried_out(tray: &mut Tray, cmd: Command) -> bool {
    let failed = match tray.act(cmd) {
        None => None,
        Some(Action::Exit) if crate::settings_win::applying() => {
            message("dtray: a dasio settings apply is running; quit when it has ended.");
            None
        }
        Some(Action::Exit) => return true,
        Some(Action::Copy(text)) => {
            wstack_tray::copy(&text);
            None
        }
        Some(Action::Error(err)) => {
            message(&err);
            None
        }
        Some(Action::Settings) => {
            let (devices, readings) = tray.last_tick();
            crate::settings_win::open(devices, readings).err()
        }
        Some(Action::SignIn(on)) => autostart(on).err(),
    };
    if let Some(err) = failed {
        message(&format!("dtray: {err}"));
    }
    false
}
