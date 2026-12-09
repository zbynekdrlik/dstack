// SPDX-License-Identifier: MIT OR Apache-2.0

//! A far run's glue (dstack #543, split from `session.rs`): its start (the
//! address to send from, the bridge's name, the first capture, the far
//! thread), the status file while it waits, and the session's far-mode
//! wake (the address it sends from, the bridge's Dante name, dtray's
//! output pick, the status file). Windows only, run by hand; its
//! decisions are `dsend::far`'s, each tested.

use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;

use dsend::cli::{self, Options};
use dsend::far::{self, Counts, Far, FarView, Feed};

use super::{FarSink, First, Session, Sink, Started, lock, open};

/// The bridge's address of `--bridge`'s `host` and `port`, looked up until
/// found (at logon the network or its name service may not be up yet): a
/// failure is logged at once, then once a minute.
fn bridge_addr(host: &str, port: u16, mut waiting: impl FnMut()) -> SocketAddr {
    let mut tries: u32 = 0;
    // A lookup with no name service can take seconds: the status says
    // what the start waits for before the first one.
    waiting();
    loop {
        match far::resolve(host, port) {
            Ok(a) => return a,
            Err(e) => {
                if tries.is_multiple_of(RESOLVE_LOG_EVERY) {
                    tracing::warn!("dsend: {e}; trying again");
                }
                tries = tries.wrapping_add(1);
                waiting();
                std::thread::sleep(RESOLVE_RETRY);
            }
        }
    }
}

/// The far bridge's lookup is tried again after this (the waiting status
/// is written as often, under dtray's 5 s).
const RESOLVE_RETRY: std::time::Duration = std::time::Duration::from_secs(1);
/// Every how many tries a failing lookup is logged (1 min).
const RESOLVE_LOG_EVERY: u32 = 60;

/// A far run's start (dstack #543): the address to send from (waited for
/// as a Dante device waits for its place), the bridge's address (looked up
/// until found), the first capture, then the far thread. While it waits,
/// its status says so ([`write_waiting`]), so dtray shows the far sender
/// waiting, not stopped; a start that fails removes that status.
pub(super) fn start_far(
    o: &Options,
    bridge: &str,
    name: &str,
    state: &Path,
    first: &First<'_>,
) -> Result<Started, String> {
    let status = far::status_path(state);
    let started = start_far_on(o, bridge, name, state, &status, first);
    if started.is_err()
        && let Err(e) = far::remove_status(&status)
    {
        tracing::warn!(file = %status.display(), "dsend: the far status: {e}");
    }
    started
}

/// [`start_far`] with its state file `state` (the pick file beside it)
/// and its status file `status`.
fn start_far_on(
    o: &Options,
    bridge: &str,
    name: &str,
    state: &Path,
    status: &Path,
    first: &First<'_>,
) -> Result<Started, String> {
    let (host, port) = cli::bridge_parts(bridge)?;
    let waiting = |what: &str| write_waiting(name, bridge, status, what);
    let to = bridge_addr(host, port, || waiting("the bridge's name"));
    let bind = match &o.place {
        Some(p) => {
            far::refuse_place(p, to)?;
            let found = dstack::daemon::wait_for_interface_as(
                far::place_words(p),
                p,
                // A link-local address is not one to send from (#543).
                || dstack::host::interfaces().map(|a| far::sendable(a, to)),
                |d| {
                    waiting("the address to send from");
                    std::thread::sleep(d);
                },
            )?;
            IpAddr::V4(found.ip)
        }
        None => {
            let ip = dstack::daemon::wait_for_route_as(
                "the address the PC sends to the far bridge from",
                || far::route_for(to).map(|r| far::route_source(r, to)),
                |d| {
                    waiting("the route to the bridge");
                    std::thread::sleep(d);
                },
            )?;
            tracing::info!(%ip, %to, "dsend: no --ip or --iface, so the far stream goes from the address the PC sends to the bridge from");
            IpAddr::V4(ip)
        }
    };
    // A pick dtray left for an earlier run chose from that run's list.
    let pick = far::pick_path(state);
    match far::take_pick(&pick) {
        Ok(None) => {}
        Ok(Some(old)) => {
            tracing::info!(pick = %old.trim(), "dsend: dtray's output pick from an earlier run dropped");
        }
        Err(e) => {
            tracing::warn!(file = %pick.display(), "dsend: an old output pick from dtray: {e}");
        }
    }
    // A rename dtray asked of an earlier run is that run's (the user saw
    // no answer): dropped, never sent late.
    let rename_file = far::rename_path(state);
    match far::take_pick(&rename_file) {
        Ok(None) => {}
        Ok(Some(old)) => {
            tracing::info!(request = %old.trim(), "dsend: dtray's rename request from an earlier run dropped");
        }
        Err(e) => {
            tracing::warn!(file = %rename_file.display(), "dsend: an old rename request from dtray: {e}");
        }
    }
    let opened = open(first.device, first.failed, |_, _| Ok(()))?;
    tracing::info!(output = %first.output, "dsend: the output captured");
    let far = Far::start(
        bind,
        to,
        Feed {
            fifo: Arc::clone(&opened.fifo),
            in_rate: opened.in_rate,
        },
    )?;
    tracing::info!(
        name,
        bridge,
        %to,
        status = %status.display(),
        "dsend: far mode runs (no Dante device)"
    );
    let sink = Sink::Far(Box::new(FarSink {
        far,
        name: name.to_string(),
        bridge: bridge.to_string(),
        to,
        status: status.to_path_buf(),
        place: o.place.clone(),
        second: far::Second::default(),
        requested: None,
        lookup_error: None,
        route_note: None,
        unwritten: false,
        dante_name: None,
        pick,
        pick_failed: false,
        rename_file,
        rename_failed: false,
        renamer: far::Renamer::default(),
    }));
    Ok((sink, opened.capturing, opened.fifo, opened.in_rate))
}

