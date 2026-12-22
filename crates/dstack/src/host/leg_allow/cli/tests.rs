// SPDX-License-Identifier: MIT OR Apache-2.0

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use super::*;
use crate::host::leg_allow::{Bound, Filter, Leg, Read, plan};

const IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 7);
const LUID: u64 = 1_689_399_733_518_336;
const LIST: &str = "# approved\nC:\\Program Files\\dstack\\dmdns.exe\nC:\\Program Files\\SongPlayer\\SongPlayer.exe\n";
const DEFAULT: &str = r"C:\ProgramData\dstack\leg-allow.txt";

fn args(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_string).collect()
}

/// The PC as the commands see it, recording each call.
struct Fake {
    list: Result<String, String>,
    luid: Result<u64, String>,
    bound: Vec<Bound>,
    installed: Vec<Read>,
    /// Install leaves the plan's first filter out.
    lose_one: bool,
    /// End and remove leave the filters there.
    stuck: bool,
    /// Every read after an install fails.
    read_back_fails: bool,
    reads_broken: bool,
    /// The address of the default route.
    way_out: Option<Ipv4Addr>,
    /// The LUID of any address but the leg's.
    lan_luid: u64,
    /// The filters cut a program that does not use the leg.
    cuts_all: bool,
    /// The remove fails.
    remove_fails: bool,
    /// The leg the last install wrote down.
    recorded: Result<Option<String>, String>,
    /// Writing it down fails.
    record_fails: bool,
    calls: Vec<String>,
}

impl Fake {
    fn new() -> Fake {
        Fake {
            list: Ok(LIST.to_string()),
            luid: Ok(LUID),
            bound: Vec::new(),
            installed: Vec::new(),
            lose_one: false,
            stuck: false,
            read_back_fails: false,
            reads_broken: false,
            way_out: None,
            lan_luid: LUID + 1,
            cuts_all: false,
            remove_fails: false,
            recorded: Ok(None),
            record_fails: false,
            calls: Vec::new(),
        }
    }
}

fn reads(p: &[Filter]) -> Vec<Read> {
    reads_kept(p, true)
}

fn reads_kept(p: &[Filter], persistent: bool) -> Vec<Read> {
    p.iter()
        .map(|f| Read {
            description: f.describe(),
            disabled: false,
            persistent,
        })
        .collect()
}

fn the_plan() -> Vec<Filter> {
    plan(
        IP,
        LUID,
        &[
            r"c:\program files\dstack\dmdns.exe".to_string(),
            r"c:\program files\songplayer\songplayer.exe".to_string(),
        ],
    )
}

impl Os for Fake {
    fn read_list(&mut self, path: &Path) -> Result<String, String> {
        self.calls.push(format!("read_list {}", path.display()));
        self.list.clone()
    }
    fn default_list(&self) -> PathBuf {
        PathBuf::from(DEFAULT)
    }
    fn luid(&mut self, ip: Ipv4Addr) -> Result<u64, String> {
        if ip != IP {
            return Ok(self.lan_luid);
        }
        self.calls.push(format!("luid {ip}"));
        self.luid.clone()
    }
    fn bound(&mut self, ip: Ipv4Addr) -> Result<Vec<Bound>, String> {
        self.calls.push(format!("bound {ip}"));
        Ok(self.bound.clone())
    }
    fn install(&mut self, plan: &[Filter], persistent: bool) -> Result<(), String> {
        self.calls
            .push(format!("install {} persistent={persistent}", plan.len()));
        self.installed = reads_kept(plan, persistent);
        self.reads_broken = self.read_back_fails;
        if self.lose_one {
            self.installed.remove(0);
        }
        Ok(())
    }
    fn read(&mut self) -> Result<Vec<Read>, String> {
        self.calls.push("read".to_string());
        if self.reads_broken {
            return Err("the read was refused".to_string());
        }
        Ok(self.installed.clone())
    }
    fn way_out(&mut self) -> Option<Ipv4Addr> {
        self.way_out
    }
    fn elsewhere(&mut self) -> Result<(), String> {
        self.calls.push("elsewhere".to_string());
        if self.cuts_all && !self.installed.is_empty() {
            return Err("os error 10013".to_string());
        }
        Ok(())
    }
    fn hold(&mut self, secs: u64) {
        self.calls.push(format!("hold {secs}"));
    }
    fn end(&mut self) {
        self.calls.push("end".to_string());
        if !self.stuck {
            self.installed.clear();
        }
    }
    fn remove(&mut self) -> Result<usize, String> {
        self.calls.push("remove".to_string());
        if self.remove_fails {
            return Err("the engine is gone".to_string());
        }
        let n = self.installed.len();
        if !self.stuck {
            self.installed.clear();
        }
        Ok(n)
    }
    fn record(&mut self, leg: Option<Leg>) -> Result<(), String> {
        self.calls.push(match leg {
            Some(l) => format!("record {l}"),
            None => "record none".to_string(),
        });
        if self.record_fails {
            return Err("access denied".to_string());
        }
        self.recorded = Ok(leg.map(|l| l.to_string()));
        Ok(())
    }
    fn recorded(&mut self) -> Result<Option<String>, String> {
        self.recorded.clone()
    }
}

