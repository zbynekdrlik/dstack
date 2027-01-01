// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The device daemon (iemmixer #72 phase A, plan Task 5): its command line,
//! the address it serves on, and the loop that serves the device.
//!
//! - [`parse_args`]: `--config <path>` and one of `--iface <name>` or `--ip
//!   <IPv4>`; `--version` ([`Build::line`]: the binary's name, its version and the
//!   build's commit, CI's `GITHUB_SHA`, "local" otherwise); `clock
//!   --seconds <n>` (phase B, plan Task 2): the media clock's polls of
//!   dsync, one JSON line each ([`ClockLines`]), serving nothing. (An
//!   application's box health is its own, built on [`crate::health`].)
//! - [`pick_interface`]: the interface and its one IPv4 address the device
//!   serves on, from the box's interface list: ARC, CMC and the info
//!   server bind the address, the mDNS records point at it and are sent on
//!   its interface only. A place not there yet (an interface still
//!   getting its address at boot or logon) is met as the start's
//!   [`PlaceWait`] says (dstack #225, #230): looked up again every second
//!   with no time limit ([`wait_for_interface`]: dstack-dev, the embedded
//!   devices), until the app's stop (dlink's `Link::start_until`), or
//!   refused at once (dlink's `Link::start`). [`wait_for_route`] waits for
//!   the default route's address the same way (dsend, dlisten).
//! - [`net_info`]: what the info server's network info says about that
//!   interface, from the box's files the host reads (its MAC and speed
//!   in `/sys/class/net/<iface>/`, the routes in `/proc/net/route`).
//! - [`serve`]: announces the device's records, answers ARC (UDP 4440),
//!   CMC (UDP 8800), the info requests (UDP 8700, [`crate::info`]) and
//!   flow control (UDP 4455, [`crate::flows::server`]), beats every second,
//!   runs the TX and RX threads and our RX's manager ([`media`]), serves
//!   the control socket ([`crate::ctl`]), and announces again after every
//!   saved rename, until its stop future ends (the host's stop, or SIGTERM
//!   or SIGINT for the standalone device: `crate::host`). It then stops
//!   every RX flow at its transmitter, serving flow control until the stops
//!   are done (a flow from our own TX is stopped at our own server), and
//!   ends the threads; the host shuts the mDNS daemon down, which sends the
//!   goodbyes.
//!
//! The device sends no PTP. Logs name counts, ports, flow slots and
//! channel numbers, never a name or an address: the device and channel
//! names are the ops repository's (P6).

#[cfg(any(target_os = "linux", windows))]
pub mod cli;
pub mod media;
mod place;
pub use place::{
    PLACE_LOG_EVERY, PLACE_RETRY, PlaceWait, wait_for_interface, wait_for_interface_as,
    wait_for_route, wait_for_route_as,
};
pub(crate) use place::{resolve_place, route_answer};

use std::future::Future;
use std::io;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::AtomicU16;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::net::UdpSocket;
use tokio::sync::Notify;
use tokio::time::MissedTickBehavior;
use tracing::{info, warn};

use crate::announce::{AnnounceError, Announcer, Registry, records};
use crate::arc::client::{ReadError, Udp};
use crate::clock::{Event, Polled, Sample};
use crate::device::{Device, DeviceConfig};
use crate::flows::client::Client;
use crate::info::{Changes, Identity, InfoBuilder, Multicast, NetInfo};
use crate::subscribe::TICK;
use crate::subscribe::directory::{self, ArcDirectory, Network};
use crate::subscribe::instance::Instances;
use crate::subscribe::resolve::Own;
use crate::{arc, cmc, flows, info};
use media::{Driver, Media, THREADS_WAIT};

/// The stack's own binary's name (`dstack-dev`).
pub const NAME: &str = "dstack-dev";
/// dstack's version (`[workspace.package].version`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The commit CI built this crate from (`GITHUB_SHA`), "local" outside CI.
/// An application names its own build in its [`Build`]: a cached git
/// dependency may not be rebuilt when `GITHUB_SHA` changes.
pub const BUILD: &str = build_sha(option_env!("GITHUB_SHA"));

/// `GITHUB_SHA` as read at build time, "local" without it. An application
/// passes `build_sha(option_env!("GITHUB_SHA"))` from its own binary.
pub const fn build_sha(github_sha: Option<&'static str>) -> &'static str {
    match github_sha {
        Some(sha) => sha,
        None => "local",
    }
}

/// Who the device binary is: what `--version` prints. Given by the binary
/// that calls [`cli::main`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Build {
    /// The binary's name, also the prefix of its error lines.
    pub name: &'static str,
    /// The application's version.
    pub version: &'static str,
    /// The commit it was built from.
    pub sha: &'static str,
}