/// A far start's status while it waits for `what` (dtray shows it, in
/// orange, instead of the last run's stopped line).
fn write_waiting(name: &str, bridge: &str, status: &Path, what: &str) {
    let text = far::status_json(&FarView {
        name,
        bridge,
        to: None,
        from: None,
        output: "-",
        in_rate: 0,
        capturing: false,
        stream: 0,
        streams: 0,
        counts: Counts::default(),
        grew: Counts::default(),
        waiting: Some(what),
        overflows: 0,
        unix_ms: far::unix_ms_now(),
        dante_name: None,
        outputs: &[],
        current: None,
        volume: None,
        rename_plan: None,
        rename: None,
    });
    if let Err(e) = far::write_status(status, &text) {
        tracing::debug!(file = %status.display(), "dsend: the far status: {e}");
    }
}

impl Session {
    /// Far mode: dtray's Output pick ([`far::take_pick`]), captured and
    /// saved as a Dante run's choice ([`Session::choose_output`]); a pick
    /// of the output captured already, or one the list refuses, changes
    /// nothing. Each is logged.
    pub(super) fn take_pick(&mut self) {
        let Sink::Far(f) = &mut self.sink else {
            return;
        };
        let words = match far::take_pick(&f.pick) {
            Ok(Some(w)) => {
                f.pick_failed = false;
                w
            }
            Ok(None) => return,
            Err(e) => {
                if !std::mem::replace(&mut f.pick_failed, true) {
                    tracing::warn!(file = %f.pick.display(), "dsend: dtray's output pick: {e}");
                }
                return;
            }
        };
        let names = lock(&self.shown).names.clone();
        match far::pick_of(&words, &names, self.current) {
            Ok(Some(n)) => {
                tracing::info!(
                    from = %self.outputs[self.current].name,
                    to = %self.outputs[n].name,
                    "dsend: dtray picked another output"
                );
                if let Err(e) = self.choose_output(n) {
                    tracing::warn!("dsend: the output {n}: {e}");
                }
            }
            Ok(None) => tracing::info!(
                output = %self.outputs[self.current].name,
                "dsend: dtray picked the output captured already"
            ),
            Err(e) => {
                tracing::warn!(pick = %words.trim(), "dsend: dtray's output pick refused: {e}")
            }
        }
    }