/// Runs `line` on `os`: the exit code and what it said.
fn on(os: &mut Fake, line: &str) -> (u8, Vec<String>) {
    let mut said = Vec::new();
    let code = exit_code(&args(line), Some(os), &mut |l: &str| {
        said.push(l.to_string())
    });
    (code, said)
}

#[test]
fn the_command_line_parses() {
    let p = |s: &str| parse(&args(s));
    assert_eq!(p("--version"), Ok(Parsed::Version));
    assert_eq!(p("-V"), Ok(Parsed::Version));
    assert_eq!(p("remove"), Ok(Parsed::Remove));
    assert_eq!(
        p("install --ip 192.0.2.7"),
        Ok(Parsed::Run {
            mode: Mode::Install,
            ip: IP,
            list: None
        })
    );
    assert_eq!(
        p(r"check --list C:\x\l.txt --ip 192.0.2.7"),
        Ok(Parsed::Run {
            mode: Mode::Check,
            ip: IP,
            list: Some(PathBuf::from(r"C:\x\l.txt"))
        })
    );
    for (secs, mode) in [("1", Mode::Trial(1)), ("3600", Mode::Trial(3600))] {
        assert_eq!(
            p(&format!("trial --ip 192.0.2.7 --secs {secs}")),
            Ok(Parsed::Run {
                mode,
                ip: IP,
                list: None
            })
        );
    }
}

#[test]
fn a_wrong_command_line_says_why() {
    let e = |s: &str| parse(&args(s)).unwrap_err();
    assert_eq!(e(""), "no command");
    assert_eq!(e("start --ip 192.0.2.7"), "unknown command start");
    assert_eq!(e("install --ip"), "--ip takes a value");
    assert_eq!(
        e("install --ip 192.0.2"),
        "--ip 192.0.2: not an IPv4 address"
    );
    assert_eq!(
        e("install --ip 192.0.2.7 --port 5"),
        "unknown option --port"
    );
    assert_eq!(e("trial --ip 192.0.2.7 --secs 0"), "--secs 0: 1 to 3600");
    assert_eq!(
        e("trial --ip 192.0.2.7 --secs 3601"),
        "--secs 3601: 1 to 3600"
    );
    assert_eq!(e("trial --ip 192.0.2.7 --secs x"), "--secs x: not a number");
    assert_eq!(e("trial --ip 192.0.2.7"), "trial needs --secs");
    assert_eq!(
        e("install --ip 192.0.2.7 --secs 5"),
        "--secs is a trial's only"
    );
    assert_eq!(
        e("check --secs 5 --ip 192.0.2.7"),
        "--secs is a trial's only"
    );
    assert_eq!(e("remove --ip 192.0.2.7"), "remove takes no option");
    assert_eq!(e("check"), "check needs --ip <the leg's address>");
    assert_eq!(
        e(r"install --list C:\l.txt"),
        "install needs --ip <the leg's address>"
    );
}