impl Build {
    /// dstack's own binary.
    pub const OWN: Build = Build {
        name: NAME,
        version: VERSION,
        sha: BUILD,
    };

    /// What `--version` prints: the name, the version and the build.
    pub fn line(&self) -> String {
        format!("{} {} {}", self.name, self.version, self.sha)
    }

    /// Whether this binary's device answers dstack-dev's own control
    /// requests (`tx-end`, dstack #187:
    /// [`media::Media::allow_dev_requests`]): dstack's own binary only,
    /// never an application's ([`cli::main`] asks).
    pub fn dev_requests(&self) -> bool {
        *self == Build::OWN
    }

    /// Lets `media` answer dstack-dev's own control requests when this
    /// build is dstack's own ([`Build::dev_requests`]); `true` when it did.
    /// [`cli::main`] calls it before the device starts.
    pub fn grant_dev_requests(&self, media: &media::Media) -> bool {
        let granted = self.dev_requests();
        if granted {
            media.allow_dev_requests();
        }
        granted
    }
}

/// [`USAGE`] for the binary called `name`.
pub fn usage(name: &str) -> String {
    USAGE.replace(NAME, name)
}

/// The `--help` text, naming [`NAME`]; [`usage`] names another binary.
pub const USAGE: &str = "\
usage: dstack-dev --config <path> (--iface <name> | --ip <IPv4 address>)
                     [--control <socket path>] [--clock linked|dsync|system]
       dstack-dev ctl [--socket <path>] <request>
       dstack-dev clock --seconds <n>
       dstack-dev --version

Our own Dante device (Gen 3, #72): ARC on UDP 4440, CMC on UDP 8800, the
info requests on UDP 8700 and flow control on UDP 4455 at the interface's
IPv4 address (info replies to 224.0.0.231:8702, a heartbeat every second to
224.0.0.233:8708), its mDNS records on that interface only, renames and RX
subscriptions saved to the config's state file. It sends the TX flows
receivers ask for and asks transmitters for its subscribed RX channels, on
PTP time it follows itself (dsync's in-process follower on the interface,
the default, --clock linked), else from the dsync service (127.0.0.1:31900);
it never sends PTP. --clock dsync takes the service's time only. Its
control socket (default /run/dstack/control.sock) takes one request
line a connection. SIGTERM or SIGINT stops every RX flow at its
transmitter, ends the media threads and withdraws the records (mDNS
goodbyes), then it exits 0. --clock system (TEST ONLY) takes PTP time from
this machine's own clock instead of dsync, ready at once: for a box with
no PTP network; its flows play in sync with no other device.

ctl: sends one request to the control socket and prints the answer line:
  status                    the device's numbers, one JSON line
  source <tx> silence|counter|sine <hz> <dbfs>|echo <rx> <samples>|engine
                            what TX channel tx (from 1) sends (engine: the
                            engine's ring, on a channel the engine feeds)
  check <rx> off|counter|sine <hz>
                            which checker reads RX channel rx (from 1)
  tx-end <flow>             dstack's own dev binary only, never an
                            application's (a controller's E2E): ends our
                            live TX flow <flow> (the status's tx flow, from
                            1) as if its receiver had gone quiet; the
                            receiver stops receiving, then asks again and
                            receives by itself, on a new flow (often under
                            another number)
Exit 0 for ok or the status, 1 for an error answer or no socket.

clock: polls dsync's time server on the box (127.0.0.1:31900) n times,
a second apart, as the device's media clock does, and prints one JSON line
a poll, numbers only: t_s (seconds from the first poll), ready (1 once the
clock has a k), k_ns (this poll's k, null when the poll gave none), dk_ns
(its change since the line before), off_ns (this poll's k less the
anchored one), re_anchors (so far), re_anchor_ns (this poll's re-anchor,
else null), holdover (1 when this poll kept k without a usable reading),
sample (0 usable, 1 dsync not locked, 2 no date offset, 3 a date step
within 2 s, 4 a date slew, 5 no reply), locked, mode and freq_ppb
(dsync's, null without a reply). It serves nothing and never opens
UDP 319 or 320.";

/// Where the device serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// The interface's one IPv4 address.
    Iface(String),
    /// This address, which one of the box's interfaces must hold.
    Ip(Ipv4Addr),
}

/// A run's options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub config: PathBuf,
    pub place: Place,
    /// The control socket ([`crate::ctl::SOCKET`] unless `--control`).
    pub control: PathBuf,
}

/// What the command line asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// The device on the default clock (`--clock linked` or none: dsync's
    /// in-process follower, the service its fallback).
    Run(Options),
    /// `--clock dsync`: the device on the dsync service's time only.
    RunOnService(Options),
    /// TEST ONLY (`--clock system`): the device on this machine's own clock
    /// (`host::ClockSource::System`), for a box with no PTP network (CI).
    RunOnSystemClock(Options),
    /// `clock --seconds <n>`: n polls of dsync, a line each.
    Clock {
        seconds: u32,
    },
    /// `ctl [--socket <path>] <request>`: one request to the control
    /// socket, its words joined by spaces.
    Ctl {
        socket: PathBuf,
        request: String,
    },
    Version,
    Help,
}