    /// Far mode: dtray's rename requests (`plan <id> <name>`,
    /// `rename <id> <name> [reroute]` in [`far::rename_path`], dstack #543),
    /// taken by [`far::Renamer::take`]; each outcome logged. A request that
    /// will be sent forgets the bridge's last answers first.
    pub(super) fn take_rename(&mut self) {
        let Sink::Far(f) = &mut self.sink else {
            return;
        };
        let words = match far::take_pick(&f.rename_file) {
            Ok(Some(w)) => {
                f.rename_failed = false;
                w
            }
            Ok(None) => return,
            Err(e) => {
                if !std::mem::replace(&mut f.rename_failed, true) {
                    tracing::warn!(file = %f.rename_file.display(), "dsend: dtray's rename request: {e}");
                }
                return;
            }
        };
        let replaced = match f.renamer.take(&words, dstack::clock::app_monotonic_ns()) {
            far::Took::NoRequest(e) => {
                tracing::warn!("dsend: dtray's rename request refused: {e}");
                None
            }
            far::Took::Refused { req, why, replaced } => {
                tracing::warn!(request = ?req, "dsend: dtray's rename request refused here (not sent): {why}");
                replaced
            }
            far::Took::Asked { req, replaced } => {
                f.far.forget_rename();
                tracing::info!(request = ?req, bridge = %f.to, "dsend: dtray asks the far bridge a rename step");
                replaced
            }
        };
        if let Some(old) = replaced {
            tracing::warn!(request = ?old, "dsend: a rename step still without an answer is given up for a newer request");
        }
    }

    /// Far mode: the rename step in flight ([`far::Renamer::follow`]): sent
    /// again at each wake until its answer comes, given up after 20 s (an
    /// older bridge never answers). Each step is logged.
    pub(super) fn follow_rename(&mut self) {
        let Sink::Far(f) = &mut self.sink else {
            return;
        };
        let (plan, renamed) = (f.far.plan_result(), f.far.rename_result());
        match f.renamer.follow(
            dstack::clock::app_monotonic_ns(),
            plan.as_ref(),
            renamed.as_ref(),
        ) {
            far::Follow::Nothing => {}
            far::Follow::Send { req, first } => {
                if first {
                    tracing::info!(request = ?req, "dsend: the rename step sent to the far bridge");
                } else {
                    tracing::debug!(request = ?req, "dsend: the rename step sent again");
                }
                let sent = match req {
                    far::Request::Plan { id, name } => f.far.plan(id, name),
                    far::Request::Rename { id, name, reroute } => f.far.rename(id, name, reroute),
                };
                if let Err(e) = sent {
                    tracing::warn!("dsend: the rename step: {e}");
                }
            }
            far::Follow::Planned(p) => {
                tracing::info!(id = p.id, ok = p.ok, name = %p.name, receivers = ?p.receivers, reason = p.reason.as_deref().unwrap_or("-"), "dsend: the far bridge answered the rename plan");
            }
            far::Follow::Renamed(r) if r.ok => {
                tracing::info!(id = r.id, name = %r.name, rerouted = ?r.rerouted, reason = r.reason.as_deref().unwrap_or("-"), "dsend: the far bridge renamed this sender's Dante device");
            }
            far::Follow::Renamed(r) => {
                tracing::warn!(id = r.id, name = %r.name, reason = r.reason.as_deref().unwrap_or("-"), "dsend: the far bridge refused the rename");
            }
            far::Follow::Passing { req, reason } => {
                tracing::info!(request = ?req, "dsend: the far bridge refused the rename step for now ({reason}): asked again");
            }
            far::Follow::GaveUp { req, sends } => {
                tracing::warn!(request = ?req, sends, "dsend: the rename step given up: {}", dstack_far::rename::NO_ANSWER);
            }
        }
    }

    /// Far mode: the bridge's Dante name for this sender, logged when it
    /// first comes and when it changes (a rename in Dante Controller or
    /// dcontroller, dstack #543).
    pub(super) fn follow_dante_name(&mut self) {
        let Sink::Far(f) = &mut self.sink else {
            return;
        };
        if let Some(was) = far::name_heard(&mut f.dante_name, f.far.dante_name()) {
            tracing::info!(
                name = f.dante_name.as_deref().unwrap_or("-"),
                was = was.as_deref().unwrap_or("-"),
                bridge = %f.to,
                "dsend: the far bridge names this sender on Dante"
            );
        }
    }

