// SPDX-License-Identifier: MIT OR Apache-2.0

//! The tray itself, the same on Windows and Linux: thin glue over the
//! library and `tray-icon`. Each [`Tray::tick`] (once a second, from the
//! OS's event loop: `win.rs`, `linux.rs`) refreshes discovery, reads every
//! local device and the expected ones, and shows [`Tracker`]'s view: the
//! icon's colour and its tooltip.
//!
//! What a click shows differs by OS:
//!
//! - **Windows** (dstack #565, owner 8.12.2026: one click model): the icon
//!   has no native menu. Both mouse buttons open the panel
//!   (`panel_win.rs`), which shows [`Tray::content`] ([`dtray::panel::content`]:
//!   every device with its latency and output pickers, the switches, the
//!   dasio settings button, start at sign-in, Copy status, Quit) and hands
//!   its clicks back as [`Command`]s to [`Tray::act`].
//! - **Linux** (`tray/menu_linux.rs`): AppIndicator shows only a menu on a click,
//!   never a window, so the native menu stays: a submenu per device (its
//!   latency values, an app's Output list), a line per expected device not
//!   running, a submenu per switch, Copy status, Exit.
//!
//! The icon itself (dstack #571): on Windows an add that fails (the
//! shell's notification area not answering at sign-in: ERROR_TIMEOUT 1460)
//! is no error. [`Tray::keep_icon`] tries it again on each tick when
//! [`dtray::retry`] says it is due (1 s, doubling to 30 s, for ever), a
//! change the shell refuses drops the icon and adds it again, and the
//! shell's `TaskbarCreated` (an Explorer start, `win.rs`) adds it again at
//! once. Only a change of state is logged. On Linux the icon is built once
//! (AppIndicator takes it whether a tray host runs or not).
//!
//! The PC's mDNS hub (dstack #612, [`dtray::hub`]): read every 5 ticks
//! (its status on 127.0.0.1:8712, on Windows the service's state when the
//! status does not answer), shown as one line (the panel above its
//! footer, the Linux menu above Copy status); its install runs
//! `dmdns.exe service install` elevated on a thread of its own (Windows,
//! `Tray::hub_done` hands the result back) or copies the commands for a
//! root shell (Linux).
//!
//! Both write through the same methods: a latency with
//! [`control::set_latency`] through [`dtray::arc::call`], a switch's
//! source with [`switches::set_live`]. The decisions (when to read
//! settings, whether a choice writes) are [`dtray::menu`]'s and
//! [`dtray::panel`]'s.

use std::net::{SocketAddr, SocketAddrV4};

use dstack::arc::control;
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use dtray::arc;
use dtray::discover::{self, Local, Reading, Scanner};
use dtray::menu::Known;
use dtray::model::{Colour, Tracker, View};
use dtray::switches::{self, Current, Switch};
use dtray::{expected, far, hub, icon};
#[cfg(windows)]
use dtray::{
    menu, model,
    panel::{self, Command, Content, SignIn},
    retry::{Note, Retry},
};

#[cfg(target_os = "linux")]
mod menu_linux;

/// What a click asks of the OS's glue.
pub enum Action {
    /// End the tray.
    Exit,
    /// Put this text (every device's status) on the clipboard.
    Copy(String),
    /// Show this error.
    Error(String),
    /// Open the dasio settings window (Windows, dstack #246).
    #[cfg(windows)]
    Settings,
    /// Set (`true`) or remove the user's start at sign-in (Windows,
    /// dstack #565).
    #[cfg(windows)]
    SignIn(bool),
}

/// One tick's input: the devices, their readings and the expected names.
struct Tick {
    devices: Vec<Local>,
    readings: Vec<Reading>,
    expected: Vec<String>,
    /// dsend's far senders (dstack #543).
    far: Vec<far::Shown>,
}

/// The switches' part: each switch's item, or the switch file's error.
type SwitchPart = Result<Vec<switches::Item>, String>;

