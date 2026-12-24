// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The records announced under another name than their own (dstack #680).
//! When another responder holds a record's name, the daemon announces it
//! as `<name> (2)` (RFC 6762 section 9). A Dante device then has a name no
//! console subscribes to, so it is never silent: a WARN at each change
//! with the other's data and address, and the list here, read by the hub's
//! status and by the device's own (`mdns_renamed`), as long as it lasts.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use mdns_sd::NameEvent;
use tracing::{info, warn};

/// The most characters of the other record's data that are kept.
const DATA_SHOWN: usize = 120;

/// A record announced under another name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Renamed {
    /// Its own name: a full service name, or a host.
    pub record: String,
    /// The name it is announced under.
    pub now: String,
    /// Who holds its own name: the address and data of the answer.
    pub by: String,
}

/// The renamed records of one daemon, or of one link to the hub, by their
/// own name in lower case.
#[derive(Debug, Default)]
pub struct Names {
    list: Mutex<BTreeMap<String, Renamed>>,
}

fn told(r: &Renamed) {
    warn!(
        record = r.record,
        now = r.now,
        by = r.by,
        "mDNS: another device on the network holds this name, so ours is announced under \
         another one: no one finds it by its own name (restart it once the other is gone)"
    );
}

impl Names {
    fn list(&self) -> MutexGuard<'_, BTreeMap<String, Renamed>> {
        self.list.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The daemon's event. A name's change is told once, also when several
    /// of its records clashed.
    pub fn on(&self, event: NameEvent) {
        match event {
            NameEvent::Changed {
                original,
                now,
                ty,
                theirs,
                from,
                ..
            } => {
                let ty = ty.to_string();
                let ty = ty.trim_start_matches("TYPE_");
                // A TXT record's data can be long.
                let theirs: String = theirs.chars().take(DATA_SHOWN).collect();
                let r = Renamed {
                    by: format!("{from} ({ty} {theirs})"),
                    record: original,
                    now,
                };
                let key = r.record.to_lowercase();
                let mut list = self.list();
                if list.get(&key).is_none_or(|had| had.now != r.now) {
                    told(&r);
                    list.insert(key, r);
                }
            }
            NameEvent::Forgotten { original } => {
                if self.list().remove(&original.to_lowercase()).is_some() {
                    info!(
                        record = original,
                        "mDNS: the renamed record is withdrawn; its next announcement asks \
                         for its own name again"
                    );
                }
            }
        }
    }

    /// The list a hub told is now `all`: each new change told here too.
    pub fn replace(&self, all: Vec<Renamed>) {
        let mut list = self.list();
        let before = std::mem::take(&mut *list);
        for r in all {
            let key = r.record.to_lowercase();
            if before.get(&key) != Some(&r) {
                told(&r);
            }
            list.insert(key, r);
        }
    }

    /// Every renamed record now, by name.
    pub fn all(&self) -> Vec<Renamed> {
        self.list().values().cloned().collect()
    }

    /// The renamed records among `names` (lower case).
    pub fn among(&self, names: impl Fn(&str) -> bool) -> Vec<Renamed> {
        self.list()
            .iter()
            .filter(|(k, _)| names(k))
            .map(|(_, r)| r.clone())
            .collect()
    }
}

#[cfg(test)]
pub(crate) mod tests;
