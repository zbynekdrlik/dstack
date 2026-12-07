// SPDX-License-Identifier: MIT OR Apache-2.0

//! `dstack-far-trial`: the SNV trial of resend on request (dstack #524).
//! Glue only: [`dstack_far::trial::cli::parse`] reads the command line,
//! [`dstack_far::trial::run`] runs a side. The JSON lines go to stdout,
//! the log to stderr (`RUST_LOG`, default `info`).

use std::process::ExitCode;

use dstack_far::trial::cli::{self, Command, USAGE};
use dstack_far::trial::run::{RxRun, run_tx};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match cli::parse(args.iter().map(String::as_str)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("dstack-far-trial: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let mut out = std::io::stdout().lock();
    let ran = match command {
        Command::Help => {
            println!("{USAGE}");
            Ok(())
        }
        Command::Version => {
            println!("dstack-far-trial {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::Tx(o) => run_tx(&o, &mut out).map(|_| ()),
        Command::Rx(o) => RxRun::bind(&o).and_then(|r| r.run(&mut out)).map(|_| ()),
    };
    match ran {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("dstack-far-trial: {e}");
            ExitCode::FAILURE
        }
    }
}