/// The tray icon and what it shows.
pub struct Tray {
    scanner: Scanner,
    tracker: Tracker,
    known: Known,
    ticks: u32,
    now: Tick,
    shown: View,
    /// The switch file as last read, each switch's current source and
    /// the tick of that read.
    switch_file: Result<Vec<Switch>, String>,
    currents: Vec<Current>,
    switch_read: Option<u32>,
    /// The native menu (Linux).
    #[cfg(target_os = "linux")]
    menu: menu_linux::Menu,
    /// The device names of the PC's dasio instances, `None` without one
    /// (the panel's "dasio settings…" button, Windows).
    #[cfg(windows)]
    dasio: Option<Vec<String>>,
    /// The icon; on Windows none while the shell has not taken it yet
    /// (dstack #571: tried again by [`Tray::keep_icon`]).
    #[cfg(target_os = "linux")]
    icon: TrayIcon,
    #[cfg(windows)]
    icon: Option<TrayIcon>,
    /// The icon's tries (Windows, dstack #571).
    #[cfg(windows)]
    retry: Retry,
    /// The PC's mDNS hub as last read (dstack #612) and the tick of that
    /// read.
    hub: hub::Shown,
    hub_read: Option<u32>,
    /// The addresses the last read found the hub serving devices on:
    /// discovery goes through it there ([`Scanner::refresh_with`]).
    hub_linked: Vec<std::net::Ipv4Addr>,
    /// The elevated install's result while it runs (Windows, dstack #612).
    #[cfg(windows)]
    hub_job: Option<std::sync::mpsc::Receiver<Result<u32, String>>>,
}

impl Tray {
    /// The first tick and the icon. Must run on the thread of the OS's
    /// event loop (GTK's on Linux, after `gtk::init`).
    pub fn start() -> Result<Tray, String> {
        let mut scanner = Scanner::new();
        let mut tracker = Tracker::default();
        let mut known = Known::default();
        // The hub is read first: discovery starts through it where it
        // serves the PC's devices.
        let (hub, hub_linked) = read_hub(None);
        let now = tick(&mut scanner, &hub_linked);
        read_settings(&now.devices, &mut known, 0);
        let first = tracker.update_all(&now.readings, &now.expected, &now.far);
        // The switches are read from the first tick on: discovery has only
        // just started.
        let switch_file = switches::load(&switches::path());
        #[cfg(target_os = "linux")]
        let (menu, icon) = {
            let (menu, native) =
                menu_linux::Menu::first(&first, &now, &known, &part(&switch_file, &[]), &hub)?;
            let icon = TrayIconBuilder::new()
                .with_tooltip(&first.tooltip)
                .with_icon(tray_icon(first.colour)?)
                .with_menu(Box::new(native))
                .build()
                .map_err(|e| format!("the tray icon: {e}"))?;
            (menu, icon)
        };
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut tray = Tray {
            scanner,
            tracker,
            known,
            ticks: 0,
            now,
            shown: first,
            switch_file,
            currents: Vec::new(),
            switch_read: None,
            #[cfg(target_os = "linux")]
            menu,
            #[cfg(windows)]
            dasio: dasio_names(),
            #[cfg(target_os = "linux")]
            icon,
            #[cfg(windows)]
            icon: None,
            #[cfg(windows)]
            retry: Retry::new(far::now_ms()),
            hub,
            hub_read: Some(0),
            hub_linked,
            #[cfg(windows)]
            hub_job: None,
        };
        // On Windows the first add; a failure is tried again (dstack #571).
        #[cfg(windows)]
        tray.keep_icon(false);
        Ok(tray)
    }