#[test]
fn version_usage_and_another_os_say_so() {
    let mut said = Vec::new();
    let mut say = |l: &str| said.push(l.to_string());
    assert_eq!(exit_code(&args("--version"), None, &mut say), 0);
    assert_eq!(exit_code(&args("bogus"), None, &mut say), 2);
    assert_eq!(exit_code(&args("remove"), None, &mut say), 2);
    assert_eq!(exit_code(&args("check --ip 192.0.2.7"), None, &mut say), 2);
    assert_eq!(said[0], format!("dleg {}", env!("CARGO_PKG_VERSION")));
    assert_eq!(said[1], format!("dleg: unknown command bogus\n{USAGE}"));
    assert_eq!(said[2], ELSEWHERE);
    assert_eq!(said[3], ELSEWHERE);
    assert_eq!(said.len(), 4);
}

#[test]
fn an_install_writes_the_plan_kept_and_reads_it_back() {
    let mut os = Fake::new();
    let (code, said) = on(&mut os, "install --ip 192.0.2.7");
    assert_eq!(code, 0, "{said:?}");
    assert_eq!(
        os.calls,
        [
            format!("read_list {DEFAULT}"),
            "luid 192.0.2.7".to_string(),
            "bound 192.0.2.7".to_string(),
            "read".to_string(),
            "install 19 persistent=true".to_string(),
            "read".to_string(),
            "elsewhere".to_string(),
            format!("record 192.0.2.7 {LUID}"),
        ]
    );
    assert_eq!(
        said,
        [format!(
            "installed: 19 filters on 192.0.2.7 (interface {LUID}), 2 programs approved, kept across reboots"
        )]
    );
    assert_eq!(os.installed, reads(&the_plan()));
}

/// A program on the leg that is not approved: nothing installed.
#[test]
fn an_install_is_refused_while_an_unapproved_program_is_on_the_leg() {
    for line in ["install --ip 192.0.2.7", "trial --ip 192.0.2.7 --secs 5"] {
        let mut os = Fake::new();
        os.bound = vec![
            Bound {
                pid: 9,
                path: Some(r"C:\Program Files\dstack\dmdns.exe".to_string()),
            },
            Bound {
                pid: 77,
                path: Some(r"C:\NDI\Tool.exe".to_string()),
            },
        ];
        let (code, said) = on(&mut os, &format!("{line} --list C:\\l.txt"));
        assert_eq!(code, 1);
        let word = line.split(' ').next().unwrap();
        assert_eq!(
            said,
            [format!(
                "dleg {word}: refused, nothing changed: bound to the leg now and not in C:\\l.txt (approve it, or refuse it with a `!` line): pid 77 C:\\NDI\\Tool.exe"
            )]
        );
        assert!(
            !os.calls.iter().any(|c| c.starts_with("install")),
            "{:?}",
            os.calls
        );
        assert!(os.installed.is_empty());
    }
}

