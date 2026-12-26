// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Whether a bound daemon's socket still hears the group (dstack #703).
//!
//! dsg, 26.12.2026: while its second card's link was up, the device's
//! socket heard no datagram but its own; the address stayed, its unicast
//! went on, and the device dropped out of discovery for up to 88 minutes
//! with nothing in its log. Why Windows stopped the delivery is not known.
//!
//! Silence alone proves nothing (a quiet or an empty network), so the watch
//! asks: after [`QUIET`] with no datagram from another address it asks for
//! [`ASKED`] from the daemon's own socket (port 5353: the others answer to
//! the group), and 2 s later from a socket on a port of its own (they
//! answer it by unicast, RFC 6762 section 6.7). Others who answered directly while nobody was heard on the group, twice in a row,
//! are the proof. The socket is then opened again
//! (`mdns_sd::ServiceDaemon::reopen`: a new socket and a new join), with a
//! warning, and again after [`QUIET`], twice that, ... at most every
//! [`LONGEST`] while it lasts. The first datagram from another address ends
//! it.
//!
//! Limits: a datagram another host sends to the address itself counts as
//! heard (the tap does not tell the destination); a socket deaf again after
//! every reopen stays so, warned about and shown (`mdns_deaf_s`).

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};

use crate::announce::ARC_SERVICE;

/// How long nobody else is heard before the watch asks.
pub const QUIET: Duration = Duration::from_secs(60);
/// The longest wait between two reopens of a socket that stays deaf.
pub const LONGEST: Duration = Duration::from_secs(600);
/// The service type asked for: every Dante device has it.
pub const ASKED: &str = ARC_SERVICE;
/// The rounds in a row that prove the socket deaf.
const ROUNDS: u32 = 2;

/// The warning of a deaf socket opened again.
pub const DEAF: &str = "mdns: others answer directly but none is heard on the group: the \
                        device is out of discovery; its socket opened again";
/// The line of a socket that hears others again.
pub const HEARS: &str = "mdns: others are heard on the group again";

/// What the daemon's tap and its watch know of the others: the status reads
/// it.
#[derive(Debug)]
pub struct Hearing {
    ip: Ipv4Addr,
    origin: Instant,
    /// The last datagram from another address, ns since `origin` (0:
    /// none yet).
    other: AtomicU64,
    /// Deaf since then, ns since `origin` (0: not deaf).
    deaf: AtomicU64,
}

impl Hearing {
    pub fn new(ip: Ipv4Addr) -> Self {
        Hearing {
            ip,
            origin: Instant::now(),
            other: AtomicU64::new(0),
            deaf: AtomicU64::new(0),
        }
    }