    /// Adds the icon when it is missing and a try is due (dstack #571),
    /// built from the current view; `taskbar_created`: the shell's
    /// `TaskbarCreated` came (an Explorer start, which removed every
    /// icon), so the icon is dropped and added again at once, whatever
    /// tray-icon's own handler did. Never an error: a failed add is
    /// logged once per change of state and tried again later.
    #[cfg(windows)]
    pub fn keep_icon(&mut self, taskbar_created: bool) {
        let now = far::now_ms();
        if taskbar_created {
            tracing::info!(
                had_icon = self.icon.is_some(),
                "dtray: the taskbar was created (Explorer started); the tray icon is added again"
            );
            self.icon = None;
            self.retry.again_now(now);
        }
        if self.icon.is_some() || !self.retry.due(now) {
            return;
        }
        // No menu: both buttons open the panel (dstack #565), and
        // tray-icon then shows no popup on the right button.
        let built = tray_icon(self.shown.colour).and_then(|image| {
            TrayIconBuilder::new()
                .with_tooltip(&self.shown.tooltip)
                .with_icon(image)
                .build()
                .map_err(|e| e.to_string())
        });
        // The add may wait for the shell for seconds: the clock again.
        let after = far::now_ms();
        match built {
            Ok(icon) => {
                self.icon = Some(icon);
                log(&self.retry.shown(after));
            }
            Err(e) => {
                if let Some(note) = self.retry.failed(after, &e) {
                    log(&note);
                }
                tracing::debug!(
                    error = %e,
                    tries = self.retry.failures(),
                    "dtray: the tray icon's add failed"
                );
            }
        }
    }

    /// A change of the shown icon failed (`error`): the shell no longer
    /// has it (Explorer gone or hung), so it is dropped and added again
    /// when [`Retry::lost`] says (at once, or after a wait when it was lost
    /// again soon; `win.rs` calls [`Tray::keep_icon`] right after the
    /// tick, dstack #571).
    #[cfg(windows)]
    fn icon_lost(&mut self, error: String) {
        self.icon = None;
        log(&self.retry.lost(far::now_ms(), &error));
    }

    /// One tick: the devices read again and the icon, tooltip (and on
    /// Linux the menu) set to the new view.
    pub fn tick(&mut self) -> Result<(), String> {
        self.now = tick(&mut self.scanner, &self.hub_linked);
        self.ticks = self.ticks.wrapping_add(1);
        read_settings(&self.now.devices, &mut self.known, self.ticks);
        if switches::due(self.switch_read, self.ticks) {
            self.read_switches();
        }
        if hub::due(self.hub_read, self.ticks) {
            (self.hub, self.hub_linked) = read_hub(Some(&self.hub));
            self.hub_read = Some(self.ticks);
        }
        let v = self
            .tracker
            .update_all(&self.now.readings, &self.now.expected, &self.now.far);
        #[cfg(target_os = "linux")]
        {
            self.refresh_menu(&v)?;
            if v.colour != self.shown.colour {
                self.icon
                    .set_icon(Some(tray_icon(v.colour)?))
                    .map_err(|e| format!("the tray icon: {e}"))?;
            }
            if v.tooltip != self.shown.tooltip {
                self.icon
                    .set_tooltip(Some(&v.tooltip))
                    .map_err(|e| format!("the tooltip: {e}"))?;
            }
        }
        // On Windows a change the shell refuses is no error: the icon is
        // added again from the view (dstack #571). A missing icon is built
        // from `shown`, so it needs no change here.
        #[cfg(windows)]
        if let Some(icon) = &self.icon
            && let Err(e) = changed(icon, &self.shown, &v)
        {
            self.icon_lost(e);
        }
        self.shown = v;
        Ok(())
    }

    /// The switch file read again and each switch's receiver read
    /// ([`switches::read_live`]) at this tick.
    fn read_switches(&mut self) {
        self.switch_file = switches::load(&switches::path());
        self.currents = match &self.switch_file {
            Ok(all) => all
                .iter()
                .map(|sw| switches::current(sw, &switches::read_live(&self.scanner, sw)))
                .collect(),
            Err(_) => Vec::new(),
        };
        self.switch_read = Some(self.ticks);
    }

