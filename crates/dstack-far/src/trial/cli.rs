// SPDX-License-Identifier: MIT OR Apache-2.0

//! `dstack-far-trial`'s command line (dstack #524), pure: [`parse`] gives
//! the [`Command`] or the reason it is refused.

use std::net::{IpAddr, SocketAddr};

use super::MIN_RETRY_NS;

/// The usage text (`--help`, and after a refusal).
pub const USAGE: &str = "\
dstack-far-trial: the SNV trial of resend on request at Dante's shape
(96 kHz, 32 frames a datagram, 3000 a second, stereo 16-bit, unicast).
It is not a Dante device and touches no production flow.

usage:
  dstack-far-trial tx --to <ip:port> [--bind <ip>] [--drop-every <N>] --seconds <S>
  dstack-far-trial rx --listen <ip:port> --from <ip> --buffer-ms <D>
                      [--nack-grace-ms <G>] [--nack-retry-ms <R>] --seconds <S>
  dstack-far-trial --version | --help

tx  sends a tone to the receiver for S seconds (S x 3000 datagrams), then
    answers NACKs 1 s more. --bind: the address it sends from (default any).
    --drop-every N (N >= 2): every Nth new datagram is kept for resends but
    not sent (never the last). Prints one JSON line of totals at the end.
rx  receives on <ip:port> from <ip> only, for S seconds, with the fixed
    deadline D ms (the receive buffer). The first ask of a missing datagram
    comes G ms after its gap (default D/10), the asks repeat every R ms
    (default D/4; at least 0.1 ms). D, G and R are at most 1000 ms (the
    sender keeps a second for resends), G under D. Prints one JSON line a
    second (the counts grown in it and the request-to-reply times, ns: a
    datagram's first ask to its resend's arrival) and a totals line at the
    end. --seconds should cover tx's S + 1 s + D.
Exit 0 on a finished run, 1 on a failure, 2 on a usage error.";

/// The sender's options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tx {
    pub to: SocketAddr,
    pub bind: Option<IpAddr>,
    /// 0: no drop.
    pub drop_every: u64,
    pub seconds: u64,
}

/// The receiver's options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rx {
    pub listen: SocketAddr,
    pub from: IpAddr,
    pub buffer_ns: u64,
    pub grace_ns: Option<u64>,
    pub retry_ns: Option<u64>,
    pub seconds: u64,
}

/// What the command line asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Tx(Tx),
    Rx(Rx),
    Help,
    Version,
}

/// The longest run, s (a day).
pub const MAX_SECONDS: u64 = 86_400;
/// The longest deadline or wait, ms: the sender keeps a second of
/// datagrams for resends and answers a second past its last one.
pub const MAX_MS: f64 = 1_000.0;
const _: () = assert!(MAX_MS as u64 * 1_000_000 <= crate::send::HISTORY_NS);

fn value<'a>(args: &mut impl Iterator<Item = &'a str>, flag: &str) -> Result<&'a str, String> {
    args.next().ok_or_else(|| format!("{flag} needs a value"))
}

fn number<T: std::str::FromStr>(v: &str, flag: &str) -> Result<T, String> {
    v.parse().map_err(|_| format!("{flag}: not a number: {v}"))
}

/// A duration in ms (fractions allowed) as ns: over 0, at most [`MAX_MS`].
pub fn ms_to_ns(v: &str, flag: &str) -> Result<u64, String> {
    let ms: f64 = number(v, flag)?;
    if !(ms > 0.0 && ms <= MAX_MS) {
        return Err(format!("{flag}: {v} is not in (0, {MAX_MS}] ms"));
    }
    Ok((ms * 1e6).round() as u64)
}

fn seconds_of(v: &str) -> Result<u64, String> {
    let s: u64 = number(v, "--seconds")?;
    if !(1..=MAX_SECONDS).contains(&s) {
        return Err(format!("--seconds: {v} is not in 1..={MAX_SECONDS}"));
    }
    Ok(s)
}

fn tx<'a>(mut args: impl Iterator<Item = &'a str>) -> Result<Tx, String> {
    let (mut to, mut bind, mut drop_every, mut seconds) = (None, None, 0, None);
    while let Some(flag) = args.next() {
        let v = value(&mut args, flag)?;
        match flag {
            "--to" => to = Some(number(v, flag)?),
            "--bind" => bind = Some(number(v, flag)?),
            "--drop-every" => {
                drop_every = number(v, flag)?;
                if drop_every < 2 {
                    return Err(format!("--drop-every: {v} is under 2"));
                }
            }
            "--seconds" => seconds = Some(seconds_of(v)?),
            _ => return Err(format!("tx: unknown option {flag}")),
        }
    }
    Ok(Tx {
        to: to.ok_or("tx needs --to")?,
        bind,
        drop_every,
        seconds: seconds.ok_or("tx needs --seconds")?,
    })
}

fn rx<'a>(mut args: impl Iterator<Item = &'a str>) -> Result<Rx, String> {
    let (mut listen, mut from, mut buffer, mut seconds) = (None, None, None, None);
    let (mut grace_ns, mut retry_ns) = (None, None);
    while let Some(flag) = args.next() {
        let v = value(&mut args, flag)?;
        match flag {
            "--listen" => listen = Some(number(v, flag)?),
            "--from" => from = Some(number(v, flag)?),
            "--buffer-ms" => buffer = Some(ms_to_ns(v, flag)?),
            "--nack-grace-ms" => grace_ns = Some(ms_to_ns(v, flag)?),
            "--nack-retry-ms" => retry_ns = Some(ms_to_ns(v, flag)?),
            "--seconds" => seconds = Some(seconds_of(v)?),
            _ => return Err(format!("rx: unknown option {flag}")),
        }
    }
    let rx = Rx {
        listen: listen.ok_or("rx needs --listen")?,
        from: from.ok_or("rx needs --from")?,
        buffer_ns: buffer.ok_or("rx needs --buffer-ms")?,
        grace_ns,
        retry_ns,
        seconds: seconds.ok_or("rx needs --seconds")?,
    };
    if rx.grace_ns.is_some_and(|g| g >= rx.buffer_ns) {
        return Err("--nack-grace-ms must be under --buffer-ms (nothing would be asked)".into());
    }
    if rx.retry_ns.is_some_and(|r| r < MIN_RETRY_NS) {
        return Err("--nack-retry-ms must be at least 0.1".into());
    }
    Ok(rx)
}

/// The command of `args` (without the program's name).
pub fn parse<'a>(args: impl IntoIterator<Item = &'a str>) -> Result<Command, String> {
    let mut args = args.into_iter();
    match args.next() {
        Some("tx") => tx(args).map(Command::Tx),
        Some("rx") => rx(args).map(Command::Rx),
        Some("--help" | "-h") => Ok(Command::Help),
        Some("--version" | "-V") => Ok(Command::Version),
        Some(other) => Err(format!("unknown command {other}")),
        None => Err("no command".to_string()),
    }
}