/// The command line (without the program's name). `--version` and
/// `--help` win wherever they stand; anything else is a usage error.
/// `clock` first selects the clock's polls ([`Command::Clock`]), `ctl` a
/// control request ([`Command::Ctl`]).
pub fn parse_args(args: &[String]) -> Result<Command, String> {
    match args.split_first() {
        Some((first, rest)) if first == "clock" => return parse_clock(rest),
        Some((first, rest)) if first == "ctl" => return parse_ctl(rest),
        _ => {}
    }
    let mut config = None;
    let mut iface = None;
    let mut ip = None;
    let mut control = None;
    let mut clock = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let slot = match arg.as_str() {
            "--version" | "-V" => return Ok(Command::Version),
            "--help" | "-h" => return Ok(Command::Help),
            "--config" => &mut config,
            "--iface" => &mut iface,
            "--ip" => &mut ip,
            "--control" => &mut control,
            "--clock" => &mut clock,
            other => return Err(format!("unknown argument {other:?}")),
        };
        let Some(value) = it.next() else {
            return Err(format!("{arg} needs a value"));
        };
        if slot.replace(value.clone()).is_some() {
            return Err(format!("{arg} given twice"));
        }
    }
    let config = config.ok_or("--config is missing")?;
    let place = match (iface, ip) {
        (Some(name), None) if !name.is_empty() => Place::Iface(name),
        (Some(_), None) => return Err("--iface needs an interface name".into()),
        (None, Some(text)) => Place::Ip(unicast(&text)?),
        (None, None) => return Err("one of --iface and --ip is missing".into()),
        (Some(_), Some(_)) => return Err("--iface and --ip together: give one".into()),
    };
    let control = match control {
        Some(path) if path.is_empty() => return Err("--control needs a path".into()),
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(crate::ctl::SOCKET),
    };
    let opts = Options {
        config: PathBuf::from(config),
        place,
        control,
    };
    match clock.as_deref() {
        None | Some("linked") => Ok(Command::Run(opts)),
        Some("dsync") => Ok(Command::RunOnService(opts)),
        Some("system") => Ok(Command::RunOnSystemClock(opts)),
        Some(_) => Err("--clock is linked, dsync or system".into()),
    }
}

/// `ctl`'s own arguments: `--socket <path>` first if at all, then the
/// request's words (at least one). `--help` first is the usage.
fn parse_ctl(args: &[String]) -> Result<Command, String> {
    let (socket, words) = match args {
        [first, ..] if first == "--help" || first == "-h" => return Ok(Command::Help),
        [flag, path, words @ ..] if flag == "--socket" && !path.is_empty() => {
            (PathBuf::from(path), words)
        }
        [flag, ..] if flag == "--socket" => return Err("--socket needs a path".into()),
        words => (PathBuf::from(crate::ctl::SOCKET), words),
    };
    if words.is_empty() {
        return Err("ctl: the request is missing (status, source, check, app or tx-end)".into());
    }
    Ok(Command::Ctl {
        socket,
        request: words.join(" "),
    })
}

/// `clock`'s own arguments: `--seconds <n>`, n from 1.
fn parse_clock(args: &[String]) -> Result<Command, String> {
    let mut seconds = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--version" | "-V" => return Ok(Command::Version),
            "--help" | "-h" => return Ok(Command::Help),
            "--seconds" => {
                let Some(value) = it.next() else {
                    return Err("--seconds needs a value".into());
                };
                if seconds.replace(value).is_some() {
                    return Err("--seconds given twice".into());
                }
            }
            other => return Err(format!("clock: unknown argument {other:?}")),
        }
    }
    let text = seconds.ok_or("clock: --seconds is missing")?;
    match text.parse::<u32>() {
        Ok(seconds) if seconds > 0 => Ok(Command::Clock { seconds }),
        _ => Err(format!("--seconds {text:?} is not a whole number from 1")),
    }
}