    /// Writes the latency `ns` to the device at `arc` and keeps the
    /// settings it reads back; the error's text when it failed.
    fn write_latency(&mut self, arc: SocketAddrV4, ns: u32) -> Result<(), String> {
        let s = arc::call(arc, |c| {
            control::set_latency(c, ns).map_err(|e| e.to_string())
        })
        .map_err(|err| format!("dtray: {}", dtray::menu::write_failed(ns, &err)))?;
        self.known.record(arc, Some(s), self.ticks);
        Ok(())
    }

    /// Chooses source `j` on switch `i` of the switch file: shown at once
    /// when it reads back on it; else the receiver is read again on the
    /// next tick and the error's text returned.
    fn choose_switch(&mut self, i: usize, j: usize) -> Result<(), String> {
        let Ok(all) = &self.switch_file else {
            return Ok(());
        };
        let Some((sw, wanted)) = all.get(i).and_then(|sw| Some((sw, sw.sources.get(j)?))) else {
            return Ok(());
        };
        match switches::set_live(&self.scanner, sw, wanted) {
            Ok(_) => {
                if let Some(c) = self.currents.get_mut(i) {
                    *c = Current::Source(j);
                }
                Ok(())
            }
            Err(err) => {
                self.switch_read = None;
                Err(format!("dtray: {err}"))
            }
        }
    }

    /// The local devices and their readings of the last tick (the
    /// settings window's status line, the panel's pick, Windows).
    #[cfg(windows)]
    pub fn last_tick(&self) -> (&[Local], &[Reading]) {
        (&self.now.devices, &self.now.readings)
    }

    /// dsend's far senders of the last tick (the rename dialog's sender,
    /// Windows, dstack #543).
    #[cfg(windows)]
    pub fn far(&self) -> &[far::Shown] {
        &self.now.far
    }

    /// The panel's content of the last tick (Windows, dstack #565), with
    /// the start at sign-in as the OS reads it.
    #[cfg(windows)]
    pub fn content(&self, sign_in: &SignIn) -> Content {
        let shapes = menu::shapes_of(&self.now.devices, &self.known, &self.now.readings);
        let switches = part(&self.switch_file, &self.currents);
        panel::content(&panel::Input {
            readings: &self.now.readings,
            view: &self.shown,
            far: &self.now.far,
            shapes: &shapes,
            switches: &switches,
            dasio: self.dasio.as_deref(),
            hub: &self.hub,
            sign_in,
            version: env!("CARGO_PKG_VERSION"),
        })
    }

    /// A click on the panel (Windows, dstack #565): a latency or a switch
    /// is written here; the rest is left to the OS's glue.
    #[cfg(windows)]
    pub fn act(&mut self, cmd: Command) -> Option<Action> {
        match cmd {
            Command::Latency { arc, ns } => self.write_latency(arc, ns).err().map(Action::Error),
            Command::Switch { switch, source } => {
                self.choose_switch(switch, source).err().map(Action::Error)
            }
            Command::Settings => Some(Action::Settings),
            Command::SignIn(on) => Some(Action::SignIn(on)),
            Command::InstallHub => self.install_hub().map(Action::Error),
            Command::Copy => Some(Action::Copy(model::copy_json(&self.now.readings))),
            Command::Quit => Some(Action::Exit),
        }
    }

