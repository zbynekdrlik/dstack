// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! `dleg`, the approved-programs filter of the Dante leg on Windows
//! (dstack #629): what each command does, over an [`Os`] that does the
//! WFP calls (`super::windows::Wfp` on Windows, a fake in the tests). The
//! binary (`src/bin/dleg.rs`) is glue around [`exit_code`].
//!
//! - `dleg install --ip <leg address> [--list <file>]`: replaces our
//!   filters with the plan of the list, kept across reboots (persistent),
//!   reads them back and tries that a program off the leg still connects
//!   (else they are removed again). Refused, nothing changed, when a program bound
//!   to the leg now is neither approved nor refused on purpose in the list
//!   ([`super::gate`]): the filters would cut it unasked. A program the
//!   list refuses on purpose is cut, and named. Refused as well on an
//!   interface that is the PC's way to other networks (a one-leg PC).
//! - `dleg trial --ip <leg address> --secs <n> [--list <file>]`: the same
//!   filters in a session of this process only, for `<n>` seconds: WFP
//!   drops them when the process ends, a crash or a kill included. The way
//!   to try a list on a production PC.
//! - `dleg check --ip <leg address> [--list <file>]`: our filters on the
//!   PC against the plan, and the programs bound to the leg now.
//! - `dleg remove`: removes our filters, sublayer and provider.
//!
//! An install writes the leg it guards down ([`Os::record`]) for the check
//! every device makes without elevation; a remove, or an install taken
//! back, clears it, and `check` names one missing or of another leg.
//!
//! The list defaults to `%ProgramData%\dstack\leg-allow.txt` (format:
//! [`super::parse_list`]). Exit 0 done, 1 refused or a difference, 2 a
//! usage error or another OS.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use super::{
    Bound, Filter, Leg, List, Read, compare, gate, held_by_trial, parse_list, plan, recorded_leg,
    unreadable,
};

/// What a command needs from the PC.
pub trait Os {
    /// The list file's text.
    fn read_list(&mut self, path: &Path) -> Result<String, String>;
    /// The list's path when `--list` is not given.
    fn default_list(&self) -> PathBuf;
    /// The LUID of the interface holding `ip`.
    fn luid(&mut self, ip: Ipv4Addr) -> Result<u64, String>;
    /// The processes with an endpoint on `ip` now.
    fn bound(&mut self, ip: Ipv4Addr) -> Result<Vec<Bound>, String>;
    /// Replaces our filters with `plan` in one transaction: `persistent`
    /// keeps them across reboots, else they live while this process holds
    /// its session (until [`Os::end`]).
    fn install(&mut self, plan: &[Filter], persistent: bool) -> Result<(), String>;
    /// Our filters on the PC.
    fn read(&mut self) -> Result<Vec<Read>, String>;
    /// The address this PC sends from to other networks (its default
    /// route's); `None` without such a route.
    fn way_out(&mut self) -> Option<Ipv4Addr>;
    /// Whether a program off the leg still connects while our filters hold:
    /// this process connects and sends to itself on 127.0.0.1 from sockets
    /// with no address of their own (dleg is on no list; if it is on this one, the
    /// try proves nothing and passes).
    fn elsewhere(&mut self) -> Result<(), String>;
    /// Waits `secs` seconds.
    fn hold(&mut self, secs: u64);
    /// Ends a trial's session: WFP drops its filters.
    fn end(&mut self);
    /// Removes our filters, sublayer and provider; the filters' count.
    fn remove(&mut self) -> Result<usize, String>;
    /// Writes down the leg a persistent install guards, where any user may
    /// read it, or clears it (`None`; nothing there is no error).
    fn record(&mut self, leg: Option<Leg>) -> Result<(), String>;
    /// The leg written down; `None` when there is none.
    fn recorded(&mut self) -> Result<Option<String>, String>;
}

/// The longest trial.
pub const MAX_TRIAL_S: u64 = 3600;

/// What `dleg` says on another OS.
pub const ELSEWHERE: &str =
    "dleg runs on Windows only: a Linux PC's leg is nft's (tools/linux/dante-leg.nft)";

/// The usage text.
pub const USAGE: &str = "usage: dleg install --ip <leg address> [--list <file>]\n       \
     dleg trial --ip <leg address> --secs <1-3600> [--list <file>]\n       \
     dleg check --ip <leg address> [--list <file>]\n       \
     dleg remove\n       \
     dleg --version";

/// A command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Install,
    /// For this many seconds.
    Trial(u64),
    Check,
}

/// A parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    Version,
    Remove,
    Run {
        mode: Mode,
        ip: Ipv4Addr,
        list: Option<PathBuf>,
    },
}

