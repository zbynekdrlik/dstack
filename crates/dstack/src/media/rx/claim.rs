// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Who writes the RX rings (dstack #326, #307): the engine's pump, the
//! app's consumer or the RX thread, claimed once at the device's start
//! ([`RxShared`]'s `ring_writer`); the first claim holds for good. The
//! pump's and the app's claim open the device's kernel RX ring (dstack
//! #464, `kring.rs`), the RX thread's says why it has none. In the
//! low-latency profile the pump claims only when a ring opens
//! ([`RxShared::ring_intake`]): then the two split the slots (the pump the
//! ring's, the RX thread the rest, `split.rs`); without one nothing is
//! claimed and the RX thread writes every slot as before.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::{Intake, RxShared, split};

/// [`RxShared`]'s ring writer: not chosen yet.
pub(super) const WRITER_UNSET: u8 = 0;
/// The RX thread writes the rings ([`Receiver`](super::Receiver) holds
/// the [`Intake`]).
const WRITER_THREAD: u8 = 1;
/// The engine's pump writes them ([`RxShared::pump_intake`]).
const WRITER_PUMP: u8 = 2;
/// The app's consumer writes them ([`RxShared::app_intake`], dstack #307).
const WRITER_APP: u8 = 3;
/// The low-latency split (dstack #464, `split.rs`): the pump writes the
/// kernel ring's slots, the RX thread the rest ([`RxShared::ring_intake`]).
const WRITER_SPLIT: u8 = 4;

impl RxShared {
    /// The engine's pump claims the rings' writes (dstack #326, the normal
    /// profile; [`crate::stream::Pump::new`]): the [`Intake`] it drains
    /// before each block, unless the RX thread already writes them (its
    /// [`Receiver`](super::Receiver) was built first; then `None`, and
    /// nothing changes).
    pub fn pump_intake(self: &Arc<Self>) -> Option<Intake> {
        self.ring_writer
            .compare_exchange(
                WRITER_UNSET,
                WRITER_PUMP,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .ok()
            .map(|_| {
                self.open_kernel_ring();
                Intake::new(Arc::clone(self))
            })
    }

    /// The engine's pump in the low-latency profile (dstack #464,
    /// [`crate::stream::Pump::new`]): when the device's kernel RX ring
    /// opens (or one is open), it claims the slots the filter's table holds
    /// and drains them from the ring before each block, with no system
    /// call, while the RX thread keeps every other slot (`split.rs`);
    /// without a ring it claims nothing (the RX thread writes every slot,
    /// as before; the reason is logged once), and `None` then, or when
    /// another writer claimed first.
    ///
    /// A device with no RX channel takes no ring: the filter has 4 a
    /// adapter, taken in the order the devices start. A device with RX
    /// channels opens one at its start, flows or not yet (a ring opened
    /// later would need the claim made again); the fifth on an adapter
    /// reads its sockets. Every reason is an INFO line here, once
    /// (`kring::warns`): a PC whose filter cannot give a ring runs as
    /// before it had one.
    pub fn ring_intake(self: &Arc<Self>) -> Option<Intake> {
        if self.ring_writer.load(Ordering::Acquire) != WRITER_UNSET {
            return None;
        }
        if self.rings.is_empty() {
            self.kring.not_used_as(super::kring::Fallback::NoRx, true);
            return None;
        }
        self.open_kernel_ring_as(true);
        self.kring.attached()?;
        // Set before the claim, so the RX thread's claim finds it.
        let _ = self.split.set(split::Split::new(self.rings.len()));
        self.ring_writer
            .compare_exchange(
                WRITER_UNSET,
                WRITER_SPLIT,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .ok()
            .map(|_| Intake::for_ring(Arc::clone(self)))
    }

    /// Whether the rings' writes are split between the pump (the kernel
    /// ring's slots) and the RX thread ([`RxShared::ring_intake`]).
    pub fn ring_splits(&self) -> bool {
        self.ring_writer.load(Ordering::Acquire) == WRITER_SPLIT
    }

    /// Whether the engine's pump writes the rings ([`RxShared::pump_intake`]);
    /// else the RX thread or the app does.
    pub fn pump_writes(&self) -> bool {
        self.ring_writer.load(Ordering::Acquire) == WRITER_PUMP
    }

    /// The app claims the rings' writes (dstack #307): the [`Intake`] the
    /// thread with the deadline (an output callback, dlink's
    /// `bridge::RxPull`) drains just before it reads the rings by
    /// position, so neither the pump's lateness nor a helper thread's
    /// stands between a packet in its socket and the read. Claimed before
    /// the pump and the RX thread (`embed::Embedded::start_pulling`); `None`
    /// when one of them claimed first, and nothing changes.
    pub fn app_intake(self: &Arc<Self>) -> Option<Intake> {
        self.ring_writer
            .compare_exchange(
                WRITER_UNSET,
                WRITER_APP,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .ok()
            .map(|_| {
                self.open_kernel_ring();
                Intake::for_app(Arc::clone(self))
            })
    }

    /// Whether the app writes the rings ([`RxShared::app_intake`]).
    pub fn app_writes(&self) -> bool {
        self.ring_writer.load(Ordering::Acquire) == WRITER_APP
    }

    /// The RX thread's writer ([`RxShared::thread_writes`]), or its part of
    /// the low-latency split once (dstack #464, [`RxShared::ring_intake`]);
    /// `None` when another writer has the rings.
    pub(super) fn thread_intake(self: &Arc<Self>) -> Option<Intake> {
        if self.thread_writes() {
            return Some(Intake::for_rx_thread(Arc::clone(self)));
        }
        let split = self.split.get().filter(|_| self.ring_splits())?;
        split
            .claim_thread()
            .then(|| Intake::for_thread(Arc::clone(self)))
    }

    /// The RX thread claims the rings' writes: `true` when it is the first
    /// claim (the device's one RX thread); a pump's claim or another
    /// receiver's before it leaves this one without writes.
    pub(super) fn thread_writes(&self) -> bool {
        let claimed = self
            .ring_writer
            .compare_exchange(
                WRITER_UNSET,
                WRITER_THREAD,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok();
        // dstack #464: no kernel ring for the RX thread (it waits on its
        // sockets' poll; a ring is read per block by a drain).
        if claimed {
            self.kring.not_used(super::kring::thread_fallback());
        }
        claimed
    }
}
