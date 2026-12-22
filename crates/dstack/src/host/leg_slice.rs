// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! An app of ours started by the desktop joins the Dante leg's approved
//! programs on Linux (dstack #629).
//!
//! `tools/linux/dante-leg-allow.nft` lets only sockets made in the two
//! `dleg.slice` slices send on the leg. A service says so in its unit
//! (`Slice=dleg.slice`); an app of the desktop's autostart has none: it
//! runs in a scope under `app.slice`. [`join`] asks the user's systemd for
//! a scope of the app's own in `dleg.slice`.
//!
//! Only where the user's `dleg.slice` exists: a PC prepared for the filter,
//! whose admin gave the slice the limits `app.slice` has (an OBS PC keeps
//! tools off OBS's cores there). Never out of a service: its admin wrote
//! its unit. The kernel ties a socket to the cgroup it was made in, so the
//! call comes before any socket.

use std::path::PathBuf;

/// The approved programs' slice, of either systemd manager.
const SLICE: &str = "dleg.slice";

/// The user manager's `dleg.slice` (a path under the cgroup mount) a process
/// with this `/proc/self/cgroup` may move to; `None` for one that is there
/// already, runs as a service, or is not the user manager's.
fn wanted(proc_cgroup: &str) -> Option<PathBuf> {
    let path = proc_cgroup.lines().find_map(|l| l.strip_prefix("0::/"))?;
    let parts: Vec<&str> = path.split('/').collect();
    let manager = parts
        .iter()
        .position(|p| p.starts_with("user@") && p.ends_with(".service"))?;
    let below = &parts[manager..];
    if below.contains(&SLICE) || !below.last()?.ends_with(".scope") {
        return None;
    }
    Some(parts[..=manager].iter().collect::<PathBuf>().join(SLICE))
}

/// `busctl`'s arguments of the request: a transient scope of `app`'s
/// process `pid` in [`SLICE`]. At most 2 s: D-Bus's own 25 s would hold up
/// the app's start at a busy logon.
fn request(app: &str, pid: u32) -> Vec<String> {
    [
        "--user",
        "--timeout=2",
        "call",
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
        "StartTransientUnit",
        "ssa(sv)a(sa(sv))",
        &format!("dstack-{app}-{pid}.scope"),
        "fail",
        "2",
        "PIDs",
        "au",
        "1",
        &pid.to_string(),
        "Slice",
        "s",
        SLICE,
        "0",
    ]
    .map(String::from)
    .to_vec()
}

mod run;
pub use run::join;

#[cfg(test)]
mod tests {
    use super::*;

    const USER: &str = "user.slice/user-1000.slice/user@1000.service";

    fn line(below: &str) -> String {
        format!("0::/{USER}/{below}\n")
    }

    /// dtray on the presenter PC, 22.12.2026.
    #[test]
    fn a_desktop_app_moves_to_its_managers_slice() {
        let to = Some(PathBuf::from(format!("{USER}/dleg.slice")));
        assert_eq!(
            wanted(&line("app.slice/app-gnome-dtray-1799.scope")),
            to,
            "autostart"
        );
        assert_eq!(
            wanted(&line("app.slice/vte-spawn-1.scope")),
            to,
            "a terminal"
        );
        // cgroup v1 lines before it (a hybrid mount).
        let hybrid = format!("1:name=systemd:/x\n{}", line("app.slice/a.scope"));
        assert_eq!(wanted(&hybrid), to);
    }

    #[test]
    fn a_service_a_session_and_an_approved_app_stay() {
        for text in [
            line("dleg.slice/dstack-dtray-7.scope"),
            line("app.slice/dlisten.service"),
            line("init.scope").replace("user@1000.service", "session-3.scope"),
            "0::/system.slice/presenter.service\n".into(),
            "0::/system.slice/foo.service/x.scope\n".into(),
            "0::/user@x.slice/x.scope\n".into(),
            "0::/user.slice/user-1000.slice/session-3.scope\n".into(),
            format!("0::/{USER}\n"),
            "0::/\n".into(),
            "1:name=systemd:/x\n".into(),
            String::new(),
        ] {
            assert_eq!(wanted(&text), None, "{text}");
        }
    }

    #[test]
    fn the_request_names_the_scope_the_pid_and_the_slice() {
        let r = request("dtray", 1799).join(" ");
        assert!(
            r.ends_with(
                "StartTransientUnit ssa(sv)a(sa(sv)) dstack-dtray-1799.scope fail \
                 2 PIDs au 1 1799 Slice s dleg.slice 0"
            ),
            "{r}"
        );
        assert!(
            r.starts_with("--user --timeout=2 call org.freedesktop.systemd1 "),
            "{r}"
        );
    }
}
