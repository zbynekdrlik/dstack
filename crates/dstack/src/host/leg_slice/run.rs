// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The call of [`super`]: this process's cgroup, `busctl`, the wait.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use tracing::info;

use super::{request, wanted};

/// Where cgroup v2 is mounted.
const CGROUPS: &str = "/sys/fs/cgroup";
/// How long [`join`] waits for the kernel to show the move.
const WAIT: Duration = Duration::from_secs(2);

/// Moves this process into the user's `dleg.slice` where the PC has one
/// (the module's doc). `app` is the program's name, ASCII letters only.
/// Call it before the first socket. An error is for the app to log: it
/// runs on, and the filter, where loaded, refuses its sends.
pub fn join(app: &str) -> Result<(), String> {
    let read = || std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let Some(slice) = wanted(&read()) else {
        return Ok(());
    };
    if !Path::new(CGROUPS).join(&slice).is_dir() {
        return Ok(());
    }
    let refused = |why: &str| {
        Err(format!(
            "not in the Dante leg's approved slice {} (dstack #629): {why}",
            slice.display()
        ))
    };
    match Command::new("busctl")
        .args(request(app, std::process::id()))
        .output()
    {
        Ok(o) if o.status.success() => {}
        Ok(o) => return refused(String::from_utf8_lossy(&o.stderr).trim()),
        Err(e) => return refused(&format!("busctl not run: {e}")),
    }
    let target = format!("/{}/", slice.display());
    if !crate::announce::link::hub::wait_for(|| read().contains(&target), WAIT) {
        return refused("the kernel does not show the move after 2 s");
    }
    info!("in the Dante leg's approved slice, dleg.slice (dstack #629)");
    Ok(())
}
