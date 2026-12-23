// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! What the once-a-second loss watch keeps for the loss figures (dstack
//! #673, [`crate::info::loss_figures`]): the kernel's drops as a count that
//! only grows (one read of its table can miss a socket's row) and the
//! newest loss's wall time (its media position dates it only while the
//! clock's time base stands).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::RxShared;

/// The watch's figures, summed over the flow slots.
#[derive(Debug, Default)]
pub(super) struct Seen {
    drops: AtomicU64,
    drops_known: AtomicBool,
    /// 0: none yet.
    last_unix_ms: AtomicU64,
}

/// [`RxShared::losses_seen`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LossesSeen {
    /// Datagrams the kernel dropped at our flow slots' own sockets (the
    /// unicast flows'; a group socket's are not read) since the watch's first
    /// look; `None` where they cannot be read.
    pub socket_drops: Option<u64>,
    /// The newest loss's wall time, ms since the Unix epoch.
    pub last_unix_ms: Option<u64>,
}

impl RxShared {
    /// One look of the loss watch: `drops` more datagrams dropped (`None`:
    /// not readable) and the wall time of the look's newest loss (`None`:
    /// no loss: the kept one stays).
    pub(crate) fn note_losses(&self, drops: Option<u64>, last_unix_ms: Option<u64>) {
        if let Some(n) = drops {
            self.losses.drops.fetch_add(n, Ordering::Relaxed);
            self.losses.drops_known.store(true, Ordering::Relaxed);
        }
        if let Some(ms) = last_unix_ms {
            self.losses.last_unix_ms.store(ms, Ordering::Relaxed);
        }
    }

    /// What the loss watch kept, as of its last look.
    pub fn losses_seen(&self) -> LossesSeen {
        LossesSeen {
            socket_drops: self
                .losses
                .drops_known
                .load(Ordering::Relaxed)
                .then(|| self.losses.drops.load(Ordering::Relaxed)),
            last_unix_ms: Some(self.losses.last_unix_ms.load(Ordering::Relaxed))
                .filter(|&ms| ms != 0),
        }
    }
}
