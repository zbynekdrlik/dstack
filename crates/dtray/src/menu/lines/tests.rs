// SPDX-License-Identifier: MIT OR Apache-2.0

use std::net::{Ipv4Addr, SocketAddrV4};

use wstack_tray::Line::{self, Does, Gap, Marked, More, Text};

use super::{Input, lines};
use crate::hub;
use crate::latency::Choice;
use crate::menu::Shape;
use crate::model::Colour;
use crate::output::OutputChoice;
use crate::panel::Command;
use crate::switches::Item;

// A documentation address (RFC 5737) only.
const A: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 10), 4440);

fn hub(install: bool) -> hub::Shown {
    hub::Shown {
        line: "mDNS hub: runs".into(),
        colour: Colour::Green,
        install,
    }
}

/// The lines every menu ends with.
fn foot(install: bool) -> Vec<Line<Command>> {
    let copy = "Copy the mDNS hub's install commands".to_string();
    vec![
        Gap,
        Text("mDNS hub: runs".into()),
        if install {
            Does(copy, Command::InstallHub)
        } else {
            Text(copy)
        },
        Gap,
        Does("Copy status".into(), Command::Copy),
        Does("Exit (the devices keep running)".into(), Command::Quit),
    ]
}

fn menu(
    of: &[&str],
    shapes: &[Shape],
    switches: Result<Vec<Item>, String>,
    install: bool,
) -> Vec<Line<Command>> {
    let of: Vec<String> = of.iter().map(ToString::to_string).collect();
    lines(&Input {
        version: "1.2.3",
        lines: &of,
        shapes,
        switches: &switches,
        hub: &hub(install),
    })
}

#[test]
fn a_pc_without_a_device_says_so() {
    let mut want = vec![
        Text("dstack 1.2.3".into()),
        Gap,
        Text("No dstack device on this PC".into()),
    ];
    want.extend(foot(false));
    assert_eq!(menu(&[], &[], Ok(vec![]), false), want);
}

#[test]
fn a_device_has_its_latencies_and_outputs_and_the_rest_are_only_lines() {
    let choice = |ns, label: &str, checked| Choice {
        ns,
        label: label.into(),
        checked,
    };
    let output = |index, name: &str, label: &str, checked| OutputChoice {
        index,
        name: name.into(),
        label: label.into(),
        checked,
    };
    let shapes = [
        Shape {
            arc: A,
            choices: vec![
                choice(1_000_000, "1 ms", false),
                choice(2_000_000, "2 ms", true),
            ],
            outputs: vec![
                output(0, "Speakers", "Speakers", true),
                output(1, "HDMI long", "HDMI", false),
            ],
        },
        Shape {
            arc: A,
            choices: vec![],
            outputs: vec![],
        },
    ];
    let latency = |ns| Command::Latency { arc: A, ns };
    let plays = |index, request: &str| Command::Output {
        arc: A,
        index,
        request: request.into(),
    };
    let mut want = vec![
        Text("dstack 1.2.3".into()),
        Gap,
        More(
            "one".into(),
            vec![
                Text("Latency".into()),
                Marked("1 ms".into(), false, latency(1_000_000)),
                Marked("2 ms".into(), true, latency(2_000_000)),
                Gap,
                Text("Output".into()),
                Marked("Speakers".into(), true, plays(0, "app output 0 Speakers")),
                Marked("HDMI".into(), false, plays(1, "app output 1 HDMI long")),
            ],
        ),
        More("two".into(), vec![Text("Latency: not known".into())]),
        Text("three: expected, not running".into()),
    ];
    want.extend(foot(true));
    let of = ["one", "two", "three: expected, not running"];
    assert_eq!(menu(&of, &shapes, Ok(vec![]), true), want);
}

#[test]
fn a_switch_has_its_sources_and_a_bad_file_its_error() {
    let item = |note: Option<&str>| Item {
        text: "Room: Desk".into(),
        sources: vec![("Desk".into(), true), ("Stage".into(), false)],
        note: note.map(Into::into),
    };
    let source = |switch, source| Command::Switch { switch, source };
    let sources = |n| {
        vec![
            Marked("Desk".into(), true, source(n, 0)),
            Marked("Stage".into(), false, source(n, 1)),
        ]
    };
    let mut noted = sources(1);
    noted.extend([Gap, Text("not read".into())]);
    let got = menu(
        &[],
        &[],
        Ok(vec![item(None), item(Some("not read"))]),
        false,
    );
    let want = [
        Gap,
        More("Room: Desk".into(), sources(0)),
        More("Room: Desk".into(), noted),
        Gap,
    ];
    assert_eq!(got[3..7], want);
    let got = menu(&[], &[], Err("no label".into()), false);
    assert_eq!(got[3..6], [Gap, Text("Switch file: no label".into()), Gap]);
}
