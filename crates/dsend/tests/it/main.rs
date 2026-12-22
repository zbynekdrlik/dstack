// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dsend's integration tests as one program (dstack #654): each file is a
//! module here, so the crate is linked once. No lock: `far_path` is the one
//! test with a device, and `cli`'s are over before it judges anything.

mod cli;
mod far_path;
