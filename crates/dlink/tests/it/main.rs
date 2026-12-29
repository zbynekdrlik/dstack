// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dlink's integration tests as one program (dstack #654): each file is a
//! module here, so the crate is linked once. The tests that meet over a
//! port, the mDNS socket or the CPU take [`one_device::hold`]; a test that
//! needs a process of its own stays a file beside this folder, its reason
//! in its first line. Every device here sets the `normal` timing profile
//! (one per process).

mod flow_start;
mod handoff_lead;
mod kept;
mod link;
#[path = "../../../dstack/tests/it/one_device.rs"]
mod one_device;
mod play_at_stamp;
mod pump_late_both;
mod pump_late_count;
mod rated_fixed;
mod resend_path;
mod rx_pull;
mod rx_pull_held;
mod stop_frees;
mod tape;
mod tx_pull;
mod tx_pull_counts;

// The bridge tests' witnesses, shared by path with dstack-asio's `tests/it`.
#[path = "consumer/witness.rs"]
mod consumer_witness;
#[path = "tx_restart/restarts.rs"]
mod restarts;
#[path = "consumer/sender.rs"]
mod sender;
#[path = "writer/witness.rs"]
mod writer_witness;
