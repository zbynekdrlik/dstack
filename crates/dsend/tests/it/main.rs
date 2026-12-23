// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dsend's integration tests as one program (dstack #654): each file is a
//! module here, so the crate is linked once. A test that runs a device
//! takes [`one_device::hold`].

mod cli;
mod far_path;
#[path = "../../../dstack/tests/it/one_device.rs"]
mod one_device;