/// The lines of `iem-dante-dev clock`: one JSON object a poll, numbers
/// only ([`USAGE`] names the fields). Keeps the line before's k and the
/// re-anchors so far.
#[derive(Debug, Default, Clone)]
pub struct ClockLines {
    last_k: Option<i64>,
    re_anchors: u32,
}

impl ClockLines {
    pub fn new() -> Self {
        Self::default()
    }

    /// The line of poll `p`, `t_s` seconds after the first.
    pub fn line(&mut self, t_s: u32, p: &Polled) -> String {
        let k = match p.sample {
            Sample::Usable { k_ns } => Some(k_ns),
            _ => None,
        };
        let dk = k.zip(self.last_k).map(|(k, last)| k.wrapping_sub(last));
        let off = k.zip(p.k_ns).map(|(k, anchored)| k.wrapping_sub(anchored));
        self.last_k = k;
        let re_anchor = match p.event {
            Event::ReAnchored { delta_ns } => {
                self.re_anchors += 1;
                Some(delta_ns)
            }
            _ => None,
        };
        let r = p.reading;
        format!(
            "{{\"t_s\":{t_s},\"ready\":{},\"k_ns\":{},\"dk_ns\":{},\"off_ns\":{},\
             \"re_anchors\":{},\"re_anchor_ns\":{},\"holdover\":{},\"sample\":{},\
             \"locked\":{},\"mode\":{},\"freq_ppb\":{}}}",
            u8::from(p.k_ns.is_some()),
            json_number(k),
            json_number(dk),
            json_number(off),
            self.re_anchors,
            json_number(re_anchor),
            u8::from(p.event == Event::Holdover),
            sample_code(p.sample),
            json_number(r.map(|r| u8::from(r.locked))),
            json_number(r.map(|r| r.mode)),
            json_number(r.map(|r| r.freq_ppb)),
        )
    }
}

/// A sample's number in the clock's lines.
fn sample_code(s: Sample) -> u8 {
    match s {
        Sample::Usable { .. } => 0,
        Sample::NotLocked => 1,
        Sample::NoDateState => 2,
        Sample::StepNear => 3,
        Sample::Slewing => 4,
        Sample::NoReply => 5,
    }
}

/// A number, or `null`.
fn json_number<T: std::fmt::Display>(v: Option<T>) -> String {
    v.map_or_else(|| "null".to_string(), |v| v.to_string())
}

/// `text` as a unicast IPv4 address the Dante network can reach.
fn unicast(text: &str) -> Result<Ipv4Addr, String> {
    let ip: Ipv4Addr = text
        .parse()
        .map_err(|_| "--ip is not an IPv4 address".to_string())?;
    refuse_unreachable(ip)?;
    Ok(ip)
}

fn refuse_unreachable(ip: Ipv4Addr) -> Result<(), String> {
    if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() || ip.is_loopback() {
        return Err("the address is not one the Dante network reaches \
                    (unspecified, broadcast, multicast or loopback)"
            .into());
    }
    Ok(())
}

/// One IPv4 address of one of the box's interfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfAddr {
    pub name: String,
    pub ip: Ipv4Addr,
    pub netmask: Ipv4Addr,
}

/// The interface and address the device serves on: the named interface's
/// one IPv4 address, or the given address on the (first) interface that
/// holds it. An interface with no or several IPv4 addresses, an address no
/// interface holds, and a loopback address are refused (the errors name
/// neither).
pub fn pick_interface(place: &Place, addrs: &[IfAddr]) -> Result<IfAddr, String> {
    find_interface(place, addrs)?.ok_or_else(|| {
        match place {
            Place::Iface(_) => "no such interface, or it has no IPv4 address",
            Place::Ip(_) => "no interface of this box holds the address",
        }
        .to_string()
    })
}

/// [`pick_interface`]'s choice, `None` for a place not there (yet): an
/// interface with no IPv4 address, an address no interface holds. An
/// unreachable address is refused before it is looked for.
pub fn find_interface(place: &Place, addrs: &[IfAddr]) -> Result<Option<IfAddr>, String> {
    match place {
        Place::Iface(name) => {
            let mine: Vec<&IfAddr> = addrs.iter().filter(|a| &a.name == name).collect();
            match mine[..] {
                [one] => {
                    refuse_unreachable(one.ip)?;
                    Ok(Some(one.clone()))
                }
                [] => Ok(None),
                _ => Err(format!(
                    "the interface has {} IPv4 addresses: name one with --ip",
                    mine.len()
                )),
            }
        }
        Place::Ip(ip) => {
            refuse_unreachable(*ip)?;
            Ok(addrs.iter().find(|a| a.ip == *ip).cloned())
        }
    }
}