/// A program the list refuses on purpose (`!`) is cut and named, by an
/// install, a trial and a check alike; one the list does not name still
/// refuses the install.
#[test]
fn a_program_refused_on_purpose_is_cut_and_named() {
    let refused = format!("{LIST}!C:\\NDI\\Tool.exe\n");
    let ndi = Bound {
        pid: 77,
        path: Some(r"C:\NDI\TOOL.exe".to_string()),
    };
    let mut os = Fake::new();
    os.list = Ok(refused.clone());
    os.bound = vec![ndi.clone()];
    let (code, said) = on(&mut os, "install --ip 192.0.2.7");
    assert_eq!(code, 0, "{said:?}");
    assert_eq!(
        said,
        [
            r"cut on purpose (a `!` line): pid 77 C:\NDI\TOOL.exe".to_string(),
            format!(
                "installed: 19 filters on 192.0.2.7 (interface {LUID}), 2 programs approved, kept across reboots"
            ),
        ]
    );
    assert_eq!(os.installed, reads(&the_plan()));

    let mut os = Fake::new();
    os.list = Ok(refused.clone());
    os.bound = vec![ndi.clone()];
    let (code, said) = on(&mut os, "trial --ip 192.0.2.7 --secs 3");
    assert_eq!(code, 0, "{said:?}");
    assert_eq!(
        said[0],
        r"cut on purpose (a `!` line): pid 77 C:\NDI\TOOL.exe"
    );

    let mut os = Fake::new();
    os.list = Ok(refused.clone());
    os.bound = vec![ndi.clone()];
    os.installed = reads(&the_plan());
    os.recorded = Ok(Some(format!("192.0.2.7 {LUID}")));
    let (code, said) = on(&mut os, "check --ip 192.0.2.7");
    assert_eq!(code, 0, "{said:?}");
    assert_eq!(
        said,
        [
            r"refused on purpose, a socket older than the filters (its traffic is cut): pid 77 C:\NDI\TOOL.exe".to_string(),
            format!(
                "ok: 19 filters as planned on 192.0.2.7 (interface {LUID}), 2 programs approved"
            ),
        ]
    );

    let mut os = Fake::new();
    os.list = Ok(refused);
    os.bound = vec![
        ndi,
        Bound {
            pid: 78,
            path: Some(r"C:\Other\x.exe".to_string()),
        },
    ];
    let (code, said) = on(&mut os, "install --ip 192.0.2.7");
    assert_eq!(code, 1);
    assert!(
        said[0].ends_with(r"line): pid 78 C:\Other\x.exe"),
        "{said:?}"
    );
    assert!(os.installed.is_empty());
}

#[test]
fn an_install_whose_read_back_differs_fails() {
    let mut os = Fake::new();
    os.lose_one = true;
    let (code, said) = on(&mut os, "install --ip 192.0.2.7");
    assert_eq!(code, 1);
    assert_eq!(
        said,
        [format!(
            "dleg install: our filters are removed again: the read-back differs: missing: {}",
            the_plan()[0].describe()
        )]
    );
}

#[test]
fn a_list_or_os_error_names_its_cause() {
    let mut os = Fake::new();
    os.list = Err("the file cannot be read".to_string());
    let (code, said) = on(&mut os, r"check --ip 192.0.2.7 --list C:\l.txt");
    assert_eq!(
        (code, said),
        (
            1,
            vec![r"dleg check: C:\l.txt: the file cannot be read".to_string()]
        )
    );
    let mut os = Fake::new();
    os.list = Ok("# none\n".to_string());
    let (code, said) = on(&mut os, "install --ip 192.0.2.7");
    assert_eq!(code, 1);
    assert_eq!(
        said,
        [format!(
            "dleg install: {DEFAULT}: the list approves no program: the leg would carry nothing"
        )]
    );
    let mut os = Fake::new();
    os.luid = Err("no interface holds 192.0.2.7".to_string());
    let (code, said) = on(&mut os, "install --ip 192.0.2.7");
    assert_eq!(
        (code, said),
        (
            1,
            vec!["dleg install: no interface holds 192.0.2.7".to_string()]
        )
    );
    assert!(os.installed.is_empty());
}

/// A trial: none of ours there first, the filters in a session of its own,
/// read back, held, ended, gone.
#[test]
fn a_trial_holds_the_filters_for_its_seconds_then_they_are_gone() {
    let mut os = Fake::new();
    let (code, said) = on(&mut os, "trial --ip 192.0.2.7 --secs 30");
    assert_eq!(code, 0, "{said:?}");
    assert_eq!(
        os.calls[3..],
        [
            "read".to_string(),
            "install 19 persistent=false".to_string(),
            "read".to_string(),
            "elsewhere".to_string(),
            "hold 30".to_string(),
            "end".to_string(),
            "read".to_string(),
        ]
    );
    assert_eq!(
        said,
        [
            format!(
                "trial: 19 filters on 192.0.2.7 (interface {LUID}), 2 programs approved, for 30 s (gone when dleg ends)"
            ),
            "trial ended: its filters are gone".to_string(),
        ]
    );
}

