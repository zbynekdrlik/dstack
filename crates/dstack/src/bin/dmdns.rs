// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! `dmdns`: the PC's one mDNS process for dstack devices (dstack #612).
//! Glue only: [`dstack::announce::link::cli::main`] does the work.

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    dstack::announce::link::cli::main(&args)
}
