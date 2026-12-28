// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack-far's integration tests as one program (dstack #654): each file
//! is a module here, so the crate is linked once. The tests that run a
//! device, judge real time or load a CPU take [`one_device::hold`].

mod lossy;
#[path = "../../../dstack/tests/it/one_device.rs"]
mod one_device;
mod rename;
mod standing_delay;
mod trial;
mod whole_path;
