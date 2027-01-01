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
//! - The same lines hold the declared RX channels whose source a
//!   controller took off ([`DeviceState::taken_off`], dstack #739), by
//!   number from 1. They go with their channels like a subscription.
//! - Logs name channels by number, never by name (P6).

use std::collections::BTreeSet;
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
        toml::from_str(&record(text)).ok()
    }

    /// The record's lines, before the state's own, with `taken_off`'s (RX
    /// channels from 0) when there are any.
    pub(super) fn lines(&self, taken_off: &BTreeSet<usize>) -> io::Result<String> {
        let mut text = toml::to_string(self).map_err(io::Error::other)?;
        if !taken_off.is_empty() {
            let off = TakenOff {
                taken_off: taken_off.iter().map(|rx| rx + 1).collect(),
            };
            text += &toml::to_string(&off).map_err(io::Error::other)?;
        }
        Ok(text.lines().map(|l| format!("{MARK}{l}\n")).collect())
    }
}

/// The record's text in the state file's.
fn record(text: &str) -> String {
    let lines: Vec<&str> = text.lines().filter_map(|l| l.strip_prefix(MARK)).collect();
    lines.join("\n")
}

/// The declared RX channels a controller took the source off, by number
/// from 1: beside [`ConfigNames`]' keys in the record, whose readers pass
/// over it.
#[derive(Serialize, Deserialize)]
struct TakenOff {
    #[serde(default)]
    taken_off: BTreeSet<usize>,
}

/// [`DeviceState::taken_off`] (from 0) in the state file's `text`; none
/// without a record that says so.
pub(super) fn read_taken_off(text: &str) -> BTreeSet<usize> {
    toml::from_str(&record(text)).map_or_else(
        |_| BTreeSet::new(),
        |off: TakenOff| {
            (off.taken_off.iter())
                .filter_map(|n| n.checked_sub(1))
                .collect()
        },
    )
}

/// For each channel of the new `config` the channel of the state it was
/// (from 0), `None` for a new one. `recorded` are the channels' names in
/// the config the state was made with, `held` their names of now; names
/// compare case aside, as Dante's do.
///
/// 1. A name of the record is that channel, at whatever number.
/// 2. A name only the state holds (a controller gave it) is that channel,
///    unless its recorded name stands in the config too.
/// 3. Any other name is a channel renamed or a new one. It is the channel
///    at its own number when all such names stand at numbers whose channels
///    are gone (a list of the same length); else the one behind the channel
///    before it, or else the one at its own number, where that is gone.
///
/// One exception to 1 (wall-songs, #718): an old name past the old count
/// whose own number has a name of rule 3, with a channel in between that
/// kept name and number. There the old number was renamed, and its old
/// name is a new channel's.
fn origins(recorded: &[String], held: &[String], config: &[String]) -> Vec<Option<usize>> {
    let known = |name: &String| {
        position(recorded, name).or_else(|| {
            position(held, name).filter(|was| position(config, &recorded[*was]).is_none())
        })
    };
    let stays = |k: usize| (config.get(k)).is_some_and(|c| c.eq_ignore_ascii_case(&recorded[k]));
    let given_away = |was: usize| {
        (config.get(was)).is_some_and(|c| known(c).is_none())
            && (was + 1..recorded.len()).any(stays)
    };
    let mut from: Vec<Option<usize>> = config.iter().map(known).collect();
    let open: Vec<usize> = (0..config.len()).filter(|n| from[*n].is_none()).collect();
    let take = |from: &mut Vec<Option<usize>>, now: usize, was: usize| {
        if from[now].is_none() && was < recorded.len() && !from.contains(&Some(was)) {
            from[now] = Some(was);
        }
    };
    for now in recorded.len()..config.len() {
        if let Some(was) = from[now].filter(|was| given_away(*was)) {
            from[now] = None;
            take(&mut from, was, was);
        }
    }
    let in_place =
        config.len() == recorded.len() && open.iter().all(|now| !from.contains(&Some(*now)));
    if !in_place {
        for &now in &open {
            let before = now.checked_sub(1).and_then(|before| from[before]);
            if let Some(was) = before {
                take(&mut from, now, was + 1);
            }
        }
    }
    for now in open {
        take(&mut from, now, now);
    }
    from
}

/// Where `name` stands in `names`, case aside.
fn position(names: &[String], name: &str) -> Option<usize> {
    names.iter().position(|n| n.eq_ignore_ascii_case(name))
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
        .filter(|(i, name)| position(names, name).is_some_and(|was| was != *i))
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
            if self.config_channels.is_some() {
                warn!("the state file's recorded names are not of its channels: not used");
            }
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
        let (rx_from, tx_from) = (
            origins(&was.rx, &self.rx, &cfg.rx),
            origins(&was.tx, &self.tx, &cfg.tx),
        );
        // What a controller set for a channel: a name of its own, a
        // subscription or its removal, a place in a multicast flow.
        let rx_set = |n: &usize| {
            self.rx[n - 1] != was.rx[n - 1]
                || matches!(self.subscriptions.get(n - 1), Some(Some(_)))
                || self.taken_off.contains(&(n - 1))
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
        self.taken_off = (rx_from.iter().enumerate())
            .filter(|(_, was)| was.is_some_and(|was| self.taken_off.contains(&was)))
            .map(|(now, _)| now)
            .collect();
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
