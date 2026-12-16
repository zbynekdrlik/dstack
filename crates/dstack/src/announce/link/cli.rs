// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! `dmdns`'s command line (dstack #612): the PC's mDNS hub in the
//! foreground (Linux, under systemd's `tools/linux/dmdns.service`, and a
//! Windows console), or `dmdns service ...` for the Windows service
//! ([`super::service`]). The foreground hub serves device links on
//! 127.0.0.1 and [`super::PORT`] (`--port` another), logs on stderr
//! (`RUST_LOG`, info by default), and ends on SIGINT, SIGTERM or Ctrl+C
//! without goodbyes: the records stay in the peers' caches for their TTL
//! while the hub is started again and the devices register again.

use std::net::{Ipv4Addr, TcpListener};
use std::process::ExitCode;

use tracing::{error, info};
use tracing_subscriber::EnvFilter;

use super::PORT;
use super::hub::Hub;
use super::service;
#[cfg(not(windows))]
use super::service::refuse as service_command;
#[cfg(windows)]
use super::service::windows::command as service_command;

/// What the command line asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// Serve links on this loopback port.
    Serve {
        port: u16,
    },
    /// `dmdns service ...` (the Windows service).
    Service(service::Command),
    Version,
    Help,
}

/// The usage text.
pub const USAGE: &str = "dmdns [--port <loopback TCP port>]: the PC's mDNS hub for dstack \
     devices (default port 18699); --version, --help; dmdns service install [--port <port>] | \
     uninstall | status: the Windows service";

/// A `--port` value: 1-65535.
pub fn port_of(v: &str) -> Result<u16, String> {
    v.parse()
        .ok()
        .filter(|p| *p != 0)
        .ok_or_else(|| format!("--port {v:?} is no port (1-65535)"))
}

/// The command line `args` (without the program's name) read.
pub fn parse(args: &[String]) -> Result<Mode, String> {
    if let Some(("service", rest)) = args.split_first().map(|(w, r)| (w.as_str(), r)) {
        return service::parse(rest).map(Mode::Service);
    }
    let mut port = PORT;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--version" => return Ok(Mode::Version),
            "--help" | "-h" => return Ok(Mode::Help),
            "--port" => {
                let v = it.next().ok_or("--port needs a port")?;
                port = port_of(v)?;
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(Mode::Serve { port })
}

/// `dmdns`'s main: 0 after a stop, 1 when it cannot serve, 2 for the
/// command line.
pub fn main(args: &[String]) -> ExitCode {
    let port = match parse(args) {
        Ok(Mode::Serve { port }) => port,
        Ok(Mode::Service(cmd)) => return ExitCode::from(service_command(cmd)),
        Ok(Mode::Version) => {
            println!("dmdns {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Ok(Mode::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("dmdns: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    info!(version = env!("CARGO_PKG_VERSION"), port, "dmdns starting");
    let served = bind(port).map_err(|e| e.to_string());
    let hub = match served {
        Ok(h) => h,
        Err(e) => {
            error!(error = %e, port, "dmdns: the link port not served");
            return ExitCode::from(1);
        }
    };
    if let Err(e) = wait_for_stop() {
        error!(error = %e, "dmdns: the stop signals not set up");
        return ExitCode::from(1);
    }
    info!(links = hub.links(), "dmdns stopping (no goodbyes)");
    // No drop of the hub: its drop would withdraw every record.
    std::process::exit(0)
}

/// The hub serving links on 127.0.0.1 and `port`.
pub fn bind(port: u16) -> std::io::Result<Hub> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).and_then(Hub::start)
}

/// Waits for SIGINT or SIGTERM (Ctrl+C on Windows).
fn wait_for_stop() -> std::io::Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let mut term = signal(SignalKind::terminate())?;
            let mut int = signal(SignalKind::interrupt())?;
            tokio::select! {
                _ = term.recv() => {}
                _ = int.recv() => {}
            }
        }
        #[cfg(not(unix))]
        tokio::signal::ctrl_c().await?;
        Ok(())
    })
}
