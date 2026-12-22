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
//!
//! The hub's status (dstack #612) is served on the rig-service contract
//! (`GET /api/status`) with `--api <ip:port>` (the Windows service and the
//! systemd unit serve it on [`super::API`]): the server is
//! `dstack_endpoint::contract`, which this crate cannot use (that crate
//! depends on this one), so the binary hands its starter in
//! ([`StartApi`]); the status's words are [`super::status`]'s. An API that
//! cannot be served is an ERROR line, never the hub's end: the devices'
//! mDNS matters more than its status.

use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::process::ExitCode;

use tracing::{error, info};
use tracing_subscriber::EnvFilter;

use super::PORT;
use super::hub::{Hub, Watch};
use super::service;

/// What the command line asks of a hub: its link port, where its status
/// API is served (none: no API) and the machine's rig name for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub port: u16,
    pub api: Option<SocketAddr>,
    /// `--machine`: the machine's rig name in the API's status
    /// (`/etc/mediabox/machine.json` wins where it is there).
    pub machine: Option<String>,
}

impl Options {
    /// The link port [`PORT`], the API at `api`, no machine name.
    pub fn with_api(api: Option<SocketAddr>) -> Options {
        Options {
            port: PORT,
            api,
            machine: None,
        }
    }

    /// The API the options ask for, if any.
    pub fn api(&self) -> Option<Api> {
        self.api.map(|addr| Api {
            addr,
            machine: self.machine.clone(),
        })
    }
}

/// The options a command line names; one it does not name is `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Asked {
    pub port: Option<u16>,
    /// `--api`: an address, or `Some(None)` for `off`.
    pub api: Option<Option<SocketAddr>>,
    pub machine: Option<String>,
}

impl Asked {
    /// The options named here, `base`'s for the rest.
    pub fn over(&self, base: Options) -> Options {
        Options {
            port: self.port.unwrap_or(base.port),
            api: self.api.unwrap_or(base.api),
            machine: self.machine.clone().or(base.machine),
        }
    }
}

/// What the command line asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// Serve links (and the API) as the options say.
    Serve(Options),
    /// `dmdns service ...` (the Windows service).
    Service(service::Command),
    Version,
    Help,
}

/// The usage text.
pub const USAGE: &str = "dmdns [--port <loopback TCP port>] [--api <ip:port>|off] [--machine \
     <name>]: the PC's mDNS hub for dstack devices (default port 18699; --api serves its \
     rig-service status, GET /api/status, none by default here; --machine names the machine \
     in it); --version, --help; dmdns service install [--port <port>] [--api <ip:port>|off] \
     [--machine <name>] | uninstall | status: the Windows service (its API on 0.0.0.0:8712 \
     unless --api says otherwise; an update keeps the installed options it does not name)";

/// A `--port` value: 1-65535.
pub fn port_of(v: &str) -> Result<u16, String> {
    v.parse()
        .ok()
        .filter(|p| *p != 0)
        .ok_or_else(|| format!("--port {v:?} is no port (1-65535)"))
}

/// An `--api` value: `<ip:port>`, or `off` for none.
pub fn api_of(v: &str) -> Result<Option<SocketAddr>, String> {
    if v == "off" {
        return Ok(None);
    }
    v.parse()
        .map(Some)
        .map_err(|_| format!("--api is <ip:port> or off, not {v:?}"))
}

/// The hub's options in `args` ([`asked`]), the API at `api` unless
/// `--api` names it.
pub fn options(args: &[String], api: Option<SocketAddr>) -> Result<Options, String> {
    Ok(asked(args)?.over(Options::with_api(api)))
}

/// The options `args` name (`--port`, `--api`, `--machine`, each at most
/// once).
pub fn asked(args: &[String]) -> Result<Asked, String> {
    let mut o = Asked::default();
    let mut seen: Vec<&str> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let flag = a.as_str();
        if !matches!(flag, "--port" | "--api" | "--machine") {
            return Err(format!("unknown argument {flag:?}"));
        }
        if seen.contains(&flag) {
            return Err(format!("{flag} given twice"));
        }
        seen.push(flag);
        let v = it.next().ok_or_else(|| format!("{flag} needs a value"))?;
        match flag {
            "--port" => o.port = Some(port_of(v)?),
            "--api" => o.api = Some(api_of(v)?),
            _ => {
                let name = v.trim();
                if name.is_empty() {
                    return Err("--machine needs a name".to_string());
                }
                o.machine = Some(name.to_string());
            }
        }
    }
    Ok(o)
}

/// The command line `args` (without the program's name) read.
pub fn parse(args: &[String]) -> Result<Mode, String> {
    if let Some(("service", rest)) = args.split_first().map(|(w, r)| (w.as_str(), r)) {
        return service::parse(rest).map(Mode::Service);
    }
    for a in args {
        match a.as_str() {
            "--version" => return Ok(Mode::Version),
            "--help" | "-h" => return Ok(Mode::Help),
            _ => {}
        }
    }
    options(args, None).map(Mode::Serve)
}

/// Where the status API is served and the machine's name for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Api {
    pub addr: SocketAddr,
    pub machine: Option<String>,
}

/// The binary's starter of the status API (`dstack_endpoint::dmdns`):
/// serves `api` for the hub `watch` reads, from a thread of its own; the
/// address bound, or why not.
pub type StartApi = fn(&Api, Watch) -> Result<SocketAddr, String>;

/// The API `o` asks for, started for `hub` by `start`: logged either way,
/// never fatal (the hub serves its devices without its status). The
/// address served, if any.
pub fn start_api(o: &Options, start: StartApi, hub: &Hub) -> Option<SocketAddr> {
    let Some(api) = o.api() else {
        info!("dmdns: no status API (no --api)");
        return None;
    };
    match start(&api, hub.watch()) {
        Ok(at) => {
            info!(%at, "dmdns: the rig-service status served (GET /api/status)");
            Some(at)
        }
        Err(e) => {
            error!(
                error = %e,
                "dmdns: the status API NOT served (the hub serves its devices without it)"
            );
            None
        }
    }
}

/// `dmdns`'s main (`api` serves the status API): 0 after a stop, 1 when
/// it cannot serve, 2 for the command line.
pub fn main(args: &[String], api: StartApi) -> ExitCode {
    let o = match parse(args) {
        Ok(Mode::Serve(o)) => o,
        Ok(Mode::Service(cmd)) => return ExitCode::from(service_command(cmd, api)),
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
    let port = o.port;
    info!(version = env!("CARGO_PKG_VERSION"), port, "dmdns starting");
    let served = bind(port).map_err(|e| e.to_string());
    let hub = match served {
        Ok(h) => h,
        Err(e) => {
            error!(error = %e, port, "dmdns: the link port not served");
            return ExitCode::from(1);
        }
    };
    let _api = start_api(&o, api, &hub);
    if let Err(e) = wait_for_stop() {
        error!(error = %e, "dmdns: the stop signals not set up");
        return ExitCode::from(1);
    }
    info!(links = hub.links(), "dmdns stopping (no goodbyes)");
    // No drop of the hub: its drop would withdraw every record.
    std::process::exit(0)
}

/// `dmdns service ...`: the Windows service's glue, refused elsewhere.
#[cfg(windows)]
fn service_command(cmd: service::Command, api: StartApi) -> u8 {
    service::windows::command(cmd, api)
}

#[cfg(not(windows))]
fn service_command(cmd: service::Command, _api: StartApi) -> u8 {
    service::refuse(cmd)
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
