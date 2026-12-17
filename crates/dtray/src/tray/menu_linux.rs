// SPDX-License-Identifier: MIT OR Apache-2.0

//! The tray's native menu on Linux (AppIndicator shows only a menu on a
//! click, never a window; on Windows both buttons open the panel instead,
//! dstack #565). Moved from `tray.rs` unchanged in what it shows: the
//! version, a submenu per device (its line; inside, its latency values,
//! [`dtray::latency::choices`], the configured one checked, and for an app
//! that offers outputs (dstack #139: dlisten) its Output list, the one in
//! use checked: choosing one sends `app output <n>` to the device,
//! [`probe::ask`], [`output::request`]), a line per expected device not
//! running and per far sender, a submenu per switch of the PC's switch
//! file (dstack #210) or the file's error, Copy status, Exit (the tray
//! only; the devices are other processes and keep running). The
//! decisions (when to build the menu again, whether a choice writes) are
//! [`dtray::menu`]'s.

use std::net::SocketAddrV4;

use tray_icon::menu::{
    CheckMenuItem, Menu as Native, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
};

use dtray::menu::{self, Known, Shape};
use dtray::model::{self, View};
use dtray::{hub, output, probe};

use super::{Action, SwitchPart, Tick, Tray, part};

/// The menu's fixed items.
struct Fixed {
    version: MenuItem,
    /// The PC's mDNS hub's line (dstack #612), and its install commands
    /// to the clipboard (enabled while the install is offered).
    hub: MenuItem,
    hub_copy: MenuItem,
    copy: MenuItem,
    exit: MenuItem,
}

impl Fixed {
    /// The hub's items set to `h` where they changed.
    fn set_hub(&self, h: &hub::Shown) {
        if self.hub.text() != h.line {
            self.hub.set_text(&h.line);
        }
        if self.hub_copy.is_enabled() != h.install {
            self.hub_copy.set_enabled(h.install);
        }
    }
}

/// The menu's items that change between builds.
#[derive(Default)]
struct Built {
    /// Each device's submenu, in the readings' order.
    devices: Vec<Submenu>,
    /// Each expected device not running (and far sender).
    missing: Vec<MenuItem>,
    /// Each latency item: the device's ARC and the value.
    choices: Vec<(MenuId, SocketAddrV4, u32)>,
    /// Each output item: the device's ARC and the request choosing it.
    outputs: Vec<(MenuId, SocketAddrV4, usize, String)>,
    /// Each switch's source item: the switch's and the source's index.
    switches: Vec<(MenuId, usize, usize)>,
}

impl Menu {
    /// What the item `id` is, for the usage record: its list's name and
    /// its text.
    fn kind_of(&self, id: &MenuId) -> (&'static str, String) {
        let (f, b) = (&self.fixed, &self.built);
        let (kind, label) = dtray::usage::menu_item(
            id,
            [
                (f.exit.id(), "exit"),
                (f.copy.id(), "copy"),
                (f.hub_copy.id(), "hub-install"),
            ],
            b.choices.iter().map(|(i, _, ns)| (i, *ns)),
            b.outputs.iter().map(|(i, _, _, r)| (i, r.as_str())),
            b.switches.iter().map(|(i, sw, src)| (i, *sw, *src)),
        );
        let text = match kind {
            "exit" => f.exit.text(),
            "copy" => f.copy.text(),
            "hub-install" => f.hub_copy.text(),
            _ => label,
        };
        (kind, text)
    }
}

impl Built {
    fn counts(&self) -> menu::Counts {
        menu::Counts {
            devices: self.devices.len(),
            missing: self.missing.len(),
        }
    }
}

/// The menu as built and what it was built from.
pub(super) struct Menu {
    fixed: Fixed,
    shapes: Vec<Shape>,
    built: Built,
    /// A choice was clicked: its item checked itself, so the next tick
    /// builds the menu again from what the device reads.
    forced: bool,
    /// The switches' part as built.
    switch_part: SwitchPart,
}

