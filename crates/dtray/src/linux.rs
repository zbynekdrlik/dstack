// SPDX-License-Identifier: MIT OR Apache-2.0

//! The tray on Linux: the glue between the shared icon (`wstack_tray`,
//! dstack #698: GTK's loop, one tray a user session) and the PC's devices
//! ([`Tray`]). The icon's thread calls [`Turn::take`] with each line chosen
//! in the menu and at least every 100 ms; once a second the devices are
//! read. The log and an error go to stderr (the session's log).
//!
//! [`autostart`]: the XDG autostart entry for `dtray --autostart on|off`.

use std::time::{Duration, Instant};

use dtray::desktop;
use dtray::panel::Command;
use wstack_tray::{Event, Next};

use crate::tray::{Action, Tray};

/// How often the devices are read.
const TICK: Duration = Duration::from_secs(1);
/// An environment variable as a path, when set.
fn env_path(name: &str) -> Option<std::path::PathBuf> {
    std::env::var_os(name).map(Into::into)
}

/// Runs the tray until Exit; a second start in the session leaves at once.
/// Fails at once without a desktop (GTK cannot start).
pub fn run() -> Result<(), String> {
    dtray::cli::init_log();
    // Before any socket, GTK's own included (dstack #629).
    if let Err(e) = dstack::host::leg_slice::join("dtray") {
        eprintln!("dtray: {e}");
    }
    let mut turn = Turn {
        tray: None,
        next: Instant::now(),
    };
    wstack_tray::Tray::new("dtray", dtray::icon::starting())
        .drive(move |event| turn.take(event))
        .map(|_| ())
        .map_err(|e| format!("no desktop to show the tray on: {e}"))
}

/// What the icon's thread does for dtray.
struct Turn {
    /// None before the first turn, which only the session's one tray gets.
    tray: Option<Tray>,
    /// When the devices are read again.
    next: Instant,
}

impl Turn {
    fn take(&mut self, event: Option<Event<Command>>) -> Next<Command> {
        let now = Instant::now();
        let Some(tray) = &mut self.tray else {
            dtray::usage::start(dtray::usage::dir(), true);
            let shown = self.tray.insert(Tray::start()).shown();
            self.next = now + TICK;
            return Next::Show(shown);
        };
        if let Some(Event::Does(cmd)) = event {
            let (kind, label) = dtray::usage::menu_item(&cmd);
            dtray::usage::note("menu", kind, &label, dtray::usage::Action::Click);
            match tray.act(cmd) {
                None => {}
                Some(Action::Exit) => return Next::End,
                Some(Action::Copy(text)) => wstack_tray::copy(&text),
                Some(Action::Error(err)) => eprintln!("{err}"),
            }
        }
        if now < self.next {
            return Next::Stay;
        }
        self.next = now + TICK;
        tray.tick();
        Next::Show(tray.shown())
    }
}

/// Writes (`on`) or removes the user's autostart entry
/// ([`desktop::autostart_file`], [`desktop::desktop_entry`]); removing one
/// that is not there is done.
pub fn autostart(on: bool) -> Result<(), String> {
    let file = desktop::autostart_file(
        env_path("XDG_CONFIG_HOME").as_deref(),
        env_path("HOME").as_deref(),
    )
    .ok_or_else(|| "neither XDG_CONFIG_HOME nor HOME is set".to_string())?;
    if on {
        let exe = std::env::current_exe().map_err(|e| format!("the program's path: {e}"))?;
        let text = desktop::desktop_entry(&exe).ok_or_else(|| {
            "the program's path cannot be written in an autostart entry".to_string()
        })?;
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(&file, text).map_err(|e| format!("{}: {e}", file.display()))?;
    } else {
        match std::fs::remove_file(&file) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", file.display())),
        }
    }
    Ok(())
}
