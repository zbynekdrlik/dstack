// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A program of its own: it installs the global allocator that sees an
//! allocation on a real-time path. dlink's allocation tests are its
//! modules (dstack #654): `assert_no_alloc` counts violations per thread,
//! and each test runs its whole judged path on its own.

mod rated_alloc;
mod rx_pull_alloc;
mod tx_pull_alloc;

#[global_allocator]
static ALLOCATOR: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;