/// The fastest link the network info names, in Mbit/s (inferno's clamp).
const MAX_LINK_SPEED: i64 = 10_000;
/// `/proc/net/route` flags: the route is up, and goes through a gateway.
const RTF_UP: u32 = 0x0001;
const RTF_GATEWAY: u32 = 0x0002;

/// The interface's MAC from its `/sys/class/net/<iface>/address` text
/// (`aa:bb:cc:dd:ee:ff`, either case); `None` for anything else, and for
/// all zeros (an interface without a hardware address).
pub fn parse_mac(text: &str) -> Option<[u8; 6]> {
    let mut mac = [0u8; 6];
    let mut parts = text.trim().split(':');
    for byte in &mut mac {
        let part = parts.next()?;
        if part.len() != 2 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        *byte = u8::from_str_radix(part, 16).ok()?;
    }
    if parts.next().is_some() || mac == [0; 6] {
        return None;
    }
    Some(mac)
}

/// The link speed in Mbit/s from `/sys/class/net/<iface>/speed`: 0 when
/// it is unknown (the kernel's -1, no file while the link is down, or
/// anything else), at most 10 000, as inferno reports it.
pub fn link_speed(text: Option<&str>) -> u16 {
    let mbit = text.and_then(|t| t.trim().parse::<i64>().ok()).unwrap_or(0);
    u16::try_from(mbit.clamp(0, MAX_LINK_SPEED)).unwrap_or(0)
}

/// The start's warning when the Dante interface holds a default route
/// (`gateway` not 0.0.0.0; dstack #155): the PC's other traffic then rides
/// the Dante network and waits in its NIC's queue with our audio. The LAN
/// belongs on its own VLAN or NIC, which holds the only default route
/// (`docs/two-networks.md`).
pub fn gateway_warning(gateway: Ipv4Addr) -> Option<String> {
    (!gateway.is_unspecified()).then(|| {
        format!(
            "the Dante interface holds a default route (gateway {gateway}): the PC's other \
             traffic rides the Dante network; give the LAN its own VLAN or NIC \
             (docs/two-networks.md, dstack #155)"
        )
    })
}

/// The interface's default gateway from `/proc/net/route`: the first
/// default route of `ifa` (destination and mask 0, up, through a gateway)
/// whose gateway lies in the interface's subnet, as inferno takes the
/// interface's gateway; 0.0.0.0 for none (a Dante network often has none).
pub fn default_gateway(routes: &str, ifa: &IfAddr) -> Ipv4Addr {
    let subnet = |a: Ipv4Addr| a.to_bits() & ifa.netmask.to_bits();
    routes
        .lines()
        .filter_map(|line| default_route(line, &ifa.name))
        .find(|gateway| subnet(*gateway) == subnet(ifa.ip))
        .unwrap_or(Ipv4Addr::UNSPECIFIED)
}

/// The gateway of `line` when it is a default route of interface `name`
/// that is up and goes through a gateway. The kernel prints the addresses
/// as the hex of their bytes read in the host's order.
fn default_route(line: &str, name: &str) -> Option<Ipv4Addr> {
    // Iface Destination Gateway Flags RefCnt Use Metric Mask MTU Window IRTT
    let fields: Vec<&str> = line.split_whitespace().collect();
    let [iface, destination, gateway, flags, _, _, _, mask, ..] = fields[..] else {
        return None;
    };
    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
    let flags = hex(flags)?;
    // Each flag on its own: a mask joining the two bits with `|` gave
    // cargo-mutants an equivalent `^` (0x1 ^ 0x2 is 0x1 | 0x2).
    let is_default = iface == name
        && hex(destination)? == 0
        && hex(mask)? == 0
        && flags & RTF_UP != 0
        && flags & RTF_GATEWAY != 0;
    if !is_default {
        return None;
    }
    Some(Ipv4Addr::from(hex(gateway)?.to_ne_bytes()))
}

/// What the info server's network info says about `ifa`, from the text of
/// its MAC file, its speed file and the route table (the host reads
/// them; the speed and the routes may be missing). An interface without a
/// usable MAC is refused.
pub fn net_info(
    ifa: &IfAddr,
    mac: &str,
    speed: Option<&str>,
    routes: Option<&str>,
) -> Result<NetInfo, String> {
    let mac = parse_mac(mac).ok_or("the interface has no usable MAC address")?;
    Ok(NetInfo {
        mac,
        ip: ifa.ip,
        netmask: ifa.netmask,
        gateway: routes.map_or(Ipv4Addr::UNSPECIFIED, |r| default_gateway(r, ifa)),
        link_speed: link_speed(speed),
    })
}

