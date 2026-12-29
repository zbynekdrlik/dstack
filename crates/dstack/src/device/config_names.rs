// SPDX-License-Identifier: MIT OR Apache-2.0

//! The config's channel names the state was made with or last followed
//! (dstack #718): what tells a name the config gave from one Dante
//! Controller gave.
//!
//! - A config that names a channel otherwise than the record renamed it,
//!   and wins over any name the state holds, as the device's name does
//!   ([`DeviceState::follow_config_name`]). A controller's rename under an
//!   unchanged config stays.
//! - A file without a record (written before v1.5.3) keeps its names, as
//!   nothing says where they came from, and gets one.
//! - The record stands in comment lines of the state file ([`MARK`]):
//!   every version refuses a file with a key it does not know, so a key of
//!   its own would leave a device rolled back to one before without a
//!   start. Such a version's save drops the record.
//! - Logs name channels by number, never by name (P6).

use std::io;

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::{DeviceConfig, DeviceState};

/// What a line of the record begins with in the state file.
const MARK: &str = "#@ ";

/// The config's channel names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigNames {
    pub rx: Vec<String>,
    pub tx: Vec<String>,
}

impl ConfigNames {
    pub(super) fn of(cfg: &DeviceConfig) -> Self {
        Self {
            rx: cfg.rx.clone(),
            tx: cfg.tx.clone(),
        }
    }

    /// The record in the state file's `text`; `None` without one, or with
    /// one that cannot be read.
    pub(super) fn read(text: &str) -> Option<Self> {
        let lines: Vec<&str> = text.lines().filter_map(|l| l.strip_prefix(MARK)).collect();
        toml::from_str(&lines.join("\n")).ok()
    }

    /// The record's lines, before the state's own.
    pub(super) fn lines(&self) -> io::Result<String> {
        let text = toml::to_string(self).map_err(io::Error::other)?;
        Ok(text.lines().map(|l| format!("{MARK}{l}\n")).collect())
    }
}

/// Gives each channel whose config name is no longer the recorded one the
/// config's; returns those channels (from 1).
fn follow(names: &mut [String], recorded: &[String], config: &[String]) -> Vec<usize> {
    let mut renamed = Vec::new();
    for (i, (name, (was, now))) in names
        .iter_mut()
        .zip(recorded.iter().zip(config))
        .enumerate()
    {
        if was != now {
            name.clone_from(now);
            renamed.push(i + 1);
        }
    }
    renamed
}

/// Gives a channel whose kept name another channel needs its config name
/// back, until no two clash; returns those channels (from 1). A TX name
/// may not be another channel's default name either (`defaults_too`, as
/// [`super::channel_problems`] has it). The config's names are distinct,
/// so each channel gives way at most once.
fn give_way(names: &mut [String], config: &[String], defaults_too: bool) -> Vec<usize> {
    let clash = |names: &[String]| {
        names.iter().enumerate().position(|(i, name)| {
            let same = |others: &[String]| {
                (others.iter().enumerate()).any(|(j, o)| j != i && o.eq_ignore_ascii_case(name))
            };
            *name != config[i] && (same(names) || (defaults_too && same(config)))
        })
    };
    let mut gave = Vec::new();
    while let Some(i) = clash(names) {
        names[i].clone_from(&config[i]);
        gave.push(i + 1);
    }
    gave
}

impl DeviceState {
    /// Follows `cfg`'s channel names, before the counts are fitted.
    pub(super) fn follow_channel_names(&mut self, cfg: &DeviceConfig) {
        let Some(was) = &self.config_channels else {
            return;
        };
        let rx = follow(&mut self.rx, &was.rx, &cfg.rx);
        let tx = follow(&mut self.tx, &was.tx, &cfg.tx);
        if !(rx.is_empty() && tx.is_empty()) {
            info!(?rx, ?tx, "the config renamed channels (saved)");
        }
    }

    /// Records `cfg`'s channel names, once the counts are fitted; `true`
    /// when they were others, or none: the state must be saved. A kept name
    /// a channel of the changed config needs gives way first: the device
    /// starts, and says so.
    pub(super) fn record_channel_names(&mut self, cfg: &DeviceConfig) -> bool {
        let now = ConfigNames::of(cfg);
        if self.config_channels.as_ref() == Some(&now) {
            return false;
        }
        let rx = give_way(&mut self.rx, &cfg.rx, false);
        let tx = give_way(&mut self.tx, &cfg.tx, true);
        if !(rx.is_empty() && tx.is_empty()) {
            warn!(
                ?rx,
                ?tx,
                "channels gave their names to others the config names so, \
                 and have the config's own names now (saved)"
            );
        }
        self.config_channels = Some(now);
        true
    }
}