    fn now(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    /// A datagram from `from` came on the daemon's socket.
    pub fn heard(&self, from: SocketAddr) {
        if from.ip() != self.ip {
            self.other.store(self.now().max(1), Ordering::Relaxed);
        }
    }

    /// How long the socket has been deaf, seconds; `None` while it is not.
    pub fn deaf_s(&self) -> Option<u64> {
        let since = at(&self.deaf)?;
        Some(self.now().saturating_sub(since) / 1_000_000_000)
    }

    /// Deaf since `since` (ns since the start), or not.
    fn set_deaf(&self, since: Option<u64>) {
        self.deaf
            .store(since.map_or(0, |s| s.max(1)), Ordering::Relaxed);
    }

    /// One deaf since `s` seconds ago (a test's).
    #[cfg(test)]
    pub(crate) fn deaf_for(ip: Ipv4Addr, s: u64) -> Self {
        let mut h = Hearing::new(ip);
        h.origin = Instant::now()
            .checked_sub(Duration::from_secs(s))
            .expect("the box is up that long");
        h.set_deaf(Some(0));
        h
    }
}

/// What a look asks its caller to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Do {
    Nothing,
    /// Ask from the daemon's socket.
    AskGroup,
    /// Ask from a socket of our own.
    AskEach,
    /// The socket is deaf since the given ns: open it again.
    Reopen(u64),
    /// A deaf socket hears others again, after the given ns.
    Hears(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Listening,
    AskedGroup,
    AskedEach,
}

/// The watch's state (pure: every time is ns since one origin).
#[derive(Debug)]
pub struct Watch {
    quiet: u64,
    /// The last other datagram seen by a look.
    other: Option<u64>,
    /// The step's start.
    from: u64,
    step: Step,
    /// The wait before the next asking.
    wait: u64,
    rounds: u32,
    /// Deaf since then.
    deaf: Option<u64>,
}

/// The time `v` keeps, if any (0: none).
fn at(v: &AtomicU64) -> Option<u64> {
    Some(v.load(Ordering::Relaxed)).filter(|v| *v != 0)
}

fn ns(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

impl Watch {
    /// A watch asking after `quiet` ([`QUIET`]; a test's own), from now 0.
    pub fn new(quiet: Duration) -> Self {
        Watch {
            quiet: ns(quiet),
            other: None,
            from: 0,
            step: Step::Listening,
            wait: ns(quiet),
            rounds: 0,
            deaf: None,
        }
    }

    /// How long each asking's answers are waited for: 2 s of the 60
    /// (responders spread theirs over at most 0.5 s, RFC 6762 section 6).
    fn answers(&self) -> u64 {
        self.quiet / 30
    }

    /// The answers to our own socket's question are waited for.
    fn asking_each(&self) -> bool {
        self.step == Step::AskedEach
    }

    fn go(&mut self, step: Step, now: u64) {
        self.step = step;
        self.from = now;
    }

    /// One look at `now`: `other` is when another's datagram last came on
    /// the daemon's socket, `answered` whether another answered our own
    /// socket's question.
    pub fn look(&mut self, now: u64, other: Option<u64>, answered: bool) -> Do {
        if other != self.other {
            self.other = other;
            self.go(Step::Listening, now);
            self.wait = self.quiet;
            self.rounds = 0;
            return match self.deaf.take() {
                Some(since) => Do::Hears(now.saturating_sub(since)),
                None => Do::Nothing,
            };
        }
        let past = now.saturating_sub(self.from);
        match self.step {
            Step::Listening if past >= self.wait => {
                self.go(Step::AskedGroup, now);
                Do::AskGroup
            }
            Step::AskedGroup if past >= self.answers() => {
                self.go(Step::AskedEach, now);
                Do::AskEach
            }
            Step::AskedEach if past >= self.answers() => self.judge(now, answered),
            _ => Do::Nothing,
        }
    }

    /// A round's end: nobody was heard on the group.
    fn judge(&mut self, now: u64, answered: bool) -> Do {
        if !answered {
            // Nobody there: quiet, not deaf.
            self.rounds = 0;
            self.go(Step::Listening, now);
            return Do::Nothing;
        }
        self.rounds += 1;
        if self.rounds < ROUNDS {
            self.go(Step::AskedGroup, now);
            return Do::AskGroup;
        }
        self.rounds = 0;
        self.go(Step::Listening, now);
        if self.deaf.is_some() {
            self.wait = (self.wait * 2).min(self.quiet * (LONGEST.as_secs() / QUIET.as_secs()));
        }
        let since = *self.deaf.get_or_insert(self.other.unwrap_or(0));
        Do::Reopen(since)
    }
}

/// A question for [`ASKED`] from a port of our own, and who answered it.
struct Probe {
    sock: UdpSocket,
    ip: Ipv4Addr,
    by: Option<Ipv4Addr>,
}

/// Whether `d` is a DNS response (its QR bit).
fn is_answer(d: &[u8]) -> bool {
    d.get(2).is_some_and(|b| *b >= 0x80)
}

/// The probe's message id: an answer echoes it.
const ID: u16 = 0x7703;

impl Probe {
    /// Asks the group on the interface of `ip`.
    fn ask(ip: Ipv4Addr) -> std::io::Result<Probe> {
        let sock = UdpSocket::bind((ip, 0))?;
        socket2::SockRef::from(&sock).set_multicast_if_v4(&ip)?;
        let query = crate::discover::service_query(ID, ASKED);
        sock.send_to(&query, crate::subscribe::instance::MDNS)?;
        Ok(Probe { sock, ip, by: None })
    }

    /// Reads what came: the first other host that answered.
    fn read(&mut self) {
        let mut buf = [0; 1500];
        // Bounded: never held by a flood.
        for _ in 0..64 {
            if self.by.is_some() {
                return;
            }
            let wait = Duration::from_millis(1);
            match crate::recv::recv_from_within(&self.sock, &mut buf, wait) {
                Ok(Some((n, SocketAddr::V4(from)))) => {
                    let d = &buf[..n];
                    let answer = d.starts_with(&ID.to_be_bytes()) && is_answer(d);
                    if answer && *from.ip() != self.ip {
                        self.by = Some(*from.ip());
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) => return,
                Err(e) => {
                    debug!(error = %e, "mdns: the hearing watch's answers not read");
                    return;
                }
            }
        }
    }
}

/// The watch run on a daemon: one [`Runner::look`] at each look of the
/// daemon's own thread (`dstack-mdns-bound`).
pub(super) struct Runner {
    ip: Ipv4Addr,
    watch: Watch,
    probe: Option<Probe>,
}

impl Runner {
    pub(super) fn new(ip: Ipv4Addr, quiet: Duration) -> Self {
        Runner {
            ip,
            watch: Watch::new(quiet),
            probe: None,
        }
    }

    /// One look: `ask` sends the question from the daemon's socket,
    /// `reopen` opens that socket again. True when it was opened again.
    pub(super) fn look(
        &mut self,
        hearing: &Hearing,
        ask: impl FnOnce() -> Result<(), String>,
        reopen: impl FnOnce() -> Result<mdns_sd::Reopened, String>,
    ) -> bool {
        if let Some(p) = self.probe.as_mut() {
            p.read();
        }
        let by = self.probe.as_ref().and_then(|p| p.by);
        let other = at(&hearing.other);
        let done = self.watch.look(hearing.now(), other, by.is_some());
        if !self.watch.asking_each() {
            self.probe = None;
        }
        match done {
            Do::Nothing => false,
            Do::AskGroup => {
                if let Err(e) = ask() {
                    debug!(error = %e, "mdns: the hearing watch's question not sent");
                }
                false
            }
            Do::AskEach => {
                self.probe = Probe::ask(self.ip)
                    .inspect_err(|e| debug!(error = %e, "mdns: the hearing watch's probe not sent"))
                    .ok();
                false
            }
            Do::Hears(after) => {
                hearing.set_deaf(None);
                info!(ip = %self.ip, deaf_s = after / 1_000_000_000, "{HEARS}");
                false
            }
            Do::Reopen(since) => {
                hearing.set_deaf(Some(since));
                let quiet_s = hearing.now().saturating_sub(since) / 1_000_000_000;
                let answered_by = by.unwrap_or(Ipv4Addr::UNSPECIFIED);
                match reopen() {
                    Ok(r) => {
                        warn!(
                            ip = %self.ip,
                            quiet_s,
                            %answered_by,
                            joined_interfaces = r.interfaces,
                            announced_records = r.services,
                            "{DEAF}"
                        );
                        true
                    }
                    Err(e) => {
                        warn!(
                            ip = %self.ip,
                            quiet_s,
                            %answered_by,
                            error = %e,
                            "mdns: others answer directly but none is heard on the group, \
                             and the socket was not opened again; tried again"
                        );
                        false
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