impl Menu {
    /// The first menu, for the first tick's view `v`.
    pub(super) fn first(
        v: &View,
        now: &Tick,
        known: &Known,
        switch_part: &SwitchPart,
        hub: &hub::Shown,
    ) -> Result<(Menu, Native), String> {
        let fixed = Fixed {
            version: MenuItem::new(format!("dstack {}", env!("CARGO_PKG_VERSION")), false, None),
            hub: MenuItem::new(&hub.line, false, None),
            hub_copy: MenuItem::new(hub::LINUX_ACTION, hub.install, None),
            copy: MenuItem::new("Copy status", true, None),
            exit: MenuItem::new("Exit (the devices keep running)", true, None),
        };
        let shapes = menu::shapes_of(&now.devices, known, &now.readings);
        let (native, built) = build(&fixed, v, &shapes, now.readings.len(), switch_part)?;
        Ok((
            Menu {
                fixed,
                shapes,
                built,
                forced: false,
                switch_part: switch_part.clone(),
            },
            native,
        ))
    }
}

impl Tray {
    /// The menu built again for the view `v` when its shape changed, else
    /// its texts set ([`menu::needs_rebuild`]).
    pub(super) fn refresh_menu(&mut self, v: &View) -> Result<(), String> {
        let new_part = part(&self.switch_file, &self.currents);
        let new_shapes = menu::shapes_of(&self.now.devices, &self.known, &self.now.readings);
        let devices = self.now.readings.len();
        self.menu.fixed.set_hub(&self.hub);
        let m = &mut self.menu;
        if new_part != m.switch_part
            || menu::needs_rebuild(
                m.forced,
                m.built.counts(),
                &m.shapes,
                &new_shapes,
                devices,
                v.lines.len(),
            )
        {
            let (native, built) = build(&m.fixed, v, &new_shapes, devices, &new_part)?;
            m.built = built;
            m.shapes = new_shapes;
            m.switch_part = new_part;
            m.forced = false;
            self.icon.set_menu(Some(Box::new(native)));
        } else {
            set_texts(&m.built, &v.lines, devices);
        }
        Ok(())
    }

    /// The menu clicks since the last call, handled: a latency, an output
    /// or a switch choice is written here; Exit, Copy status and a failed
    /// write are left to the OS's glue.
    pub fn menu_events(&mut self) -> Vec<Action> {
        let mut out = Vec::new();
        while let Ok(e) = MenuEvent::receiver().try_recv() {
            // Every item's use (dstack #579): by the list it is in.
            let (kind, label) = self.menu.kind_of(&e.id);
            dtray::usage::note("menu", kind, &label, dtray::usage::Action::Click);
            if e.id == *self.menu.fixed.exit.id() {
                // Clicks after Exit write nothing.
                out.push(Action::Exit);
                break;
            } else if e.id == *self.menu.fixed.copy.id() {
                out.push(Action::Copy(model::copy_json(&self.now.readings)));
            } else if e.id == *self.menu.fixed.hub_copy.id() {
                // The install commands for a root shell (dstack #612):
                // dtray elevates nothing on Linux.
                let installer = std::env::current_exe()
                    .ok()
                    .and_then(|e| hub::installer_next_to(&e));
                match installer {
                    Some(bin) => {
                        let unit = bin.with_file_name("dmdns.service").is_file();
                        out.push(Action::Copy(hub::linux_commands(
                            &bin,
                            unit,
                            env!("CARGO_PKG_VERSION"),
                        )));
                    }
                    None => out.push(Action::Error(
                        "dtray: no dmdns next to dtray: nothing to install".to_string(),
                    )),
                }
            } else if let Some(&(_, arc, ns)) = self
                .menu
                .built
                .choices
                .iter()
                .find(|(id, _, _)| *id == e.id)
            {
                self.menu.forced = true;
                if !menu::write_needed(&self.menu.shapes, arc, ns) {
                    continue;
                }
                if let Err(err) = self.write_latency(arc, ns) {
                    out.push(Action::Error(err));
                }
            } else if let Some((_, arc, index, request)) = self
                .menu
                .built
                .outputs
                .iter()
                .find(|(id, _, _, _)| *id == e.id)
            {
                let (arc, index) = (*arc, *index);
                // The item checked itself: the next tick builds the menu
                // from what the app reports.
                self.menu.forced = true;
                if !menu::output_needed(&self.menu.shapes, arc, index) {
                    continue;
                }
                let Some(port) = self
                    .now
                    .devices
                    .iter()
                    .find(|d| d.arc == arc)
                    .map(|d| d.port)
                else {
                    continue;
                };
                if let Err(err) = probe::ask(port, request) {
                    out.push(Action::Error(format!(
                        "dtray: the output was not chosen: {err}"
                    )));
                }
            } else if let Some(&(_, i, j)) = self
                .menu
                .built
                .switches
                .iter()
                .find(|(id, _, _)| *id == e.id)
            {
                // The item checked itself: the next tick builds the menu
                // from what the receiver reads.
                self.menu.forced = true;
                if let Err(err) = self.choose_switch(i, j) {
                    out.push(Action::Error(err));
                }
            }
        }
        out
    }
}

