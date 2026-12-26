// SPDX-License-Identifier: MIT OR Apache-2.0

//! The tray's menu on Linux, line by line (pure). A bar of Linux shows
//! only a menu on a click, never a window; on Windows both buttons open
//! the panel instead (dstack #565). It has: the version, a submenu per
//! device (its line; inside, its latency values with the configured one
//! marked and, for an app that offers outputs (dstack #139: dlisten), its
//! Output list with the one in use marked), a line per expected device
//! not running and per far sender, a submenu per switch of the PC's
//! switch file (dstack #210) or the file's error, the mDNS hub's line and
//! its install commands (dstack #612), Copy status, Exit (the tray only;
//! the devices are other processes and keep running).
//!
//! `wstack_tray` keeps the shown menu in step with it (dstack #698).

use wstack_tray::Line;

use super::Shape;
use crate::panel::Command;
use crate::{hub, output, switches};

/// What the menu is made from.
#[derive(Debug, Clone, Copy)]
pub struct Input<'a> {
    pub version: &'a str,
    /// The view's lines: the devices', in `shapes`' order, then the rest.
    pub lines: &'a [String],
    pub shapes: &'a [Shape],
    /// Each switch's part, or the switch file's error.
    pub switches: &'a Result<Vec<switches::Item>, String>,
    pub hub: &'a hub::Shown,
}

fn text(s: &str) -> Line<Command> {
    Line::Text(s.to_string())
}

/// The menu's lines.
pub fn lines(i: &Input) -> Vec<Line<Command>> {
    let mut out = vec![Line::Text(format!("dstack {}", i.version)), Line::Gap];
    if i.lines.is_empty() {
        out.push(text("No dstack device on this PC"));
    }
    out.extend(
        i.lines
            .iter()
            .zip(i.shapes)
            .map(|(line, shape)| Line::More(line.clone(), device(shape))),
    );
    out.extend(i.lines.iter().skip(i.shapes.len()).map(|l| text(l)));
    match i.switches {
        Ok(items) if items.is_empty() => {}
        Ok(items) => {
            out.push(Line::Gap);
            out.extend(items.iter().enumerate().map(|(n, item)| switch(n, item)));
        }
        Err(why) => out.extend([Line::Gap, Line::Text(format!("Switch file: {why}"))]),
    }
    out.extend([
        Line::Gap,
        text(&i.hub.line),
        if i.hub.install {
            Line::Does(hub::LINUX_ACTION.to_string(), Command::InstallHub)
        } else {
            text(hub::LINUX_ACTION)
        },
        Line::Gap,
        Line::Does("Copy status".to_string(), Command::Copy),
        Line::Does("Exit (the devices keep running)".to_string(), Command::Quit),
    ]);
    out
}

/// A device's submenu.
fn device(shape: &Shape) -> Vec<Line<Command>> {
    let mut out = vec![text(if shape.choices.is_empty() {
        "Latency: not known"
    } else {
        "Latency"
    })];
    let arc = shape.arc;
    out.extend(shape.choices.iter().map(|c| {
        let does = Command::Latency { arc, ns: c.ns };
        Line::Marked(c.label.clone(), c.checked, does)
    }));
    if !shape.outputs.is_empty() {
        out.extend([Line::Gap, text("Output")]);
    }
    out.extend(shape.outputs.iter().map(|o| {
        let does = Command::Output {
            arc,
            index: o.index,
            request: output::request(o.index, &o.name),
        };
        Line::Marked(o.label.clone(), o.checked, does)
    }));
    out
}

/// Switch `n`'s submenu.
fn switch(n: usize, item: &switches::Item) -> Line<Command> {
    let mut inside: Vec<_> = item
        .sources
        .iter()
        .enumerate()
        .map(|(source, (label, checked))| {
            Line::Marked(
                label.clone(),
                *checked,
                Command::Switch { switch: n, source },
            )
        })
        .collect();
    if let Some(note) = &item.note {
        inside.extend([Line::Gap, text(note)]);
    }
    Line::More(item.text.clone(), inside)
}

#[cfg(test)]
mod tests;
