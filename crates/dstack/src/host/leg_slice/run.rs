// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The call of [`super`]: this process's cgroup, `busctl`, the wait.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use tracing::{info, warn};

use super::{request, wanted};

/// Where cgroup v2 is mounted.
const CGROUPS: &str = "/sys/fs/cgroup";
/// How long [`join`] waits for the kernel to show the move.
const WAIT: Duration = Duration::from_secs(2);

/// Moves this process into the user's `dleg.slice` where the PC has one
/// (the module's doc). `app` is the program's name, ASCII letters only.
/// Call it before the first socket. A failure is a warning: the app runs
/// on, and the filter, where loaded, refuses its sends.
pub fn join(app: &str) {
    let read = || std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let Some(slice) = wanted(&read()) else {
        return;
    };
    if !Path::new(CGROUPS).join(&slice).is_dir() {
        return;
    }
    match Command::new("busctl")
        .args(request(app, std::process::id()))
        .output()
    {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            let why = String::from_utf8_lossy(&o.stderr);
            warn!(
                why = why.trim(),
                "not in the Dante leg's approved slice (dstack #629)"
            );
            return;
        }
        Err(e) => {
            warn!(error = %e, "not in the Dante leg's approved slice: busctl not run (dstack #629)");
            return;
        }
    }
    let target = format!("/{}/", slice.display());
    if crate::announce::link::hub::wait_for(|| read().contains(&target), WAIT) {
        info!("in the Dante leg's approved slice, dleg.slice (dstack #629)");
    } else {
        warn!("not in the Dante leg's approved slice after 2 s (dstack #629)");
    }
}