/// The command line (without the program's name).
pub fn parse(args: &[String]) -> Result<Parsed, String> {
    let Some(first) = args.first() else {
        return Err("no command".to_string());
    };
    if first == "--version" || first == "-V" {
        return Ok(Parsed::Version);
    }
    let (mut ip, mut list, mut secs) = (None, None, None);
    let mut rest = args[1..].iter();
    while let Some(opt) = rest.next() {
        let Some(value) = rest.next() else {
            return Err(format!("{opt} takes a value"));
        };
        match opt.as_str() {
            "--ip" => {
                let a: Ipv4Addr = value
                    .parse()
                    .map_err(|_| format!("--ip {value}: not an IPv4 address"))?;
                ip = Some(a);
            }
            "--list" => list = Some(PathBuf::from(value)),
            "--secs" => {
                let s: u64 = value
                    .parse()
                    .map_err(|_| format!("--secs {value}: not a number"))?;
                if s == 0 || s > MAX_TRIAL_S {
                    return Err(format!("--secs {value}: 1 to {MAX_TRIAL_S}"));
                }
                secs = Some(s);
            }
            _ => return Err(format!("unknown option {opt}")),
        }
    }
    let mode = match first.as_str() {
        "install" => Mode::Install,
        "trial" => Mode::Trial(secs.ok_or("trial needs --secs")?),
        "check" => Mode::Check,
        "remove" if args.len() == 1 => return Ok(Parsed::Remove),
        "remove" => return Err("remove takes no option".to_string()),
        m => return Err(format!("unknown command {m}")),
    };
    if secs.is_some() && !matches!(mode, Mode::Trial(_)) {
        return Err("--secs is a trial's only".to_string());
    }
    let ip = ip.ok_or_else(|| format!("{first} needs --ip <the leg's address>"))?;
    Ok(Parsed::Run { mode, ip, list })
}

/// Runs `args` on `os` (`None` on an OS dstack has no filter for), saying
/// each line through `say`; the exit code.
pub fn exit_code(args: &[String], os: Option<&mut dyn Os>, say: &mut dyn FnMut(&str)) -> u8 {
    let parsed = match parse(args) {
        Ok(Parsed::Version) => {
            say(&format!("dleg {}", env!("CARGO_PKG_VERSION")));
            return 0;
        }
        Ok(p) => p,
        Err(e) => {
            say(&format!("dleg: {e}\n{USAGE}"));
            return 2;
        }
    };
    let Some(os) = os else {
        say(ELSEWHERE);
        return 2;
    };
    let (done, word) = match parsed {
        Parsed::Run { mode, ip, list } => (run(mode, ip, list.as_deref(), os, say), word(mode)),
        _ => (remove(os, say), "remove"),
    };
    match done {
        Ok(()) => 0,
        Err(e) => {
            say(&format!("dleg {word}: {e}"));
            1
        }
    }
}

/// The command's word.
fn word(mode: Mode) -> &'static str {
    match mode {
        Mode::Install => "install",
        Mode::Trial(_) => "trial",
        Mode::Check => "check",
    }
}

/// `dleg remove`: our filters, sublayer and provider, then none read back.
fn remove(os: &mut dyn Os, say: &mut dyn FnMut(&str)) -> Result<(), String> {
    let n = os.remove()?;
    let left = os.read()?.len();
    if left > 0 {
        return Err(format!("{left} of our filters are still there"));
    }
    say(&format!(
        "removed: {n} filters, the sublayer and the provider"
    ));
    clear(os)
}

/// Clears the leg written down, its filters gone.
fn clear(os: &mut dyn Os) -> Result<(), String> {
    os.record(None).map_err(|e| {
        format!("the filters are removed, but the leg written down could not be cleared: {e}")
    })
}