/// The mDNS host the device's records point at: its name's `.local.` host
/// (a device name is a valid host label, [`crate::device::valid_device_name`]).
pub fn host_of(device_name: &str) -> String {
    format!("{device_name}.local.")
}

/// Whether a control answer line (`iem-dante-dev ctl`'s) says the request
/// was done: `ok` or the status, not `error: …` (nor nothing at all).
pub fn ctl_succeeded(answer: &str) -> bool {
    let answer = answer.trim_end();
    answer == "ok" || answer.starts_with('{')
}

/// Why the daemon stopped serving before it was asked to.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error("the ARC server stopped: {0}")]
    Arc(io::Error),
    #[error("the CMC server stopped: {0}")]
    Cmc(io::Error),
    #[error("the info server stopped: {0}")]
    Info(io::Error),
    #[error("the flow-control server stopped: {0}")]
    Flows(io::Error),
    #[error("the control socket stopped: {0}")]
    Control(io::Error),
    #[error("the media threads did not start: {0}")]
    Threads(io::Error),
    #[error("announcing the device: {0}")]
    Announce(#[from] AnnounceError),
}

/// Makes the device's records as they are now the announced set, the ARC
/// record naming `old_client` ([`crate::announce::with_old_client`], dstack
/// #323) and no other state; returns how many there are. The daemon itself
/// announces through [`announce_states`].
pub fn announce_device<R: Registry>(
    shared: &Mutex<Device>,
    announcer: &mut Announcer<R>,
    ip: Ipv4Addr,
    old_client: Option<crate::network_floor::Version>,
) -> Result<usize, AnnounceError> {
    announce_states(
        shared,
        announcer,
        ip,
        &crate::announce::States::new(old_client, None, None),
    )
}

/// Makes the device's records as they are now the announced set, the ARC
/// record carrying `states` ([`crate::announce::with_states`]: a local
/// client below the floor, dstack #323; an open or unknown leg filter,
/// #609; mDNS outside the PC's hub, #612; a resend link without a lease,
/// #524); returns how many there are.
pub fn announce_states<R: Registry>(
    shared: &Mutex<Device>,
    announcer: &mut Announcer<R>,
    ip: Ipv4Addr,
    states: &crate::announce::States,
) -> Result<usize, AnnounceError> {
    let recs = {
        let device = shared.lock().unwrap_or_else(PoisonError::into_inner);
        let mut recs = records(&device.state, &device.cfg, &host_of(&device.state.name), ip);
        if let Some(port) = device.status_port {
            crate::announce::with_status_port(&mut recs, port);
        }
        crate::announce::with_states(&mut recs, states);
        recs
    };
    announcer.announce(&recs)?;
    Ok(recs.len())
}

/// The states `media`'s ARC record carries now
/// ([`crate::announce::States`]): its lowest local client below the network
/// floor ([`Media::old_client`]), its last leg filter verdict
/// ([`crate::host::leg_filter::Shown::last`]), where its mDNS runs
/// ([`crate::announce::link::Shown::now`]), its resend links without a
/// lease ([`crate::resend::standing::Shown::now`]) and the receiver its audio
/// does not reach ([`crate::flows::unheard::Shown::now`]).
pub fn states_of(media: &Media) -> crate::announce::States {
    crate::announce::States::new(
        media.old_client(),
        media.leg_filter.last(),
        media.mdns_via.now(),
    )
    .with_resend(media.resend_missing.now())
    .with_unheard(media.tx.unheard.now())
}

/// The device's sockets, each bound to the served address: ARC
/// ([`arc::PORT`]), CMC ([`cmc::PORT`]), the info requests
/// ([`crate::info::REQUEST_PORT`]) and flow control
/// ([`flows::control::PORT`]).
#[derive(Debug)]
pub struct Sockets {
    pub arc: UdpSocket,
    pub cmc: UdpSocket,
    /// The info port, or `None` when another device of ours on the address
    /// holds it (this device is then a member of that one's,
    /// `info::share`).
    pub info: Option<UdpSocket>,
    pub flows: UdpSocket,
}

/// The network's channels: each channel's record asked directly, and a
/// device that publishes none read through its ARC, asked for the config's
/// `arc_rx_fpp` frames a packet.
fn network_of(cfg: &DeviceConfig) -> Network {
    Network {
        instances: Instances::new(),
        arc: ArcDirectory::new(directory::Timing::of(cfg)),
    }
}