#[test]
fn a_trial_is_refused_over_an_install_and_ends_on_a_bad_read_back() {
    let mut os = Fake::new();
    os.installed = reads(&the_plan());
    let (code, said) = on(&mut os, "trial --ip 192.0.2.7 --secs 30");
    assert_eq!(code, 1);
    assert_eq!(
        said,
        [
            "dleg trial: refused: our filters are installed already (`dleg check`, or `dleg remove` first)"
        ]
    );
    assert!(!os.calls.iter().any(|c| c.starts_with("install")));

    let mut os = Fake::new();
    os.lose_one = true;
    let (code, said) = on(&mut os, "trial --ip 192.0.2.7 --secs 30");
    assert_eq!(code, 1);
    assert!(
        said[0].starts_with(
            "dleg trial: our filters are removed again: the read-back differs: missing:"
        )
    );
    assert_eq!(os.calls.last().map(String::as_str), Some("end"));
    assert!(!os.calls.contains(&"hold 30".to_string()));

    let mut os = Fake::new();
    os.stuck = true;
    let (code, said) = on(&mut os, "trial --ip 192.0.2.7 --secs 30");
    assert_eq!(code, 1);
    assert_eq!(
        said[1],
        "dleg trial: 19 of the trial's filters are still there"
    );
}

/// A trial whose read-back fails ends at once; nothing is held.
#[test]
fn a_trial_whose_read_back_fails_ends() {
    let mut os = Fake::new();
    os.read_back_fails = true;
    let (code, said) = on(&mut os, "trial --ip 192.0.2.7 --secs 30");
    assert_eq!(code, 1);
    assert_eq!(
        said,
        ["dleg trial: our filters are removed again: the read was refused"]
    );
    assert_eq!(
        os.calls[4..],
        [
            "install 19 persistent=false".to_string(),
            "read".to_string(),
            "end".to_string(),
        ]
    );
    assert!(os.installed.is_empty());

    // An install's failed read-back has no session to end.
    let mut os = Fake::new();
    os.read_back_fails = true;
    let (code, _) = on(&mut os, "install --ip 192.0.2.7");
    assert_eq!(code, 1);
    assert!(!os.calls.contains(&"end".to_string()), "{:?}", os.calls);
}

/// Another dleg's running trial is never ended by an install, and a check
/// names it.
#[test]
fn an_install_is_refused_while_a_trial_runs_and_a_check_names_it() {
    let mut os = Fake::new();
    os.installed = reads_kept(&the_plan(), false);
    let (code, said) = on(&mut os, "install --ip 192.0.2.7");
    assert_eq!(code, 1);
    assert_eq!(
        said,
        ["dleg install: refused: a dleg trial holds 19 of our filters now; wait for it to end"]
    );
    assert!(!os.calls.iter().any(|c| c.starts_with("install")));
    assert_eq!(os.installed, reads_kept(&the_plan(), false));

    let (code, said) = on(&mut os, "check --ip 192.0.2.7");
    assert_eq!(code, 1);
    assert_eq!(
        said,
        [
            "19 filters held by a running trial, not kept across reboots".to_string(),
            "dleg check: 1 problems".to_string(),
        ]
    );

    // One trial filter among installed ones is counted too.
    let mut os = Fake::new();
    os.installed = reads(&the_plan());
    os.installed[2].persistent = false;
    let (code, said) = on(&mut os, "install --ip 192.0.2.7");
    assert_eq!(code, 1);
    assert!(said[0].contains("holds 1 of our filters"), "{said:?}");
}

