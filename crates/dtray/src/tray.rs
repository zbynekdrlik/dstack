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
//! Both write through the same methods: a latency with
//! [`control::set_latency`] through [`dtray::arc::call`], a switch's
//! source with [`switches::set_live`]. The decisions (when to read
//! settings, whether a choice writes) are [`dtray::menu`]'s and
//! [`dtray::panel`]'s.

use std::net::SocketAddrV4;

use dstack::arc::control;
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use dtray::arc;
use dtray::discover::{self, Local, Reading, Scanner};
use dtray::menu::Known;
use dtray::model::{Colour, Tracker, View};
use dtray::switches::{self, Current, Switch};
use dtray::{expected, far, icon};
#[cfg(windows)]
use dtray::{
    menu, model,
    panel::{self, Command, Content, SignIn},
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
    icon: TrayIcon,
}

impl Tray {
    /// The first tick and the icon. Must run on the thread of the OS's
    /// event loop (GTK's on Linux, after `gtk::init`).
    pub fn start() -> Result<Tray, String> {
        let mut scanner = Scanner::new();
        let mut tracker = Tracker::default();
        let mut known = Known::default();
        let now = tick(&mut scanner);
        read_settings(&now.devices, &mut known, 0);
        let first = tracker.update_all(&now.readings, &now.expected, &now.far);
        // The switches are read from the first tick on: discovery has only
        // just started.
        let switch_file = switches::load(&switches::path());
        let builder = TrayIconBuilder::new()
            .with_tooltip(&first.tooltip)
            .with_icon(tray_icon(first.colour)?);
        #[cfg(target_os = "linux")]
        let (menu, builder) = {
            let (menu, native) =
                menu_linux::Menu::first(&first, &now, &known, &part(&switch_file, &[]))?;
            (menu, builder.with_menu(Box::new(native)))
        };
        // On Windows no menu: both buttons open the panel (dstack #565),
        // and tray-icon then shows no popup on the right button.
        let icon = builder.build().map_err(|e| format!("the tray icon: {e}"))?;
        Ok(Tray {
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
            icon,
        })
    }

    /// One tick: the devices read again and the icon, tooltip (and on
    /// Linux the menu) set to the new view.
    pub fn tick(&mut self) -> Result<(), String> {
        self.now = tick(&mut self.scanner);
        self.ticks = self.ticks.wrapping_add(1);
        read_settings(&self.now.devices, &mut self.known, self.ticks);
        if switches::due(self.switch_read, self.ticks) {
            self.read_switches();
        }
        let v = self
            .tracker
            .update_all(&self.now.readings, &self.now.expected, &self.now.far);
        #[cfg(target_os = "linux")]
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
            Command::Copy => Some(Action::Copy(model::copy_json(&self.now.readings))),
            Command::Quit => Some(Action::Exit),
        }
    }

    /// The icon's position and size in screen pixels, as the shell gives
    /// them to this thread's DPI context (the panel's anchor, Windows).
    #[cfg(windows)]
    pub fn icon_rect(&self) -> Option<(i32, i32, u32, u32)> {
        self.icon.rect().map(|r| {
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

/// Discovery kept in step with the PC's addresses (a failure is tried
/// again on the next tick), then every local device's reading, the
/// expected devices and dsend's far senders.
fn tick(scanner: &mut Scanner) -> Tick {
    let _failed = scanner.refresh();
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

/// The icon in the view's colour ([`icon::rgba`]).
fn tray_icon(c: Colour) -> Result<Icon, String> {
    Icon::from_rgba(icon::rgba(c), icon::SIZE, icon::SIZE).map_err(|e| format!("the icon: {e}"))
}
