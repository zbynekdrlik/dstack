// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack-asio's integration tests as one program (dstack #654): each file
//! is a module here, so the crate is linked once. Each test that runs a
//! device or loads a CPU takes [`one_device::hold`]. `rtsan` and `alloc`
//! stay programs of their own. Every device here sets the `normal` timing
//! profile (one per process).

mod asrc_seed;
mod from_asio_pull;
#[path = "../../../dstack/tests/it/one_device.rs"]
mod one_device;
mod to_asio_pull;

// dlink's witnesses of a bridge test's threads.
#[path = "../../../dlink/tests/it/consumer/witness.rs"]
mod consumer_witness;
#[path = "../../../dlink/tests/it/tx_restart/restarts.rs"]
mod restarts;
#[path = "../../../dlink/tests/it/consumer/sender.rs"]
mod sender;
#[path = "../../../dlink/tests/it/writer/witness.rs"]
mod writer_witness;