#[test]
fn a_check_compares_the_pc_with_the_plan_and_the_programs_on_the_leg() {
    let mut os = Fake::new();
    os.installed = reads(&the_plan());
    os.recorded = Ok(Some(format!("192.0.2.7 {LUID}")));
    let (code, said) = on(&mut os, "check --ip 192.0.2.7");
    assert_eq!(code, 0);
    assert_eq!(
        said,
        [format!(
            "ok: 19 filters as planned on 192.0.2.7 (interface {LUID}), 2 programs approved"
        )]
    );
    assert!(!os.calls.iter().any(|c| c.starts_with("install")));

    os.installed[0].disabled = true;
    os.bound = vec![Bound {
        pid: 77,
        path: None,
    }];
    let (code, said) = on(&mut os, "check --ip 192.0.2.7");
    assert_eq!(code, 1);
    assert_eq!(
        said,
        [
            format!("disabled: {}", the_plan()[0].describe()),
            "bound to the leg, not in the list: pid 77 (its path cannot be read)".to_string(),
            "dleg check: 2 problems".to_string(),
        ]
    );

    let mut os = Fake::new();
    let (code, said) = on(&mut os, "check --ip 192.0.2.7");
    assert_eq!(code, 1);
    assert_eq!(
        said,
        [format!(
            "dleg check: not installed on 192.0.2.7 (interface {LUID})"
        )]
    );
}

#[test]
fn a_remove_leaves_none_of_ours() {
    let mut os = Fake::new();
    os.installed = reads(&the_plan());
    let (code, said) = on(&mut os, "remove");
    assert_eq!(code, 0);
    assert_eq!(said, ["removed: 19 filters, the sublayer and the provider"]);
    assert_eq!(os.calls, ["remove", "read", "record none"]);

    let mut os = Fake::new();
    os.installed = reads(&the_plan());
    os.stuck = true;
    let (code, said) = on(&mut os, "remove");
    assert_eq!(code, 1);
    assert_eq!(said, ["dleg remove: 19 of our filters are still there"]);
}

/// Filters that cut a program off the leg do not stay (resolume-snv,
/// 22.12.2026): an install removes them, a trial ends at once.
#[test]
fn filters_that_cut_more_than_the_leg_are_removed_again() {
    let why = "our filters are removed again: they cut a program that does not use the leg: os error 10013";
    for (line, undone) in [
        ("install --ip 192.0.2.7", "record none"),
        ("trial --ip 192.0.2.7 --secs 30", "end"),
    ] {
        let mut os = Fake::new();
        os.cuts_all = true;
        let (code, said) = on(&mut os, line);
        assert_eq!(code, 1, "{line}");
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].ends_with(why), "{said:?}");
        assert!(os.installed.is_empty(), "{line}");
        assert_eq!(os.calls.last().map(String::as_str), Some(undone));
    }

    let mut os = Fake::new();
    os.cuts_all = true;
    os.remove_fails = true;
    let (code, said) = on(&mut os, "install --ip 192.0.2.7");
    assert_eq!(code, 1);
    assert!(
        said[0]
            .ends_with("os error 10013; and our filters could not be removed: the engine is gone"),
        "{said:?}"
    );
}

/// An install whose filters are not read back as planned, or not at all,
/// leaves none of them on the PC.
#[test]
fn an_install_not_read_back_leaves_no_filters() {
    for (lose_one, fails) in [(true, false), (false, true)] {
        let mut os = Fake::new();
        os.lose_one = lose_one;
        os.read_back_fails = fails;
        let (code, said) = on(&mut os, "install --ip 192.0.2.7");
        assert_eq!(code, 1, "{said:?}");
        assert!(os.installed.is_empty(), "{said:?}");
        assert_eq!(os.calls[os.calls.len() - 2..], ["remove", "record none"]);
        assert!(
            said[0].starts_with("dleg install: our filters are removed again: "),
            "{said:?}"
        );
    }
}