/// The TX flows' receiver latency reader ([`flows::receivers`], dstack
/// #1): each receiver's settings (ARC 0x1100) asked from our address
/// `ip` at the ARC its record in `network`'s directory announces, every
/// request counted in `media`'s requests; it ends when the returned
/// reader is dropped.
fn receiver_reader(
    media: &Media,
    network: &Network,
    ip: Ipv4Addr,
) -> io::Result<flows::receivers::Reader> {
    let requests = Arc::clone(&media.requests);
    let reply = network.arc.timing().reply;
    let seq = AtomicU16::new(1);
    flows::receivers::spawn(
        Arc::clone(&media.tx),
        network.arc.records(),
        flows::receivers::IDLE,
        move |at, stop| {
            let mut ex =
                Udp::open(ip, at, &seq, reply, &requests, stop).map_err(|e| ReadError::Io {
                    op: arc::op::ZEROS_1100,
                    kind: e.kind(),
                })?;
            arc::control::settings(&mut ex)
        },
    )
}

/// Serves the device at `net.ip` until `stop` ends: announces its records
/// first, then answers ARC, CMC, the info requests and flow control on
/// `sockets` (every datagram counted in `media`'s requests), sends the
/// board and product info, the channel-change notifications and the
/// heartbeat with `media`'s records where `multicast` says (the info
/// server, [`info::serve_info`]), runs `media`'s TX and RX threads and its
/// manager every [`TICK`] ([`Driver`]: the channel records it resolves are
/// our own and those its direct mDNS queries read, sent to `multicast.mdns`
/// once a lookup reached them, never a browse of a whole service, dstack
/// #141; a channel with no record is read through its device's ARC,
/// [`Network`], whose record queries and reader start once a lookup
/// reached them), serves `control` (the control socket's server, the
/// host's [`crate::ctl::serve_control`]), and announces again after every
/// rename the ARC server saved and whenever the lowest local client below
/// the states its ARC record carries change (dstack #323, #609, #612,
/// [`states_of`]: a local client below the network floor, the leg
/// filter's verdict, where its mDNS runs; read every [`TICK`], announced
/// only when the record's TXT would change) and when its mDNS moved to the
/// PC's hub ([`Announcer::follow`]). A failed announcement, a server
/// that stops, or threads that do not start end it with an error (the
/// service restarts the daemon; the state file holds every saved rename and
/// subscription). Whatever ended it, every RX flow is then stopped at its
/// transmitter (within [`media::STOP_WAIT`]), our own flow-control server
/// still served meanwhile unless it is what ended (a flow from our own TX,
/// a self-loop, is stopped there and answered), and the threads are ended
/// (waited for [`THREADS_WAIT`]). The caller withdraws the records after
/// it returns.
#[allow(clippy::too_many_arguments)]
pub async fn serve<R: Registry>(
    sockets: Sockets,
    shared: Arc<Mutex<Device>>,
    announcer: &mut Announcer<R>,
    net: NetInfo,
    multicast: Multicast,
    media: Arc<Media>,
    control: impl Future<Output = io::Result<()>>,
    stop: impl Future<Output = ()>,
) -> Result<(), ServeError> {
    let ip = net.ip;
    let mdns = multicast.mdns;
    let changed = Arc::new(Notify::new());
    // The states the ARC record carries (dstack #323, #609, #612): read at
    // every tick, announced again only when the record's TXT changes.
    let mut states = states_of(&media);
    let n = announce_states(&shared, announcer, ip, &states)?;
    info!(
        records = n,
        queue_waits = announcer.waited(),
        "mDNS records announced"
    );
    let (identity, network, status_port) = {
        let device = shared.lock().unwrap_or_else(PoisonError::into_inner);
        (
            Identity::new(&device.cfg, net),
            network_of(&device.cfg),
            device.status_port,
        )
    };
    let threads = media.spawn_threads().map_err(ServeError::Threads)?;
    let _receivers = receiver_reader(&media, &network, ip).map_err(ServeError::Threads)?;
    let rx_changes = Arc::new(Changes::default());
    let requests = Arc::clone(&media.requests);
    let (mut driver, mut answers) = Driver::new(
        Arc::clone(&media),
        Client::new(media.ip),
        Arc::clone(&rx_changes),
    );
    driver.set_status_port(status_port);
    driver.watch_apart().map_err(ServeError::Threads)?;
    let arc = arc::serve(
        sockets.arc,
        Arc::clone(&shared),
        Arc::new(media.flows()),
        Arc::clone(&changed),
        Arc::clone(&rx_changes),
        Arc::clone(&requests),
        Arc::clone(&media.who),
    );
    let cmc = cmc::serve_cmc(
        sockets.cmc,
        ip,
        identity.process,
        Arc::clone(&requests),
        Arc::clone(&media.levels),
    );
    let info = info::serve_shared(
        ip,
        sockets.info,
        InfoBuilder::new(identity),
        multicast,
        // The resend links' switch saves to the device's state file (dstack
        // #524).
        Arc::new(info::Sources {
            device: Some(Arc::clone(&shared)),
            ..media.beat()
        }),
        rx_changes,
        Arc::clone(&requests),
    );
    let flows = flows::server::serve(sockets.flows, Arc::clone(&media.tx), requests);
    // Our own channels resolve from our records (built again after a
    // rename), the network's as `network_of` builds it.
    let mut resolver = (Own::default(), network);
    let mut own_stale = true;
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    tokio::pin!(arc, cmc, info, flows, control, stop);
    let ended = loop {
        tokio::select! {
            biased;
            () = &mut stop => break Ok(()),
            ended = &mut arc => break Err(ServeError::Arc(ended_error(ended))),
            ended = &mut cmc => break Err(ServeError::Cmc(ended_error(ended))),
            ended = &mut info => break Err(ServeError::Info(ended_error(ended))),
            ended = &mut flows => break Err(ServeError::Flows(ended_error(ended))),
            ended = &mut control => break Err(ServeError::Control(ended_error(ended))),
            () = changed.notified() => {
                own_stale = true;
                states = states_of(&media);
                match announce_states(&shared, announcer, ip, &states) {
                    Ok(n) => info!(
                        records = n,
                        queue_waits = announcer.waited(),
                        "mDNS records announced again after a change (a rename or the latency)"
                    ),
                    Err(e) => break Err(e.into()),
                }
            }
            Some((flow, answer)) = answers.recv() => driver.answered(flow, answer),
            _ = tick.tick() => {
                // Its mDNS moved to the PC's hub (dstack #612): the whole
                // set is registered there now.
                let moved = announcer.follow();
                let now = states_of(&media);
                if moved || now != states {
                    states = now;
                    match announce_states(&shared, announcer, ip, &states) {
                        Ok(n) => info!(
                            records = n,
                            queue_waits = announcer.waited(),
                            states = %states.describe(),
                            moved,
                            "mDNS records announced again: they moved to the PC's mDNS service, or \
                             the states the ARC record carries changed"
                        ),
                        Err(e) => break Err(e.into()),
                    }
                }
                if own_stale {
                    let device = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    resolver.0 = Own::new(&device.state, &device.cfg, ip);
                    own_stale = false;
                }
                let instances = &mut resolver.1.instances;
                if instances.asked() && !instances.tried() {
                    match instances.start_to(ip, mdns) {
                        Ok(_) => info!("direct instance queries of channel records started"),
                        Err(e) => warn!(%e, "direct instance queries not started: records and ARC only"),
                    }
                }
                let arc = &mut resolver.1.arc;
                if arc.asked() && !arc.tried() {
                    match arc.start(ip, mdns, Arc::clone(&media.requests)) {
                        Ok(_) => info!("direct queries of the ARC and flow-control records and the ARC reader started"),
                        Err(e) => warn!(%e, "ARC record queries not started: channel records only, and no source is asked for lost packets"),
                    }
                }
                driver.tick(&resolver);
            }
        }
    };
    // Whatever ended serving: our RX flows end at their transmitters, the
    // media threads end. Our own flow-control server is served until the
    // stops are done (unless it is what ended, or it ends meanwhile): a
    // flow from our own TX (a self-loop) is stopped there and answered.
    let mut flows_served = !matches!(ended, Err(ServeError::Flows(_)));
    let stopped = driver.stop();
    tokio::pin!(stopped);
    loop {
        tokio::select! {
            biased;
            () = &mut stopped => break,
            gone = &mut flows, if flows_served => {
                flows_served = false;
                warn!(
                    error = %ended_error(gone),
                    "the flow-control server stopped during the stop"
                );
            }
        }
    }
    // One still running is left to end, with a warning.
    let _ended = threads.stop(&media, THREADS_WAIT).await;
    ended
}

/// A server's end as an error: they end only with one.
fn ended_error(ended: io::Result<()>) -> io::Error {
    ended
        .err()
        .unwrap_or_else(|| io::Error::other("ended without an error"))
}

#[cfg(test)]
mod tests;