    /// Far mode: once the address the stream is sent from is gone from
    /// the PC (another Wi-Fi, a new lease), the place's address (with no
    /// place, the route to the bridge's, [`far::route_for`]) is looked up
    /// again and the thread binds it ([`far::rebind_to`]: a new stream).
    /// While it is held, a route to the bridge that leaves from another
    /// address is warned once ([`far::route_moved`]), never followed. A
    /// failed lookup changes nothing and is logged once
    /// ([`far::warn_new`]).
    pub(super) fn follow_address(&mut self) {
        let Sink::Far(f) = &mut self.sink else {
            return;
        };
        let Some(from) = f.far.reading().from.map(|a| a.ip()) else {
            return;
        };
        let to_bridge = f.to;
        let route = || far::route_for(to_bridge).map(|r| far::route_source(r, to_bridge));
        let looked = dstack::host::interfaces()
            .map_err(|e| format!("the PC's addresses: {e}"))
            .and_then(|all| {
                let addrs = far::sendable(all.clone(), to_bridge);
                let ips: Vec<_> = addrs.iter().map(|a| a.ip).collect();
                let held = far::held(from, &ips);
                // A new address only once the held one is gone; while it
                // is held a moved route to the bridge is only said.
                let (found, note) = match (held, &f.place) {
                    (true, None) => (None, far::route_moved(from, route()?)),
                    (true, Some(_)) => (None, None),
                    (false, None) => (route()?, None),
                    (false, Some(p)) => (
                        dstack::daemon::find_interface(p, &addrs)?.map(|a| a.ip),
                        far::link_local_only(p, &all, &addrs),
                    ),
                };
                Ok((far::rebind_to(from, held, found), note))
            });
        let to = match looked {
            Ok((to, note)) => {
                far::warn_new(&mut f.lookup_error, None);
                if far::warn_new(&mut f.route_note, note.as_deref())
                    && let Some(n) = &note
                {
                    tracing::warn!(from = %from, bridge = %f.to, "dsend: {n}");
                }
                to
            }
            Err(e) => {
                if far::warn_new(&mut f.lookup_error, Some(&e)) {
                    tracing::warn!("dsend: the far stream's address: {e}");
                }
                None
            }
        };
        // Asked once: while the thread still tries it, it is not asked
        // (or logged) again.
        if let Some(ip) = far::request(&mut f.requested, from, to) {
            tracing::warn!(from = %from, to = %ip, "dsend: the address sent from is gone: the far stream goes from the new one (a new stream)");
            if let Err(e) = f.far.rebind(ip) {
                tracing::warn!("dsend: {e}");
            }
        }
    }

    /// Far mode: the status to `<state file>.far.json` (dstack #543).
    pub(super) fn write_far_status(&mut self) {
        let Sink::Far(f) = &self.sink else {
            return;
        };
        let reading = f.far.reading();
        let mut second = f.second;
        let grew = second.tick(reading.counts);
        let text = self.far_view(f, &reading, grew, far::status_json);
        let Sink::Far(f) = &mut self.sink else {
            return;
        };
        f.second = second;
        match far::write_status(&f.status, &text) {
            Ok(()) => f.unwritten = false,
            Err(e) => {
                if !std::mem::replace(&mut f.unwritten, true) {
                    tracing::warn!(file = %f.status.display(), "dsend: the far status: {e}");
                }
            }
        }
    }

    /// The far status of `f`'s `reading` as `show` makes it.
    pub(super) fn far_view<T>(
        &self,
        f: &FarSink,
        reading: &far::Reading,
        grew: Counts,
        show: impl FnOnce(&FarView<'_>) -> T,
    ) -> T {
        let s = lock(&self.shown);
        let output = self
            .outputs
            .get(self.current)
            .map_or("no output", |o| o.name.as_str());
        show(&FarView {
            name: &f.name,
            bridge: &f.bridge,
            to: Some(f.to),
            from: reading.from,
            output,
            in_rate: s.in_rate,
            capturing: self.fresh,
            stream: reading.stream,
            streams: reading.streams,
            counts: reading.counts,
            grew,
            waiting: None,
            overflows: s.fifo.overflows(),
            unix_ms: far::unix_ms_now(),
            dante_name: f.dante_name.as_deref(),
            outputs: &s.names,
            current: Some(self.current),
            volume: s.gain.heard(),
            rename_plan: f.renamer.plan(),
            rename: f.renamer.rename(),
        })
    }
}
