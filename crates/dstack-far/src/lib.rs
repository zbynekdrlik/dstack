// SPDX-License-Identifier: MIT OR Apache-2.0

//! The far sender's transport (dstack #543, the owner's concept in #542).
//!
//! A PC without a wired Dante leg (a notebook on Wi-Fi) cannot be a Dante
//! device: mDNS and PTP do not cross a router, and Wi-Fi's jitter is far
//! past any Dante latency. It sends its audio instead over routed IP to a
//! bridge on a PC that has a Dante leg; the bridge plays it into a dlink TX
//! device of its own. Low latency does not matter on this path: a fixed
//! receive buffer (300 ms by default) and resends on request carry the
//! audio through loss and jitter with nothing concealed.
//!
//! - [`wire`]: the datagrams (version 1): audio with its sequence and the
//!   sender's sample index, and NACKs of missing ranges.
//! - [`send`]: the sender, with a 1 s history it resends from.
//! - [`receive`]: the far buffer, pure on the caller's clock: the fixed
//!   buffer, the NACK schedule, the release line that follows the sender's
//!   clock, and the counters (received, lost, asked again, recovered in
//!   time, too late, concealed).
//! - [`bridge`]: the receive side as a running bridge, with two binds: the
//!   Dante device on the Dante leg's address and the stream's UDP listener
//!   on a separate routed address (nothing but Dante goes on the leg). It
//!   accepts only its configured sender's address. dcontroller hosts the
//!   bridges (dcontroller#190).
//!
//! - [`rename`]: renaming a bridge's Dante device from its sender in two
//!   steps, a plan and the rename: the bridge renames itself; its host
//!   (dcontroller) only plans and re-routes the receivers the user
//!   confirmed (dcontroller#217).
//!
//! - [`trial`]: the SNV trial of the resend at Dante's shape (dstack #524),
//!   the `dstack-far-trial` binary.
//!
//! Version 1 has no authentication on the wire: the bridge's sender filter
//! (an address dcontroller gives) is the only check.

pub mod bridge;
pub mod receive;
pub mod rename;
pub mod send;
pub mod trial;
pub mod wire;
