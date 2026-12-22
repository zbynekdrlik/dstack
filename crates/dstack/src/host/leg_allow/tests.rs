// SPDX-License-Identifier: MIT OR Apache-2.0

use std::net::Ipv4Addr;

use super::*;

const IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 7);
const LUID: u64 = 1_689_399_733_518_336;

fn progs() -> Vec<String> {
    vec![
        r"c:\program files\dstack\dmdns.exe".to_string(),
        r"c:\program files\songplayer\songplayer.exe".to_string(),
    ]
}

/// The bind keys on the address a socket named (never a wildcard bind:
/// resolume-snv, 22.12.2026); the send on the address and the
/// interface; the receive (multicast's local address is its group) and the
/// IPv6 send and receive on the interface (the trial of 18.12.2026).
#[test]
fn each_layer_blocks_where_the_trial_showed_it_holds() {
    assert_eq!(blocks(Layer::BindV4, IP, LUID), vec![On::Named(IP)]);
    assert_eq!(
        blocks(Layer::ConnectV4, IP, LUID),
        vec![On::Address(IP), On::Interface(LUID)]
    );
    assert_eq!(blocks(Layer::RecvV4, IP, LUID), vec![On::Interface(LUID)]);
    assert_eq!(blocks(Layer::BindV6, IP, LUID), vec![On::Named(IP)]);
    assert_eq!(
        blocks(Layer::ConnectV6, IP, LUID),
        vec![On::Interface(LUID)]
    );
    assert_eq!(blocks(Layer::RecvV6, IP, LUID), vec![On::Interface(LUID)]);
}

/// Per layer its Blocks, then a Permit per program, in order; 7 Blocks in
/// all, every description unique, Blocks at weight 0 and Permits at 15.
#[test]
fn the_plan_is_blocks_then_permits_per_layer() {
    let p = plan(IP, LUID, &progs());
    assert_eq!(p.len(), 7 + 6 * 2);
    assert_eq!(
        p[0],
        Filter {
            layer: Layer::BindV4,
            action: Action::Block(On::Named(IP))
        }
    );
    assert_eq!(
        p[1],
        Filter {
            layer: Layer::BindV4,
            action: Action::Permit(progs()[0].clone())
        }
    );
    assert_eq!(p[3].action, Action::Block(On::Address(IP)));
    assert_eq!(p[4].action, Action::Block(On::Interface(LUID)));
    assert_eq!(p[3].layer, Layer::ConnectV4);
    let blocks = p
        .iter()
        .filter(|f| matches!(f.action, Action::Block(_)))
        .count();
    assert_eq!(blocks, 7);
    let mut d: Vec<String> = p.iter().map(Filter::describe).collect();
    d.sort();
    d.dedup();
    assert_eq!(d.len(), p.len());
    for f in &p {
        let want = match f.action {
            Action::Block(_) => 0,
            Action::Permit(_) => 15,
        };
        assert_eq!(f.weight(), want, "{f:?}");
    }
}

#[test]
fn descriptions_name_layer_action_and_key() {
    let b = Filter {
        layer: Layer::ConnectV4,
        action: Action::Block(On::Interface(LUID)),
    };
    assert_eq!(
        b.describe(),
        "dstack leg-allow: connect_v4 block udp,tcp on interface 1689399733518336"
    );
    let n = Filter {
        layer: Layer::BindV4,
        action: Action::Block(On::Named(IP)),
    };
    assert_eq!(
        n.describe(),
        "dstack leg-allow: bind_v4 block udp,tcp bound to 192.0.2.7 by name"
    );
    let a = Filter {
        layer: Layer::RecvV6,
        action: Action::Block(On::Address(IP)),
    };
    assert_eq!(
        a.describe(),
        "dstack leg-allow: recv_v6 block udp,tcp on address 192.0.2.7"
    );
    let p = Filter {
        layer: Layer::BindV6,
        action: Action::Permit(r"c:\x\a.exe".to_string()),
    };
    assert_eq!(p.describe(), r"dstack leg-allow: bind_v6 permit c:\x\a.exe");
    let words: Vec<&str> = Layer::ALL.iter().map(|l| l.word()).collect();
    assert_eq!(
        words,
        [
            "bind_v4",
            "connect_v4",
            "recv_v4",
            "bind_v6",
            "connect_v6",
            "recv_v6"
        ]
    );
}