    /// The panel's "Install or update the mDNS hub" (Windows, dstack #612):
    /// `dmdns.exe service install` from beside dtray, run as administrator
    /// (UAC asks) on a thread of its own, so the tray keeps ticking while
    /// the prompt and the install run; [`Tray::hub_done`] hands its
    /// result back. Why not, when it cannot start.
    #[cfg(windows)]
    fn install_hub(&mut self) -> Option<String> {
        if self.hub_job.is_some() {
            return Some("dtray: the mDNS hub's install still runs".to_string());
        }
        let dtray = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => return Some(format!("dtray: the program's path: {e}")),
        };
        let Some(exe) = hub::installer_next_to(&dtray) else {
            return Some(format!(
                "dtray: no {} next to dtray.exe: nothing to install",
                hub::binary_name()
            ));
        };
        // Checked again at the click: never a user-writable dmdns.exe run
        // as administrator.
        if let Err(why) = elevation(&dtray, &exe) {
            return Some(format!("dtray: the mDNS hub was not installed ({why})"));
        }
        tracing::info!(exe = %exe.display(), "dtray: the mDNS hub's install asked (elevated)");
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("dtray-hub-install".into())
            .spawn(move || {
                let ran = dtray::dasio::system::run_elevated(
                    &exe,
                    hub::INSTALL_ARGS,
                    hub::INSTALL_WAIT,
                    std::ptr::null_mut(),
                );
                let _sent = tx.send(ran);
            });
        match spawned {
            Ok(_) => {
                self.hub_job = Some(rx);
                None
            }
            Err(e) => Some(format!("dtray: the install's thread did not start: {e}")),
        }
    }

    /// The mDNS hub's install's result once it ended (Windows, dstack
    /// #612): logged, and the hub read again at the next tick.
    #[cfg(windows)]
    pub fn hub_done(&mut self) -> Option<Result<u32, String>> {
        use std::sync::mpsc::TryRecvError;
        let got = match self.hub_job.as_ref()?.try_recv() {
            Ok(ran) => ran,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                Err("the install's thread ended without a result".to_string())
            }
        };
        self.hub_job = None;
        self.hub_read = None;
        match &got {
            Ok(code) => tracing::info!(code, "dtray: the mDNS hub's install ended"),
            Err(e) => tracing::warn!(error = %e, "dtray: the mDNS hub was not installed"),
        }
        Some(got)
    }

    /// The icon's position and size in screen pixels, as the shell gives
    /// them to this thread's DPI context (the panel's anchor, Windows).
    #[cfg(windows)]
    pub fn icon_rect(&self) -> Option<(i32, i32, u32, u32)> {
        self.icon.as_ref()?.rect().map(|r| {
            (
                r.position.x.round() as i32,
                r.position.y.round() as i32,
                r.size.width,
                r.size.height,
            )
        })
    }
}

/// The device names of the PC's dasio instances (each config's `name`;
/// an unreadable config names none), `None` when it has no instance.
#[cfg(windows)]
fn dasio_names() -> Option<Vec<String>> {
    let all = dtray::dasio::instances(&dtray::dasio::root());
    (!all.is_empty()).then(|| {
        all.iter()
            .filter_map(|i| std::fs::read_to_string(i.config()).ok())
            .filter_map(|text| dtray::dasio::Fields::read(&text).ok())
            .map(|f| f.name)
            .collect()
    })
}

/// The PC's mDNS hub read (dstack #612): its status on 127.0.0.1, on
/// Windows the service's state when the status did not answer, and the
/// `dmdns` next to dtray; a changed line (from `was`) is logged. With it,
/// the addresses the hub serves devices on ([`hub::linked`]).
fn read_hub(was: Option<&hub::Shown>) -> (hub::Shown, Vec<std::net::Ipv4Addr>) {
    let status = hub::read_status(SocketAddr::V4(hub::STATUS_AT), hub::READ_WAIT);
    let linked = hub::linked(&status);
    let service = service_state(status.is_err());
    let exe = std::env::current_exe().ok();
    let installer = exe.as_deref().and_then(hub::installer_next_to);
    let refused = match (&exe, &installer) {
        (Some(dtray), Some(dmdns)) => elevation(dtray, dmdns).err(),
        _ => None,
    };
    let now = hub::shown(
        &hub::Seen {
            status,
            service,
            installer,
            refused,
        },
        env!("CARGO_PKG_VERSION"),
    );
    if was.map(|w| &w.line) != Some(&now.line) {
        tracing::info!(
            line = now.line,
            install = now.install,
            "dtray: the mDNS hub"
        );
    }
    (now, linked)
}