/// On an interface that is the PC's way to other networks nothing is
/// installed; a way out by another interface is no obstacle.
#[test]
fn an_interface_that_leads_to_other_networks_is_refused() {
    for line in ["install --ip 192.0.2.7", "trial --ip 192.0.2.7 --secs 5"] {
        let mut os = Fake::new();
        os.way_out = Some(Ipv4Addr::new(198, 51, 100, 9));
        os.lan_luid = LUID;
        let (code, said) = on(&mut os, line);
        assert_eq!(code, 1, "{line}");
        assert!(
            said[0].contains("the PC reaches other networks by this interface (198.51.100.9)"),
            "{said:?}"
        );
        assert!(os.installed.is_empty());

        let mut os = Fake::new();
        os.way_out = Some(Ipv4Addr::new(198, 51, 100, 9));
        let (code, said) = on(&mut os, line);
        assert_eq!(code, 0, "{said:?}");
    }
}

/// A changed leg address left the filters on the old one and nobody was
/// told (resolume-snv, 22.12.2026): the install writes the leg down, which
/// a device without elevation reads.
#[test]
fn an_install_writes_down_the_leg_and_a_remove_clears_it() {
    let mut os = Fake::new();
    assert_eq!(on(&mut os, "install --ip 192.0.2.7").0, 0);
    assert_eq!(os.recorded, Ok(Some(format!("192.0.2.7 {LUID}"))));
    assert_eq!(on(&mut os, "check --ip 192.0.2.7").0, 0);
    assert_eq!(on(&mut os, "remove").0, 0);
    assert_eq!(os.recorded, Ok(None));

    // A trial is gone with its process: it writes nothing down.
    let mut os = Fake::new();
    assert_eq!(on(&mut os, "trial --ip 192.0.2.7 --secs 5").0, 0);
    assert!(!os.calls.iter().any(|c| c.starts_with("record")));

    // An install taken back leaves no leg of an earlier one either.
    let mut os = Fake::new();
    os.recorded = Ok(Some("192.0.2.9 1".to_string()));
    os.cuts_all = true;
    assert_eq!(on(&mut os, "install --ip 192.0.2.7").0, 1);
    assert_eq!(os.recorded, Ok(None));
}

#[test]
fn a_leg_not_written_down_fails_the_command() {
    let mut os = Fake::new();
    os.record_fails = true;
    let (code, said) = on(&mut os, "install --ip 192.0.2.7");
    assert_eq!(code, 1);
    assert_eq!(
        said,
        [
            "dleg install: the filters are in, but the leg could not be written down for the devices' check: access denied"
        ]
    );
    let (code, said) = on(&mut os, "remove");
    assert_eq!(code, 1);
    assert_eq!(
        said,
        [
            "removed: 19 filters, the sublayer and the provider",
            "dleg remove: the filters are removed, but the leg written down could not be cleared: access denied"
        ]
    );

    let mut os = Fake::new();
    os.record_fails = true;
    os.cuts_all = true;
    let (code, said) = on(&mut os, "install --ip 192.0.2.7");
    assert_eq!(code, 1);
    assert!(
        said[0].ends_with("os error 10013; the filters are removed, but the leg written down could not be cleared: access denied"),
        "{said:?}"
    );
}

#[test]
fn a_check_names_a_leg_written_down_wrong() {
    let mut os = Fake::new();
    assert_eq!(on(&mut os, "install --ip 192.0.2.7").0, 0);
    for (recorded, line) in [
        (
            Ok(None),
            "the leg is not written down (an install of an older dleg): run `dleg install --ip 192.0.2.7` again".to_string(),
        ),
        (
            Ok(Some(format!("192.0.2.9 {LUID}"))),
            format!("dleg's approved-programs filter was installed for 192.0.2.9 (interface {LUID}), the leg is 192.0.2.7 (interface {LUID}): run `dleg install --ip 192.0.2.7` again"),
        ),
        (
            Err("locked".to_string()),
            "the leg dleg installed for could not be read: locked".to_string(),
        ),
    ] {
        os.recorded = recorded;
        let (code, said) = on(&mut os, "check --ip 192.0.2.7");
        assert_eq!(code, 1);
        assert_eq!(said, [line, "dleg check: 1 problems".to_string()]);
    }
}
