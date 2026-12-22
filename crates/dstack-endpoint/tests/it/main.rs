// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack-endpoint's integration tests as one program (dstack #654): each
//! file is a module here, so the crate is linked once.

mod dmdns_unit;
#[cfg(any(target_os = "linux", windows))]
mod mdns_service;
#[cfg(any(target_os = "linux", windows))]
#[path = "../../../dstack/tests/it/one_device.rs"]
mod one_device;