/// Whether the `dmdns` next to `dtray` may be run as administrator
/// (Windows: both under Program Files, [`hub::elevation`]).
#[cfg(windows)]
fn elevation(dtray: &std::path::Path, dmdns: &std::path::Path) -> Result<(), String> {
    let program_files = dtray::dasio::system::program_files().map(std::path::PathBuf::from);
    hub::elevation(dtray, dmdns, program_files.as_deref())
}

/// Linux runs nothing elevated (the commands are copied for a root shell).
#[cfg(not(windows))]
fn elevation(_dtray: &std::path::Path, _dmdns: &std::path::Path) -> Result<(), String> {
    Ok(())
}

/// The hub's service's state when `wanted` (Windows).
#[cfg(windows)]
fn service_state(wanted: bool) -> Option<hub::Service> {
    wanted.then(|| hub::service_of(dtray::dasio::service::state(hub::SERVICE)))
}

/// No service is read off Windows (the systemd unit serves the status).
#[cfg(not(windows))]
fn service_state(_wanted: bool) -> Option<hub::Service> {
    None
}

/// Discovery kept in step with the PC's addresses (a failure is tried
/// again on the next tick; through the PC's mDNS hub on the addresses
/// `hub` it serves devices on), then every local device's reading, the
/// expected devices and dsend's far senders.
fn tick(scanner: &mut Scanner, hub: &[std::net::Ipv4Addr]) -> Tick {
    let _failed = scanner.refresh_with(hub);
    let devices = scanner.devices();
    let readings = discover::read(&devices);
    let expected = expected::expected(&expected::devices_dir());
    let far = far::read(&far::dir(), far::now_ms());
    Tick {
        devices,
        readings,
        expected,
        far,
    }
}

/// Reads the settings of the devices [`Known::due`] names at `tick`; gone
/// devices are forgotten.
fn read_settings(devices: &[Local], known: &mut Known, tick: u32) {
    let arcs: Vec<SocketAddrV4> = devices.iter().map(|d| d.arc).collect();
    known.forget_gone(&arcs);
    for arc in known.due(&arcs, tick) {
        let read = arc::call(arc, |c| control::settings(c).map_err(|e| e.to_string())).ok();
        known.record(arc, read, tick);
    }
}

/// The switches' part from the file as read and each switch's current
/// source.
fn part(file: &Result<Vec<Switch>, String>, currents: &[Current]) -> SwitchPart {
    file.as_ref()
        .map(|all| switches::items(all, currents))
        .map_err(Clone::clone)
}

/// The shown icon set from view `was` to `now` (its colour, its tooltip),
/// each only when it changed; the shell's error as text (Windows).
#[cfg(windows)]
fn changed(icon: &TrayIcon, was: &View, now: &View) -> Result<(), String> {
    if now.colour != was.colour {
        icon.set_icon(Some(tray_icon(now.colour)?))
            .map_err(|e| format!("its colour: {e}"))?;
    }
    if now.tooltip != was.tooltip {
        icon.set_tooltip(Some(&now.tooltip))
            .map_err(|e| format!("its tooltip: {e}"))?;
    }
    Ok(())
}

/// A change of the icon's state in the tray's log (dstack #571).
#[cfg(windows)]
fn log(note: &Note) {
    if note.warn() {
        tracing::warn!("{}", note.line());
    } else {
        tracing::info!("{}", note.line());
    }
}

/// The icon in the view's colour ([`icon::rgba`]).
fn tray_icon(c: Colour) -> Result<Icon, String> {
    Icon::from_rgba(icon::rgba(c), icon::SIZE, icon::SIZE).map_err(|e| format!("the icon: {e}"))
}