/// The list at `list` (or the default one), its path named in an error.
fn list_at(os: &mut dyn Os, list: Option<&Path>) -> Result<(List, PathBuf), String> {
    let path = list.map_or_else(|| os.default_list(), Path::to_path_buf);
    let text = os
        .read_list(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let list = parse_list(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((list, path))
}

/// One command on the leg `ip`.
fn run(
    mode: Mode,
    ip: Ipv4Addr,
    list: Option<&Path>,
    os: &mut dyn Os,
    say: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let (list, path) = list_at(os, list)?;
    let programs = &list.approved;
    let luid = os.luid(ip)?;
    let cut = gate(&os.bound(ip)?, &list);
    let p = plan(ip, luid, programs);
    let leg = Leg { ip, luid };
    let on = format!("{ip} (interface {luid})");
    match mode {
        Mode::Check => {
            let read = os.read()?;
            if read.is_empty() {
                return Err(format!("not installed on {on}"));
            }
            let mut problems = compare(&p, &read);
            let trial = held_by_trial(&read);
            if trial > 0 {
                problems.push(format!(
                    "{trial} filters held by a running trial, not kept across reboots"
                ));
            } else {
                // A trial writes no leg down.
                problems.extend(record_problem(os.recorded(), leg));
            }
            problems.extend(
                cut.unknown
                    .iter()
                    .map(|c| format!("bound to the leg, not in the list: {c}")),
            );
            for c in &cut.refused {
                say(&format!(
                    "refused on purpose, a socket older than the filters (its traffic is cut): {c}"
                ));
            }
            if problems.is_empty() {
                say(&format!(
                    "ok: {} filters as planned on {on}, {} programs approved",
                    p.len(),
                    programs.len()
                ));
                return Ok(());
            }
            for line in &problems {
                say(line);
            }
            Err(format!("{} problems", problems.len()))
        }
        Mode::Install | Mode::Trial(_) => {
            if let Some(way) = os.way_out()
                && os.luid(way)? == luid
            {
                return Err(format!(
                    "refused, nothing changed: the PC reaches other networks by this interface ({way}), so the filters would cut every other program from them"
                ));
            }
            if !cut.unknown.is_empty() {
                return Err(format!(
                    "refused, nothing changed: bound to the leg now and not in {} (approve it, or refuse it with a `!` line): {}",
                    path.display(),
                    cut.unknown.join("; ")
                ));
            }
            for c in &cut.refused {
                say(&format!("cut on purpose (a `!` line): {c}"));
            }
            install(mode, &p, leg, programs.len(), os, say)
        }
    }
}

/// What is wrong with the leg an install wrote down, for a `dleg check` of
/// `leg`.
fn record_problem(recorded: Result<Option<String>, String>, leg: Leg) -> Option<String> {
    match recorded {
        Ok(Some(text)) => match recorded_leg(&text) {
            Ok(was) => leg.moved_from(was),
            Err(e) => Some(e),
        },
        Ok(None) => Some(format!(
            "the leg is not written down (an install of an older dleg): run `dleg install --ip {}` again",
            leg.ip
        )),
        Err(e) => Some(unreadable(&e)),
    }
}

/// The filters just installed read back as the plan `p`, and a program off
/// the leg still connects.
fn proven(p: &[Filter], os: &mut dyn Os) -> Result<(), String> {
    let problems = compare(p, &os.read()?);
    if !problems.is_empty() {
        return Err(format!("the read-back differs: {}", problems.join("; ")));
    }
    os.elsewhere()
        .map_err(|e| format!("they cut a program that does not use the leg: {e}"))
}

/// Installs the plan `p` (persistent, or a trial held its seconds) and
/// reads it back.
fn install(
    mode: Mode,
    p: &[Filter],
    leg: Leg,
    approved: usize,
    os: &mut dyn Os,
    say: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let on = format!("{} (interface {})", leg.ip, leg.luid);
    let secs = match mode {
        Mode::Trial(secs) => Some(secs),
        _ => None,
    };
    let before = os.read()?;
    if secs.is_some() && !before.is_empty() {
        return Err(
            "refused: our filters are installed already (`dleg check`, or `dleg remove` first)"
                .to_string(),
        );
    }
    let trial = held_by_trial(&before);
    if trial > 0 {
        return Err(format!(
            "refused: a dleg trial holds {trial} of our filters now; wait for it to end"
        ));
    }
    os.install(p, secs.is_none())?;
    // Filters not read back as planned, or that cut a program off the leg
    // (resolume-snv, 22.12.2026: every other program lost every network),
    // do not stay.
    if let Err(e) = proven(p, os) {
        if secs.is_some() {
            os.end();
        } else {
            os.remove()
                .map_err(|r| format!("{e}; and our filters could not be removed: {r}"))?;
            clear(os).map_err(|r| format!("{e}; {r}"))?;
        }
        return Err(format!("our filters are removed again: {e}"));
    }
    let Some(secs) = secs else {
        os.record(Some(leg)).map_err(|e| {
            format!("the filters are in, but the leg could not be written down for the devices' check: {e}")
        })?;
        say(&format!(
            "installed: {} filters on {on}, {approved} programs approved, kept across reboots",
            p.len()
        ));
        return Ok(());
    };
    say(&format!(
        "trial: {} filters on {on}, {approved} programs approved, for {secs} s (gone when dleg ends)",
        p.len()
    ));
    os.hold(secs);
    os.end();
    let left = os.read()?.len();
    if left > 0 {
        return Err(format!("{left} of the trial's filters are still there"));
    }
    say("trial ended: its filters are gone");
    Ok(())
}

#[cfg(test)]
mod tests;
