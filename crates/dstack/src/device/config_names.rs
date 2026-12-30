// SPDX-License-Identifier: MIT OR Apache-2.0

//! The config's channel names the state was made with or last followed
//! (dstack #718): what tells a name the config gave from one Dante
//! Controller gave.
//!
//! - A channel is its config name: one that stands at another number in
//!   the new config moved there, and what a controller set for it (its
//!   subscription, its name, its place in a multicast flow) goes with it.
//!   One that is gone takes that along ([`origins`], dstack #726).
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

/// For each channel of the new `config` the `recorded` channel it was
/// (from 0), `None` for a new one.
///
/// - A name of the record is that channel, at whatever number. Except an
///   old name past the old count whose own number has a name the record
///   does not hold, with a channel in between that kept name and number:
///   there the old number was renamed and its name given to a new channel
///   (wall-songs, #718).
/// - A name the record does not hold, right behind a known channel, is the
///   record's next channel renamed, when that one is not in the config any
///   more; else a new channel.
fn origins(recorded: &[String], config: &[String]) -> Vec<Option<usize>> {
    let stays = |k: usize| config.get(k) == Some(&recorded[k]);
    let given_away = |was: usize, now: usize| {
        now >= recorded.len()
            && config.get(was).is_some_and(|c| !recorded.contains(c))
            && (was + 1..recorded.len()).any(stays)
    };
    let mut from: Vec<Option<usize>> = (config.iter().enumerate())
        .map(|(now, name)| {
            let was = recorded.iter().position(|r| r == name)?;
            (!given_away(was, now)).then_some(was)
        })
        .collect();
    for now in 0..from.len() {
        if from[now].is_some() {
            continue;
        }
        let next = match now.checked_sub(1) {
            None => Some(0),
            Some(before) => from[before].map(|was| was + 1),
        };
        from[now] = next.filter(|was| *was < recorded.len() && !from.contains(&Some(*was)));
    }
    from
}

/// What a new config did to one direction's channels, by number from 1.
#[derive(Debug, Default)]
struct Followed {
    renamed: Vec<usize>,
    /// Old and new number.
    moved: Vec<(usize, usize)>,
    /// Old numbers of the channels taken out.
    gone: Vec<usize>,
}

/// The `names` at their channels' places in `config` (`from`, [`origins`]):
/// a kept channel's name of now, a renamed or new one's of the config.
fn follow(
    names: &mut Vec<String>,
    recorded: &[String],
    config: &[String],
    from: &[Option<usize>],
) -> Followed {
    let mut out = Followed::default();
    let mut now = config.to_vec();
    for (i, was) in from.iter().enumerate() {
        let Some(was) = *was else { continue };
        if recorded[was] == config[i] {
            now[i].clone_from(&names[was]);
        } else {
            out.renamed.push(i + 1);
        }
        if was != i {
            out.moved.push((was + 1, i + 1));
        }
    }
    out.gone = (0..recorded.len())
        .filter(|was| !from.contains(&Some(*was)))
        .map(|was| was + 1)
        .collect();
    *names = now;
    out
}

/// The channels of `config` (from 1) whose name the state holds at another
/// number.
fn elsewhere(names: &[String], config: &[String]) -> Vec<usize> {
    (config.iter().enumerate())
        .filter(|(i, name)| names.get(*i) != Some(name) && names.contains(name))
        .map(|(i, _)| i + 1)
        .collect()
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
    /// Follows `cfg`'s channel names, before the counts are fitted: with
    /// the record the lists are `cfg`'s afterwards, in its order. Without
    /// one (or with one that is not of these lists) they stay as they are,
    /// and a warning says when channels seem to have moved.
    pub(super) fn follow_channel_names(&mut self, cfg: &DeviceConfig) {
        let was = (self.config_channels.as_ref()).filter(|was| {
            was.rx.len() == self.rx.len()
                && was.tx.len() == self.tx.len()
                && self.subscriptions.len() <= self.rx.len()
        });
        let Some(was) = was else {
            let rx = elsewhere(&self.rx, &cfg.rx);
            let tx = elsewhere(&self.tx, &cfg.tx);
            if !(rx.is_empty() && tx.is_empty()) {
                warn!(
                    ?rx,
                    ?tx,
                    "the config has channels at other numbers than the state file, \
                     which does not say what moved: check their subscriptions"
                );
            }
            return;
        };
        let (rx_from, tx_from) = (origins(&was.rx, &cfg.rx), origins(&was.tx, &cfg.tx));
        // What a controller set for a channel: a name of its own, a
        // subscription, a place in a multicast flow.
        let rx_set = |n: &usize| {
            self.rx[n - 1] != was.rx[n - 1]
                || matches!(self.subscriptions.get(n - 1), Some(Some(_)))
        };
        let tx_set = |n: &usize| {
            self.tx[n - 1] != was.tx[n - 1]
                || (self.multicast.iter()).any(|f| f.channels.iter().any(|&c| usize::from(c) == *n))
        };
        let (mut rx_names, mut tx_names) = (self.rx.clone(), self.tx.clone());
        let rx = follow(&mut rx_names, &was.rx, &cfg.rx, &rx_from);
        let tx = follow(&mut tx_names, &was.tx, &cfg.tx, &tx_from);
        let lost_rx: Vec<usize> = rx.gone.iter().copied().filter(rx_set).collect();
        let lost_tx: Vec<usize> = tx.gone.iter().copied().filter(tx_set).collect();

        (self.rx, self.tx) = (rx_names, tx_names);
        if !self.subscriptions.is_empty() {
            let of = |was: &Option<usize>| self.subscriptions.get((*was)?).cloned().flatten();
            self.subscriptions = rx_from.iter().map(of).collect();
        }
        for flow in &mut self.multicast {
            let now = |c: &u16| {
                let was = usize::from(*c).checked_sub(1)?;
                let i = tx_from.iter().position(|from| *from == Some(was))?;
                u16::try_from(i + 1).ok()
            };
            flow.channels = flow.channels.iter().filter_map(now).collect();
        }
        self.multicast.retain(|flow| !flow.channels.is_empty());

        if !(rx.renamed.is_empty() && tx.renamed.is_empty()) {
            info!(rx = ?rx.renamed, tx = ?tx.renamed, "the config renamed channels (saved)");
        }
        if !(rx.moved.is_empty() && tx.moved.is_empty()) {
            info!(
                rx = ?rx.moved,
                tx = ?tx.moved,
                "the config moved channels, each with what was set for it: \
                 old and new number (saved)"
            );
        }
        if !(lost_rx.is_empty() && lost_tx.is_empty()) {
            warn!(
                rx = ?lost_rx,
                tx = ?lost_tx,
                "the config took out channels a controller had set up: their names, \
                 subscriptions and multicast flows are gone (old numbers, saved)"
            );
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
