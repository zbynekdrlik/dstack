// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A flow that keeps losing packets is asked for again (dstack #707).

use super::{MAX_FLOWS, Manager};
use crate::media::late::Loss;

/// How often a transmitter's flows were asked for again because of loss.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LossAsks {
    /// Since the device started.
    pub count: u64,
    /// The newest, on the control side's clock, ns.
    pub last_ns: u64,
}

impl Manager {
    /// One look of the loss watch.
    pub fn note_losses(&mut self, _now: u64, _packets: &[u64; MAX_FLOWS], _losses: &[Loss]) {}

    /// Of the transmitter of the flow in `slot`.
    pub fn loss_asks(&self, _slot: usize) -> Option<LossAsks> {
        None
    }
}
