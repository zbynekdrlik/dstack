// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! `dleg`: only approved programs on the Dante leg (dstack #629). Glue
//! only: [`dstack::host::leg_allow::cli`] does the work (its docs list the
//! commands), on Windows through the WFP calls of
//! `dstack::host::leg_allow::windows`.

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut say = |line: &str| println!("{line}");
    #[cfg(windows)]
    let code = dstack::host::leg_allow::cli::exit_code(
        &args,
        Some(&mut dstack::host::leg_allow::windows::Wfp::new()),
        &mut say,
    );
    #[cfg(not(windows))]
    let code = dstack::host::leg_allow::cli::exit_code(&args, None, &mut say);
    std::process::ExitCode::from(code)
}