/// The view's lines into the built menu's items, where they changed:
/// the first `devices` into the device submenus, the rest into the
/// missing lines (their counts match: [`menu::needs_rebuild`]).
fn set_texts(built: &Built, lines: &[String], devices: usize) {
    for (sub, text) in built.devices.iter().zip(lines) {
        if sub.text() != *text {
            sub.set_text(text);
        }
    }
    for (item, text) in built.missing.iter().zip(lines.iter().skip(devices)) {
        if item.text() != *text {
            item.set_text(text);
        }
    }
}

/// The menu: the version, a submenu per device (its line, its latency
/// values), a line per expected device not running, a submenu per switch
/// (or the switch file's error), Copy status, Exit. `devices` is how many
/// of the view's lines are devices'.
fn build(
    fixed: &Fixed,
    v: &View,
    shapes: &[Shape],
    devices: usize,
    switch_part: &SwitchPart,
) -> Result<(Native, Built), String> {
    let menu = Native::new();
    let e = |r: Result<(), tray_icon::menu::Error>| r.map_err(|e| format!("the menu: {e}"));
    e(menu.append(&fixed.version))?;
    e(menu.append(&PredefinedMenuItem::separator()))?;
    let mut built = Built::default();
    if v.lines.is_empty() {
        e(menu.append(&MenuItem::new("No dstack device on this PC", false, None)))?;
    }
    for (text, shape) in v.lines.iter().take(devices).zip(shapes) {
        let sub = Submenu::new(text, true);
        if shape.choices.is_empty() {
            e(sub.append(&MenuItem::new("Latency: not known", false, None)))?;
        } else {
            e(sub.append(&MenuItem::new("Latency", false, None)))?;
        }
        for c in &shape.choices {
            let item = CheckMenuItem::new(&c.label, true, c.checked, None);
            built.choices.push((item.id().clone(), shape.arc, c.ns));
            e(sub.append(&item))?;
        }
        if !shape.outputs.is_empty() {
            e(sub.append(&PredefinedMenuItem::separator()))?;
            e(sub.append(&MenuItem::new("Output", false, None)))?;
        }
        for o in &shape.outputs {
            let item = CheckMenuItem::new(&o.label, true, o.checked, None);
            built.outputs.push((
                item.id().clone(),
                shape.arc,
                o.index,
                output::request(o.index, &o.name),
            ));
            e(sub.append(&item))?;
        }
        e(menu.append(&sub))?;
        built.devices.push(sub);
    }
    for text in v.lines.iter().skip(devices) {
        let item = MenuItem::new(text, false, None);
        e(menu.append(&item))?;
        built.missing.push(item);
    }
    match switch_part {
        Ok(items) if items.is_empty() => {}
        Ok(items) => {
            e(menu.append(&PredefinedMenuItem::separator()))?;
            for (i, item) in items.iter().enumerate() {
                let sub = Submenu::new(&item.text, true);
                for (j, (label, checked)) in item.sources.iter().enumerate() {
                    let it = CheckMenuItem::new(label, true, *checked, None);
                    built.switches.push((it.id().clone(), i, j));
                    e(sub.append(&it))?;
                }
                if let Some(note) = &item.note {
                    e(sub.append(&PredefinedMenuItem::separator()))?;
                    e(sub.append(&MenuItem::new(note, false, None)))?;
                }
                e(menu.append(&sub))?;
            }
        }
        Err(why) => {
            e(menu.append(&PredefinedMenuItem::separator()))?;
            e(menu.append(&MenuItem::new(format!("Switch file: {why}"), false, None)))?;
        }
    }
    e(menu.append(&PredefinedMenuItem::separator()))?;
    e(menu.append(&fixed.hub))?;
    e(menu.append(&fixed.hub_copy))?;
    e(menu.append(&PredefinedMenuItem::separator()))?;
    e(menu.append(&fixed.copy))?;
    e(menu.append(&fixed.exit))?;
    Ok((menu, built))
}