/// Comments and blank lines skipped, paths lower-cased and kept once.
#[test]
fn the_list_takes_absolute_exe_paths_once() {
    let text = "# approved on the leg\n\
                C:\\Program Files\\dstack\\dmdns.exe\n\
                \n\
                c:\\program files\\dstack\\DMDNS.EXE   # again\n\
                \\\\server\\share\\tool.exe\n\
                ! C:\\NDI\\Tool.exe  # refused on purpose\n\
                !c:\\ndi\\tool.EXE\n";
    assert_eq!(
        parse_list(text).unwrap(),
        List {
            approved: vec![
                r"c:\program files\dstack\dmdns.exe".to_string(),
                r"\\server\share\tool.exe".to_string()
            ],
            refused: vec![r"c:\ndi\tool.exe".to_string()],
        }
    );
}

#[test]
fn the_list_refuses_what_is_no_program_path_and_an_empty_list() {
    let e = |t: &str| parse_list(t).unwrap_err();
    assert!(e("dmdns.exe").starts_with("line 1: not an absolute Windows path"));
    assert!(e("# x\nC:dmdns.exe").starts_with("line 2: not an absolute Windows path"));
    assert!(e(r"C:\x\dmdns.dll").starts_with("line 1: not a program (.exe)"));
    assert!(e(r"C:\x\a?.exe").starts_with("line 1: a character no Windows path holds"));
    assert!(e(r#"C:\x\"a.exe"#).starts_with("line 1: a character"));
    assert!(e("# nothing\n\n").contains("approves no program"));
    assert!(e(r"C:\").starts_with("line 1: not an absolute"));
    assert!(e(r"!C:\x\a.dll").starts_with("line 1: not a program"));
    assert!(e(r"!a.exe").starts_with("line 1: not an absolute"));
    // Refusing alone approves nothing.
    assert!(e(r"!C:\x\a.exe").contains("approves no program"));
    // Both ways, either order, named at the second line.
    assert_eq!(
        e("C:\\x\\a.exe\n!c:\\X\\A.exe"),
        r"line 2: approved and refused both: c:\X\A.exe"
    );
    assert_eq!(
        e("!C:\\x\\a.exe\nC:\\y\\b.exe\nc:\\x\\A.EXE"),
        r"line 3: approved and refused both: c:\x\A.EXE"
    );
}

/// A list saved with a byte-order mark, a `#` inside a path, a comment
/// after the `.exe` with and without whitespace before it.
#[test]
fn the_list_reads_a_bom_and_a_hash_in_a_path() {
    let text = "\u{feff}C:\\Tools #1\\a.exe\n\
                C:\\x\\b.exe\t# tab comment\n\
                # C:\\never\\c.exe\n\
                \t# indented comment\n";
    assert_eq!(
        parse_list(text).unwrap().approved,
        vec![r"c:\tools #1\a.exe".to_string(), r"c:\x\b.exe".to_string()]
    );
    // No whitespace before the `#`: part of the path, which is no `.exe`.
    assert_eq!(
        parse_list(r"C:\x\b.exe#c").unwrap_err(),
        r"line 1: not a program (.exe): C:\x\b.exe#c"
    );
    assert_eq!(strip_comment("  # all"), "");
    assert_eq!(strip_comment(r"C:\a #b\c.exe"), r"C:\a #b\c.exe");
    assert_eq!(strip_comment(r"C:\a.EXE # b"), r"C:\a.EXE ");
    // Only the first `#` after the `.exe` cuts.
    assert_eq!(
        strip_comment(r"C:\x #1\a.exe # one # two"),
        r"C:\x #1\a.exe "
    );
}

/// A trial's filters (not persistent) are counted; an install's are not.
#[test]
fn a_running_trial_s_filters_are_counted() {
    let p = plan(IP, LUID, &progs());
    let mut r = read_of(&p);
    assert_eq!(held_by_trial(&r), 0);
    r[0].persistent = false;
    r[3].persistent = false;
    assert_eq!(held_by_trial(&r), 2);
    assert_eq!(held_by_trial(&[]), 0);
}

fn read_of(p: &[Filter]) -> Vec<Read> {
    p.iter()
        .map(|f| Read {
            description: f.describe(),
            disabled: false,
            persistent: true,
        })
        .collect()
}

#[test]
fn a_read_back_that_matches_has_no_problem() {
    let p = plan(IP, LUID, &progs());
    assert!(compare(&p, &read_of(&p)).is_empty());
    let mut rev = read_of(&p);
    rev.reverse();
    assert!(compare(&p, &rev).is_empty());
}

/// Missing, not expected (a changed interface), held twice, disabled: each
/// named.
#[test]
fn a_read_back_names_each_difference() {
    let p = plan(IP, LUID, &progs());
    let mut r = read_of(&p);
    let gone = r.remove(0);
    r[0].disabled = true;
    r.push(r[1].clone());
    let other = plan(IP, LUID + 1, &progs());
    let stale = other
        .iter()
        .find(|f| matches!(f.action, Action::Block(On::Interface(_))))
        .unwrap();
    r.push(Read {
        description: stale.describe(),
        disabled: false,
        persistent: true,
    });
    let problems = compare(&p, &r);
    assert_eq!(problems.len(), 4, "{problems:?}");
    assert!(problems.contains(&format!("missing: {}", gone.description)));
    assert!(problems.contains(&format!("disabled: {}", r[0].description)));
    assert!(problems.contains(&format!("held twice: {}", r[1].description)));
    assert!(problems.contains(&format!(
        "not expected (run the install again): {}",
        stale.describe()
    )));
}

fn bound(pid: u32, path: Option<&str>) -> Bound {
    Bound {
        pid,
        path: path.map(str::to_string),
    }
}

/// Approved paths pass whatever their case; a foreign program and an
/// unreadable path are named, each pid once; Windows' own process never.
#[test]
fn the_gate_names_each_process_the_filters_would_cut() {
    let list = List {
        approved: progs(),
        refused: vec![r"c:\ndi\cut.exe".to_string()],
    };
    let now = [
        bound(100, Some(r"C:\Program Files\dstack\DMDNS.exe")),
        bound(200, Some(r"C:\Tools\ndi-tool.exe")),
        bound(200, Some(r"C:\Tools\ndi-tool.exe")),
        bound(300, None),
        bound(SYSTEM_PID, None),
        bound(SYSTEM_PID + 1, Some("System")),
        bound(400, Some(r"C:\NDI\Cut.exe")),
        bound(400, Some(r"C:\NDI\Cut.exe")),
    ];
    assert_eq!(
        gate(&now, &list),
        Gate {
            unknown: vec![
                r"pid 200 C:\Tools\ndi-tool.exe".to_string(),
                "pid 300 (its path cannot be read)".to_string(),
                "pid 5 System".to_string(),
            ],
            refused: vec![r"pid 400 C:\NDI\Cut.exe".to_string()],
        }
    );
    assert_eq!(gate(&now[..1], &list), Gate::default());
    assert_eq!(gate(&[], &list), Gate::default());
}

#[test]
fn the_leg_written_down_reads_back() {
    let leg = Leg {
        ip: Ipv4Addr::new(192, 0, 2, 7),
        luid: u64::MAX,
    };
    assert_eq!(leg.to_string(), "192.0.2.7 18446744073709551615");
    assert_eq!(Leg::parse(&leg.to_string()), Some(leg));
    for junk in ["", "192.0.2.7", "192.0.2.7 x", "x 5", "192.0.2.7 5 6"] {
        assert_eq!(Leg::parse(junk), None, "{junk}");
    }
}
