// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The status writer ([`status`]): the device's status line as one JSON
//! object, and the app's part of it ([`app_object`]).

use std::fmt::{Display, Write as _};

use super::clock::clock_part;
use super::{CheckKind, CheckStats, check_word, lock, source_word};
use crate::clock::latency_samples;
use crate::daemon::media::Media;
use crate::host::leg_load::mbit;
use crate::media::ring::Counters;
use crate::media::rx::RxCounts;
use crate::media::source::Source;
use crate::media::tx::{LaneCounts, MAX_FLOWS};
use crate::network_floor::{Kind, NETWORK_FLOOR};
use crate::subscribe::{LossAsks, SubStatus};

/// A JSON line built in place: keys are ours, values numbers, `null` or
/// fixed words, so nothing needs escaping; the one free text (the device's
/// name, [`Json::text`]) is escaped.
pub(super) struct Json {
    out: String,
    /// Nothing written in the open object or array yet.
    fresh: bool,
}

impl Json {
    fn new() -> Self {
        Json {
            out: String::with_capacity(4096),
            fresh: true,
        }
    }

    fn comma(&mut self) {
        if !self.fresh {
            self.out.push(',');
        }
        self.fresh = false;
    }

    fn key(&mut self, key: &str) {
        self.comma();
        let _ = write!(self.out, "\"{key}\":");
    }

    /// Opens an object or array, as `key`'s value or as an array item.
    pub(super) fn open(&mut self, key: Option<&str>, bracket: char) {
        match key {
            Some(k) => self.key(k),
            None => self.comma(),
        }
        self.out.push(bracket);
        self.fresh = true;
    }

    pub(super) fn close(&mut self, bracket: char) {
        self.out.push(bracket);
        self.fresh = false;
    }

    pub(super) fn num(&mut self, key: &str, v: impl Display) {
        self.key(key);
        let _ = write!(self.out, "{v}");
    }

    /// An array item.
    fn item(&mut self, v: impl Display) {
        self.comma();
        let _ = write!(self.out, "{v}");
    }

    /// An array item, `null` for `None`.
    fn opt_item(&mut self, v: Option<impl Display>) {
        match v {
            Some(v) => self.item(v),
            None => {
                self.comma();
                self.out.push_str("null");
            }
        }
    }

    pub(super) fn flag(&mut self, key: &str, v: bool) {
        self.num(key, u8::from(v));
    }

    pub(super) fn word(&mut self, key: &str, w: &'static str) {
        self.key(key);
        let _ = write!(self.out, "\"{w}\"");
    }

    /// A string value, escaped as JSON (a name comes from a controller's
    /// rename or the config).
    fn text(&mut self, key: &str, v: &str) {
        self.key(key);
        self.out.push_str(&serde_json::Value::from(v).to_string());
    }

    pub(super) fn opt(&mut self, key: &str, v: Option<impl Display>) {
        match v {
            Some(v) => self.num(key, v),
            None => {
                self.key(key);
                self.out.push_str("null");
            }
        }
    }
}

/// The status line: one JSON object, numbers and fixed words, besides the
/// device's own `name`, the app's part and the binaries below the network
/// floor (`network`, their names and versions); the only addresses are
/// the RX `source`s, the mDNS senders (`mdns`) and the peers below the
/// floor (`network`). Channels and flows are
/// numbered from 1 (flow `n` is slot `n − 1`); every count is cumulative
/// since the device started.
///
/// - `clock`: `ready` (0/1), `epoch` (re-anchors the media threads saw),
///   `polls`, `re_anchors`, `holdovers` (runs of polls in holdover),
///   `holdover` (the last poll was), `freq_ppb` (dsync's), `source`
///   (`dsync`, or `system`: the TEST clock, `host::ClockSource::System`).
/// - `requests`: `[{port, peer, op, n}]`, every datagram the device
///   received (ARC 4440, flow control 4455, info 8700, CMC 8800; `op` as
///   [`header_op`](super::header_op) and [`info_op`](super::info_op) read
///   it); `sent`: `[{peer, op, n}]`, our RX's flow requests (256) and stops
///   (257), and its ARC reads of transmitters' channels (4096 once a
///   directory read, 8192 and 8208 once a page); `uncounted`: past the
///   tables; `info_send_errors` and `info_send_recoveries` (dstack #340):
///   the info server's heartbeats and info packets whose send failed, and
///   the recoveries those failures asked (the multicast interface named
///   again, the info socket reopened; [`crate::info::sendwatch`]);
///   `info_port` (dstack #716): who answers the info requests: `manager`
///   (this device holds UDP 8700), `member` (another process on the
///   address does) or `none` (the port is refused and no manager is there).
/// - `tx`: each TX flow slot that has or had a flow: `flow`, `receiver`
///   (dstack #298: the receiving device's Dante name as its flow request
///   named it; absent for a multicast flow and a slot without a flow now),
///   `live` (a flow that sends), `fpp`, `channels`, `tx_channels` (dstack
///   #298: our TX channel, from 1, of each of the flow's slots in flow
///   order, `null` for an empty slot; absent without a flow), `packets`, `send_errors` (packets refused after
///   their retries: lost), `send_retries` (packets the NIC refused for a
///   moment that went out on a retry, `media::tx::send_retry`), `keepalives`,
///   `rebootstraps`, `holes` (echo samples the ring did not hold),
///   `late_bins` (packets by how late they left past due, six counts at
///   the edges of `media::tx::LATE_EDGES_NS`: under 0.25, 0.5, 1, 2 and 5
///   ms, then 5 ms or more), `late_max_us` and `send_max_us` (the largest lateness and
///   the longest single send since the device started: maxima).
/// - `tx_bytes`: every TX slot's bytes on the wire since the device started
///   (each datagram plus its Ethernet, IP and UDP headers,
///   [`crate::media::tx::TxShared::bytes_sent`]):
///   another device's traffic watch on the same PC subtracts it from the
///   NIC's own count (dstack #203, [`crate::traffic`]).
/// - `nic_other_in_mbit`, `nic_other_out_mbit` (dstack #425, from the
///   first minute's look on): the other traffic on the Dante leg's parent
///   NIC in the last minute, Mbit/s with one decimal, each way: the NIC's
///   less the leg's ([`crate::host::leg_load`]). On a leg that is the NIC
///   itself, the NIC's whole rate (nothing tells the rest apart there);
///   absent while the leg's counters cannot be read.
/// - `tx_thread` (dstack #359): the TX thread's peaks since the device
///   started, which split a `the TX schedule starts again` by cause:
///   `oversleep_max_us` (the largest return of its sleep past its target:
///   scheduled late), `pass_max_us` (its longest pass, wall time: the
///   plans, keepalives and every packet due) and `pass_max_cpu_us` (the
///   largest thread CPU time of a pass, Linux and Windows x86_64 since
///   dstack #485; absent elsewhere and in a Windows process's first
///   100 ms: a pass far longer than its CPU time was preempted). The
///   restart line carries the same three for the sleep and the pass before it (`oversleep_us`,
///   `last_pass_us`, `last_pass_cpu_us`, `-` when unmeasured).
/// - `tx_queue` (dstack #485, only on a device with a host frame sender):
///   the socket packets of its TX passes (on-PC, multicast and unresolved
///   receivers), sent by the relay thread after the NIC batch: `serving`
///   (1: a relay thread sends them; 0: the pass does), `relayed` (sent
///   from the queue), `full` (sent by the pass because the queue was full)
///   and `wait_max_us` (the longest a packet waited in the queue).
/// - `tx_pull` (dstack #363, only on a device whose app's TX the TX
///   thread fills, `media::tx::TxFill`): `blocks` filled, `rebootstraps`
///   (the fill's schedule started again: the TX thread more than W + the
///   latency behind, a clock step, a new latency) and the `skipped` blocks
///   they left out, `writes_after_send` (blocks written after some of
///   their stamps were sent: never by the fill's order) and `faults` (the
///   app's processor panicked; silent from then on).
/// - `name` (dstack #209): the device's name as it is now, the one its ARC
///   record announces (the config's, or a controller's rename since), as a
///   JSON string: a local reader can tell which device answered. The
///   traffic watch counts a neighbour's `tx_bytes` only when this is the
///   name it found the neighbour under.
/// - `rx`: each RX flow slot that has or had a flow: `flow`, `device`
///   (dstack #266: the transmitter's Dante name as the subscription that
///   asked for the flow writes it; absent for a slot without a flow now),
///   `source` (the transmitter's `address:port` its flow's last packet came
///   from; absent before a packet and after the slot's flow changed),
///   `granted`, `fpp`, `channels`, `rx_channels` (dstack #298: our RX
///   channels, from 1, the flow feeds, in flow order: each channel slot's
///   in turn; absent for a slot without a flow now), `latency` (samples), `packets`, `refused`, `stray`,
///   `out_of_order` (packets that began before the end of an earlier one),
///   `reordered` (of them, those that filled an open hole: overtaken on
///   the way, not lost; dstack #278), `gaps` and `gap_frames` (runs of
///   frames that never came: a hole no packet filled before it fell
///   behind the playout point, and their frames), `socket_drops` (Linux: the kernel's drops at the slot's
///   socket), `loss_asks` (dstack #707: how often a flow of this
///   transmitter was ended and asked for again since the device started,
///   because it kept losing packets that never reached our socket; absent
///   for a slot without a flow now) and `last_loss_ask_unix_ms` (the newest
///   one's wall time, ms; absent before the first), `late` (packets past playout + block), `late_at_read`
///   (packets with a frame the pump had already read: its channels' holes
///   and late samples), `start_holes` (dstack #234: the holes the pump read
///   before the flow's first sample, in the rings of the channels routed
///   to the slot now, summed; not in any `holes`), `wire_late`,
///   `wake_delay_us` and
///   `wake_delay_peak_us` (dstack #234, Linux only, absent on Windows where
///   the kernel stamps no receive time: packets already late by `late`'s
///   rule when the kernel received them, and the largest wake delay, the RX
///   thread's pass time less the kernel's receive time, in µs, of the
///   heartbeat's last second and since the device started),
///   `wake_delay_p50_us`, `wake_delay_p99_us` and `wake_delay_p999_us`
///   (dstack #234, Linux only: the wake delay's 50th, 99th and 99.9th
///   percentile over the minute the RX minute watch took last (the first
///   from the device's start, shorter), the upper edge of its 50 µs
///   bucket; absent before the first take and for a minute without a
///   stamped packet; the watch logs the same once a minute),
///   `write_delay_p999_us` and `write_delay_max_us` (dstack #234, Linux
///   only: the 99.9th percentile and the largest of each packet's write
///   delay, the kernel's receive time to the end of its ring writes, which
///   also catches a stall inside an RX pass, over the same minute; absent
///   as the wake percentiles are),
///   `network_latency_min_us`, `network_latency_p99_us` and
///   `network_latency_max_us` (dstack #244, Linux only, and only for a
///   second with a stamped packet: each packet's arrival, the kernel's
///   receive time on our PTP clock, less its sender's media-clock stamp
///   (its first frame: transit plus the packet's own frames and the
///   sender's lateness, an upper bound on the transit),
///   the least, the 99th percentile in 20 µs steps and the largest of the
///   heartbeat's last second, in µs; absent on Windows), `unplaced`,
///   `lateness` (the largest in the heartbeat's last second, samples; the
///   status takes nothing),
///   `lateness_peak` (the largest since the device started, samples),
///   `lateness_at_read_peak` (dstack #350: the largest at the writer's
///   read since the device started, samples: the arrival's plus the read
///   wait; on Windows, where the arrival is bracketed, the upper bound a
///   late burst just before a read shows in),
///   `lateness_min_ns` (the packets' judge, phase D: the least lateness of
///   that second in ns, the packets' arrivals on our clock less their own
///   stamps; absent
///   for a second without a placed packet), `lateness_mean_ns` (dstack
///   #342, information only: the mean of the same packets' ages in that
///   second, ns, rounded down; absent as `lateness_min_ns` is),
///   `lateness_sum_ns` and `lateness_count` (the placed packets' ages
///   summed, ns, and counted since the device started: a reader diffs two
///   reads for the mean between them; an age past 4.29 s counts as 4.29 s,
///   and the sum wraps only after 2^32 packets at that cap; since
///   dstack #350 every age above is the packet's age at its ARRIVAL: the
///   kernel's receive stamp on Linux, else bracketed by the writer's
///   reads), `read_wait_peak_us` (dstack #350: the largest wait of a
///   placed packet from its arrival to the writer's read since the device
///   started, µs: an app's pull period, the pump's block or the RX
///   thread's wake), `read_wait_mean_ns` (those waits' mean in the
///   heartbeat's last second, ns, rounded down; absent as
///   `lateness_min_ns` is), `read_wait_sum_ns` and `read_wait_count` (the
///   waits summed, ns, and counted since the device started, for a
///   reader's own mean),
///   `keepalives`,
///   `keepalive_errors`, `recv_errors`, `multicast` (a transmitter's
///   multicast flow the slot joined: no request, no keepalive), `joins` and
///   `join_errors` (its multicast groups joined, and the joins that
///   failed); `rx_poll_errors`.
/// - `rx_ring` (dstack #464), only while a kernel RX ring of dasio's
///   filter is open (Windows): `if_index`, `slots`, `steal`, `detached`
///   (the filter detached it: the flows read their sockets again),
///   `matches` (pairs in the filter's table), `packets` (read from it),
///   `unrouted` (of no flow's destination, dropped), `bad_slots`, `lost` (a
///   lap), `full_reads` (drains that found every slot unread), `copies`
///   (a packet's second copy dropped: copy mode's socket datagrams, and the
///   other source's copies at a slot's switch). A slot read from the ring shows
///   the receive-stamp keys above too.
/// - `channels`: each RX channel subscribed or whose ring counted anything
///   (written, or read by the echo or a check): `rx`, `status`
///   (ARC 0x3000's code, 0 without a subscription), its ring's `written`,
///   `holes`, `late`, `duplicate`, `early`, `start_holes` (samples; a
///   hole read before the flow's first sample, after the device's start or
///   the channel's move to another flow, is a start hole, not a hole:
///   dstack #234).
/// - `sources`: each TX channel that is not silent: `tx`, `source`
///   (`counter`, `sine` with `hz` and `dbfs`, `echo` with `rx` and
///   `offset`).
/// - `checks`: each check: `rx`, `check` (`counter` or `sine` with `hz`),
///   `skipped`, and once its channel played: the counter's `checked`,
///   `blind`, `mismatch`, `mismatch_frames`, `dropout`, `dropout_frames`,
///   `slips`, `last_slip`, `lag` (null before a lock), `no_return`; the
///   sine's `checked`, `blind`, `discontinuities`, `discontinuity_frames`;
///   else `waiting` 1.
/// - `engine` (phase C), only once an engine is attached
///   ([`Media::attach_engine`]): its pump's `media` (1 on the media clock, 0
///   pacing itself), `offset` (D) and `playout` (P) in samples, `blocks`,
///   `late`, `missed` (blocks skipped by re-bootstraps), `overruns` (blocks
///   longer than one period), `rebootstraps`, `max_process_us`
///   ([`crate::stream::PumpView`]); dstack #281: the re-bootstraps by
///   cause, `rebootstraps_late` (more than the pump's `rx_margin` behind), `rebootstraps_clock_back`
///   (the clock went back), `rebootstraps_reanchor` (a re-anchor off the
///   block grid), `rebootstraps_retime` (a new device latency), adding up
///   to `rebootstraps`; `play_at_rejected` (dstack #295: torn pair reads
///   of the media and the app's clock the blocks' play-time filter
///   rejected, [`crate::stream::app_offset`]); `play_at_steps` (dstack
///   #305: blocks whose play time moved over 1 ms off their media time
///   since the block before) and `play_at_max_dev_us` (the largest such
///   deviation since the start, [`crate::stream::play_at`]);
///   `writes_after_send` (dstack #346: blocks with an output the TX thread
///   had already sent as silence, most often a block that ended past the TX's
///   slack; on a device with both directions also one woken later than W,
///   dstack #688); how late the pump woke ([`crate::stream::wake`]):
///   `wake_behind_max_us` (since the start), `wake_behind_minute_max_us`
///   (the last whole minute, absent before the first); the lost time split
///   by cause since the start ([`crate::stream::split`], dstack #354):
///   `oversleep_max_us` (the largest return of a sleep past its target),
///   `drain_max_us` and `drain_max_datagrams` (the longest socket drain
///   before a block, the most datagrams one drain read), `max_process_cpu_us`
///   (the largest block's thread CPU time; absent where unmeasured, off
///   Linux and Windows x86_64), `pass_max_us` and `pass_max_cpu_us` (the
///   longest pass from its clock read to its sleep's ask and the largest
///   pass's thread CPU time, the latter absent where unmeasured; dstack
///   #408); `wake_behind_buckets`
///   (8 counts: under 0.5, 1, 2, 5, 10, 20, 50 ms, and 50 ms or more),
///   `late_wakes` (wakes one block or more behind), `late_wakes_recent`
///   (the last 32 of them, oldest first: `unix_ms` UTC, `behind_us`,
///   `rebootstrap` 0/1, `oversleep_us`: how late the pump's sleep before
///   that wake returned, absent where unmeasured, dstack #370);
///   `threads`: each media thread that took its priority, `thread` (`pump`, `tx`, `tx_relay`, `rx`), `scheduling`
///   (`mmcss_high`, `mmcss_joined_priority_refused`, `highest`,
///   `sched_fifo`, `realtime` (Windows), `normal`, `refused`) and
///   `mmcss_task` (MMCSS's task index, null outside MMCSS) and `priority`
///   (dstack #461: the thread's priority as Windows read it back after the
///   join, `GetThreadPriority`: its level within the process's class, or
///   its MMCSS level in MMCSS; null where not read, off Windows), `slice`
///   (dstack #302, the pump's and the TX thread's short EEVDF slice on
///   Linux: `short` read back as asked, `ignored` taken but read back
///   otherwise (before Linux 6.12), `refused`, `not_asked`: off Linux,
///   another thread, or not `SCHED_OTHER`) and `slice_ns` (its slice as
///   Linux read it back after the request, null where not read).
/// - `mdns` (dstack #289), once the process's mDNS meter on the device's
///   address closed a minute ([`crate::discover::senders`]): `per_s` (every
///   datagram to the mDNS group that minute, a second), `top` (the loudest
///   5 sources, loudest first: `source` (an IPv4 address) and `per_s`),
///   `over_cap` (every source over 50 a second averaged over the minute,
///   the same shape), `browsers` (dstack #319: every host seen lately
///   sending Dante queries from port 5353 on the 96 s refresh cycle of a
///   standing browse, by address: `source` and `period_s`, its measured
///   cycle).
/// - `network` (dstack #321), once the process's mDNS meter runs or a
///   local client stated its version ([`crate::network_floor`]): `floor`
///   (the lowest dstack version allowed on the network, `"0.6.58"`),
///   `below_floor` (every dstack binary below it seen within the hour:
///   `kind` `peer`, a device on the network the meter heard, with its Dante
///   `name`, `address` and `version`; or `client`, a local client of this
///   status endpoint, with its `name` and `version`), `clients` (every
///   local client that stated itself within the hour: `name`, `version`).
///   A WARN `a dstack device below the network floor` goes with each, once
///   an hour.
/// - `leg_filter` (dstack #609), on a two-leg PC's device once its first
///   check ran: `filtered` (the filter works: on Linux the OS refused a
///   datagram to a non-Dante port on the leg; on Windows, since v0.6.305,
///   the group `dstack Dante leg` is exactly dante-leg.ps1's, enabled, on
///   the Dante adapter, every firewall profile on), `open` (no working
///   filter: the datagram went out, or the group is missing, partial,
///   disabled, on another adapter, or a profile is off, or `dleg install`
///   was run for another address or adapter than the leg's now;
///   dcontroller alarms) or `unknown` (the check could not be made: the probe's send
///   failed otherwise, or the firewall's store or the leg dleg
///   wrote down could not be read).
/// - `mdns_via` (dstack #612), once the device started: where its mDNS
///   runs, `service` (the PC's mDNS hub, `dmdns`, linked now),
///   `service_down` (linked to the hub, whose link is down now: the
///   device's records are off the network until it is back) or `process`
///   (the app's own daemon: no hub at the start; a WARN once a minute).
/// - `mdns_deaf_s` (dstack #703), only while the device's own mDNS socket
///   hears nobody on the group though others answer it directly (it is out
///   of discovery): for how many seconds. The PC's hub says it of its own.
/// - `mdns_renamed` (dstack #680), only while a record of the device's
///   process is announced under another name, as another responder holds its
///   own: a list of `record` (its own name), `now` (the announced one) and
///   `by` (the other's address and data). No console finds the device by its
///   own name then; its next start asks for it again.
/// - `app` (dstack #104), only once the app set a hook
///   ([`Media::set_app_status`]), its thread's first call returned, and
///   while it returns a JSON object: that object, compact (the cached part:
///   the status never calls the hook), with `"stale":true` once the part is
///   over [`crate::daemon::media::app::STALE`] old. It is the app's: dtray
///   reads its `line`, `state` and `stale`; beside `name`, it is the one
///   part that may carry names.
pub fn status(media: &Media) -> String {
    let mut j = Json::new();
    j.open(None, '{');
    clock_part(&mut j, media);
    requests_part(&mut j, media);
    tx_part(&mut j, media);
    name_part(&mut j, media);
    rx_part(&mut j, media);
    sources_part(&mut j, media);
    checks_part(&mut j, media);
    engine_part(&mut j, media);
    mdns_part(&mut j, media);
    network_part(&mut j, media);
    leg_filter_part(&mut j, media);
    mdns_via_part(&mut j, media);
    app_part(&mut j, media);
    j.close('}');
    j.out
}

/// Where the device's mDNS runs (dstack #612, see [`status`]): absent
/// before the device's start; and its renamed records (dstack #680).
fn mdns_via_part(j: &mut Json, media: &Media) {
    if let Some(v) = media.mdns_via.now() {
        j.word("mdns_via", v.word());
    }
    if let Some(s) = media.mdns_deaf_s() {
        j.num("mdns_deaf_s", s);
    }
    let renamed = media.mdns_via.renamed();
    if !renamed.is_empty() {
        j.open(Some("mdns_renamed"), '[');
        for r in &renamed {
            j.open(None, '{');
            j.text("record", &r.record);
            j.text("now", &r.now);
            j.text("by", &r.by);
            j.close('}');
        }
        j.close(']');
    }
}

/// The leg filter's verdict (dstack #609, see [`status`]): absent while
/// the device does not check its leg or has not checked it yet.
fn leg_filter_part(j: &mut Json, media: &Media) {
    if let Some(v) = media.leg_filter.last() {
        j.word("leg_filter", v.word());
    }
}

/// The network floor's part (dstack #321, see [`status`]).
fn network_part(j: &mut Json, media: &Media) {
    let clients = media.clients();
    let peers = media.peers_below_floor();
    if peers.is_none() && clients.is_empty() {
        return;
    }
    let below_clients = clients
        .iter()
        .filter(|c| c.version.below_floor())
        .map(|c| (Kind::Client, c.name.as_str(), None, c.version));
    let below_peers = peers
        .iter()
        .flatten()
        .map(|b| (b.kind, b.name.as_str(), b.address, b.version));
    j.open(Some("network"), '{');
    j.text("floor", &NETWORK_FLOOR.to_string());
    j.open(Some("below_floor"), '[');
    for (kind, name, address, version) in below_peers.chain(below_clients) {
        j.open(None, '{');
        j.word("kind", kind.word());
        j.text("name", name);
        if let Some(a) = address {
            j.text("address", &a.to_string());
        }
        j.text("version", &version.to_string());
        j.close('}');
    }
    j.close(']');
    j.open(Some("clients"), '[');
    for c in &clients {
        j.open(None, '{');
        j.text("name", &c.name);
        j.text("version", &c.version.to_string());
        j.close('}');
    }
    j.close(']');
    j.close('}');
}

/// The mDNS meter's last minute (see [`status`]).
fn mdns_part(j: &mut Json, media: &Media) {
    let Some(m) = media.mdns_minute() else {
        return;
    };
    j.open(Some("mdns"), '{');
    j.num("per_s", format_args!("{:.1}", m.per_s(m.total)));
    for (key, rates) in [("top", &m.top), ("over_cap", &m.over_cap)] {
        j.open(Some(key), '[');
        for r in rates {
            j.open(None, '{');
            j.text("source", &r.source.to_string());
            j.num("per_s", format_args!("{:.1}", m.per_s(r.packets)));
            j.close('}');
        }
        j.close(']');
    }
    j.open(Some("browsers"), '[');
    for b in &m.browsers {
        j.open(None, '{');
        j.text("source", &b.source.to_string());
        j.num(
            "period_s",
            format_args!("{:.1}", b.period_ns as f64 / 1_000_000_000.0),
        );
        j.close('}');
    }
    j.close(']');
    j.close('}');
}

/// The longest app part the status carries, bytes of compact JSON: a
/// reader (dtray) refuses a whole status past its own cap, so an app's
/// part never makes its device's status unreadable.
pub const APP_MAX: usize = 4096;

/// `text` as one compact JSON object (on one line, whatever the app wrote)
/// of at most [`APP_MAX`] bytes; `None` for anything else.
pub fn app_object(text: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let compact = v.to_string();
    (v.is_object() && compact.len() <= APP_MAX).then_some(compact)
}

/// The device's name now: our RX manager's host, which follows every
/// rename ([`crate::arc::Flows::renamed`]).
fn name_part(j: &mut Json, media: &Media) {
    let name = lock(&media.manager).host().to_string();
    j.text("name", &name);
}

fn app_part(j: &mut Json, media: &Media) {
    let Some(part) = media.app_status() else {
        return;
    };
    j.key("app");
    j.out.push_str(&part);
}

fn requests_part(j: &mut Json, media: &Media) {
    let r = media.requests.counts();
    j.open(Some("requests"), '[');
    for e in &r.received {
        j.open(None, '{');
        j.num("port", e.port);
        j.num("peer", e.peer);
        j.num("op", e.op);
        j.num("n", e.n);
        j.close('}');
    }
    j.close(']');
    j.open(Some("sent"), '[');
    for e in &r.sent {
        j.open(None, '{');
        j.num("peer", e.peer);
        j.num("op", e.op);
        j.num("n", e.n);
        j.close('}');
    }
    j.close(']');
    j.num("uncounted", r.uncounted);
    j.num("info_send_errors", r.info_send_errors);
    j.num("info_send_recoveries", r.info_send_recoveries);
    j.text("info_port", r.info_port.word());
}

/// A TX flow as the status shows it.
struct TxRow {
    fpp: u16,
    /// Our TX channel (from 1) of each slot, in flow order; `None` for an
    /// empty slot.
    channels: Vec<Option<u16>>,
    expired: bool,
    /// The receiving device's Dante name, as its request named it (dstack
    /// #298); empty for a multicast flow, which has no one receiver.
    receiver: String,
}

fn tx_part(j: &mut Json, media: &Media) {
    let flows: Vec<Option<TxRow>> = {
        let c = media.tx.lock();
        (0..MAX_FLOWS)
            .map(|s| {
                c.table.flow(s).map(|f| TxRow {
                    fpp: f.fpp,
                    channels: f.channels.clone(),
                    expired: f.expired,
                    receiver: f.rx_host.clone(),
                })
            })
            .collect()
    };
    j.open(Some("tx"), '[');
    for (slot, flow) in flows.into_iter().enumerate() {
        let lane = media.tx.lane(slot);
        if flow.is_none() && lane == LaneCounts::default() {
            continue;
        }
        j.open(None, '{');
        j.num("flow", slot + 1);
        let receiver = flow.as_ref().map_or("", |f| f.receiver.as_str());
        if !receiver.is_empty() {
            j.text("receiver", receiver);
        }
        j.flag("live", flow.as_ref().is_some_and(|f| !f.expired));
        j.num("fpp", flow.as_ref().map_or(0, |f| f.fpp));
        j.num("channels", flow.as_ref().map_or(0, |f| f.channels.len()));
        if let Some(f) = &flow {
            j.open(Some("tx_channels"), '[');
            for c in &f.channels {
                j.opt_item(*c);
            }
            j.close(']');
        }
        lane_fields(j, &lane);
        j.close('}');
    }
    j.close(']');
    j.num("tx_bytes", media.tx.bytes_sent());
    if let Some(r) = media.leg_load.get() {
        j.num("nic_other_in_mbit", mbit(r.in_bits));
        j.num("nic_other_out_mbit", mbit(r.out_bits));
    }
    let t = media.tx.tx_thread();
    j.open(Some("tx_thread"), '{');
    j.num("oversleep_max_us", t.oversleep_max_us);
    j.num("pass_max_us", t.pass_max_us);
    if let Some(us) = t.pass_max_cpu_us {
        j.num("pass_max_cpu_us", us);
    }
    j.close('}');
    if let Some(q) = media.tx.tx_queue() {
        j.open(Some("tx_queue"), '{');
        j.num("serving", u64::from(q.serving));
        j.num("relayed", q.relayed);
        j.num("full", q.full);
        j.num("wait_max_us", q.wait_max_ns / 1_000);
        j.close('}');
    }
    if let Some(f) = media.tx.tx_fill() {
        j.open(Some("tx_pull"), '{');
        j.num("blocks", f.blocks);
        j.num("rebootstraps", f.rebootstraps);
        j.num("skipped", f.skipped);
        j.num("writes_after_send", f.writes_after_send);
        j.num("faults", f.faults);
        j.close('}');
    }
}

/// A TX lane's counts as the status shows them (µs for the times).
fn lane_fields(j: &mut Json, lane: &LaneCounts) {
    j.num("packets", lane.packets);
    j.num("send_errors", lane.send_errors);
    j.num("send_retries", lane.send_retries);
    j.num("keepalives", lane.keepalives);
    j.num("rebootstraps", lane.rebootstraps);
    j.num("holes", lane.holes);
    j.open(Some("late_bins"), '[');
    for n in lane.late_bins {
        j.item(n);
    }
    j.close(']');
    j.num("late_max_us", lane.late_max_ns / 1_000);
    j.num("send_max_us", lane.send_max_ns / 1_000);
    j.num("age_max_us", lane.age_max_ns / 1_000);
    j.num("over_latency", lane.over_latency);
    j.num("receiver_latency_us", lane.receiver_latency_ns / 1_000);
    j.num("direct", lane.direct);
}

/// An RX flow as the status shows it.
#[derive(Default)]
struct RxFlow {
    granted: bool,
    /// A transmitter's multicast flow, joined (dstack #148).
    multicast: bool,
    fpp: u16,
    channels: usize,
    /// The negotiated latency (its transmitter's or ours), samples.
    latency: u64,
    /// The playout point: the latency, at least the fpp (`RxPlan::latency`).
    playout: u32,
    /// Read this much later than the device latency.
    delay: u16,
    /// A packet counts late past this lateness (playout + block).
    late_after: u64,
    /// The transmitter's advertised latency, samples (0: none).
    advertised: u64,
    /// The playout is below it (the owner's per-device override).
    below_advertised: bool,
    /// The transmitter's Dante device name (dstack #266).
    device: String,
    /// Our RX channels (from 0) the flow feeds, in flow order: each
    /// channel slot's in turn (dstack #298).
    rx: Vec<usize>,
    /// dstack #707.
    loss_asks: Option<LossAsks>,
}

fn rx_part(j: &mut Json, media: &Media) {
    let rings = media.rx.rings();
    let (flows, statuses): (Vec<Option<RxFlow>>, Vec<Option<SubStatus>>) = {
        let m = lock(&media.manager);
        (
            (0..MAX_FLOWS)
                .map(|s| {
                    m.flow(s).map(|f| {
                        let plan = m.rx_plan(s);
                        RxFlow {
                            granted: f.handle.is_some(),
                            multicast: f.group.is_some(),
                            fpp: f.fpp,
                            channels: f.channels.len(),
                            latency: latency_samples(f.latency_ns, media.tx.cfg.sample_rate),
                            playout: plan.latency,
                            delay: plan.delay,
                            late_after: u64::from(plan.latency) + u64::from(plan.block),
                            advertised: latency_samples(f.advertised_ns, media.tx.cfg.sample_rate),
                            below_advertised: f.below_advertised,
                            device: f.device,
                            rx: f.rx.concat(),
                            loss_asks: m.loss_asks(s),
                        }
                    })
                })
                .collect(),
            (0..rings.len()).map(|rx| m.status(rx)).collect(),
        )
    };
    let drops = media.rx.socket_drops();
    j.open(Some("rx"), '[');
    for (slot, flow) in flows.into_iter().enumerate() {
        let lane = media.rx.lane(slot);
        if flow.is_none() && lane == RxCounts::default() {
            continue;
        }
        let named = flow.is_some();
        let f = flow.unwrap_or_default();
        j.open(None, '{');
        j.num("flow", slot + 1);
        if named {
            j.text("device", &crate::media::late::named(&f.device));
        }
        if let Some(source) = media.rx.source(slot) {
            j.text("source", &source.to_string());
        }
        j.flag("granted", f.granted);
        j.flag("multicast", f.multicast);
        j.num("fpp", f.fpp);
        j.num("channels", f.channels);
        if named {
            j.open(Some("rx_channels"), '[');
            for rx in &f.rx {
                j.item(rx + 1);
            }
            j.close(']');
        }
        j.num("latency", f.latency);
        j.num("playout", f.playout);
        j.num("delay", f.delay);
        j.num("late_after", f.late_after);
        j.num("advertised", f.advertised);
        j.flag("below_advertised", f.below_advertised);
        j.num("packets", lane.packets);
        j.num("refused", lane.refused);
        j.num("stray", lane.stray);
        j.num("out_of_order", lane.out_of_order);
        j.num("reordered", lane.reordered);
        j.num("gaps", lane.gaps);
        j.num("gap_frames", lane.gap_frames);
        if let Some(drops) = drops.and_then(|d| d[slot]) {
            j.num("socket_drops", drops);
        }
        if named {
            j.num("loss_asks", f.loss_asks.map_or(0, |a| a.count));
        }
        if let Some(a) = f.loss_asks {
            j.num("last_loss_ask_unix_ms", a.last_unix_ms);
        }
        j.num("late", lane.late);
        j.num("late_at_read", lane.late_at_read);
        j.num("start_holes", media.rx.flow_rings(slot).start_holes);
        if media.rx.stamped(slot) {
            j.num("wire_late", lane.wire_late);
            j.num("wake_delay_us", media.rx.last_wake_delay_us(slot));
            j.num("wake_delay_peak_us", lane.wake_delay_peak_us);
            if let Some([p50, p99, p999]) = media.rx.last_wake_minute(slot) {
                j.num("wake_delay_p50_us", p50);
                j.num("wake_delay_p99_us", p99);
                j.num("wake_delay_p999_us", p999);
            }
            if let Some([p999, max]) = media.rx.last_write_minute(slot) {
                j.num("write_delay_p999_us", p999);
                j.num("write_delay_max_us", max);
            }
            if let Some(n) = media.rx.last_network_latency(slot) {
                j.num("network_latency_min_us", n.min_us);
                j.num("network_latency_p99_us", n.p99_us);
                j.num("network_latency_max_us", n.max_us);
            }
        }
        j.num("unplaced", lane.unplaced);
        j.num("lateness", media.rx.last_lateness(slot));
        j.num("lateness_peak", lane.lateness_peak);
        j.num("lateness_at_read_peak", lane.lateness_at_read_peak);
        if let Some(ns) = media.rx.last_min_lateness_ns(slot) {
            j.num("lateness_min_ns", ns);
        }
        if let Some(ns) = media.rx.last_lateness_mean_ns(slot) {
            j.num("lateness_mean_ns", ns);
        }
        j.num("lateness_sum_ns", lane.lateness_sum_ns);
        j.num("lateness_count", lane.lateness_count);
        j.num("read_wait_peak_us", lane.read_wait_peak_us);
        if let Some(ns) = media.rx.last_read_wait_mean_ns(slot) {
            j.num("read_wait_mean_ns", ns);
        }
        j.num("read_wait_sum_ns", lane.read_wait_sum_ns);
        j.num("read_wait_count", lane.read_wait_count);
        j.num("keepalives", lane.keepalives);
        j.num("keepalive_errors", lane.keepalive_errors);
        j.num("recv_errors", lane.recv_errors);
        j.num("joins", lane.joins);
        j.num("join_errors", lane.join_errors);
        j.close('}');
    }
    j.close(']');
    j.num("rx_poll_errors", media.rx.poll_errors());
    // dstack #464: the kernel RX ring source, only while one is open.
    if let Some(k) = media.rx.kernel_ring() {
        j.open(Some("rx_ring"), '{');
        j.num("if_index", k.info.if_index);
        j.num("slots", k.info.slots);
        j.flag("steal", k.info.steal);
        j.flag("detached", k.detached);
        j.num("matches", k.matches);
        j.num("packets", k.packets);
        j.num("unrouted", k.unrouted);
        j.num("bad_slots", k.bad_slots);
        j.num("lost", k.lost);
        j.num("full_reads", k.full_reads);
        j.num("copies", k.copies);
        j.close('}');
    }
    j.open(Some("channels"), '[');
    for (rx, (ring, status)) in rings.iter().zip(statuses).enumerate() {
        let c = ring.counters();
        if status.is_none() && c == Counters::default() {
            continue;
        }
        j.open(None, '{');
        j.num("rx", rx + 1);
        j.num("status", status.map_or(0, SubStatus::code));
        j.num("written", c.written);
        j.num("holes", c.holes);
        j.num("late", c.late);
        j.num("duplicate", c.duplicate);
        j.num("early", c.early);
        j.num("start_holes", c.start_holes);
        j.close('}');
    }
    j.close(']');
}

fn sources_part(j: &mut Json, media: &Media) {
    j.open(Some("sources"), '[');
    for tx in 0..media.tx.cfg.tx.len() {
        let source = match media.tx.source(tx) {
            None | Some(Source::Silence) => continue,
            Some(s) => s,
        };
        j.open(None, '{');
        j.num("tx", tx + 1);
        j.word("source", source_word(source));
        match source {
            Source::Sine { hz, dbfs } => {
                j.num("hz", hz);
                j.num("dbfs", dbfs);
            }
            Source::Echo { rx, offset } => {
                j.num("rx", rx + 1);
                j.num("offset", offset);
            }
            Source::Silence | Source::Counter | Source::Engine => {}
        }
        j.close('}');
    }
    j.close(']');
}

fn checks_part(j: &mut Json, media: &Media) {
    let views = lock(&media.checks).views();
    j.open(Some("checks"), '[');
    for v in views {
        j.open(None, '{');
        j.num("rx", v.rx + 1);
        j.word("check", check_word(Some(v.kind)));
        if let CheckKind::Sine { hz } = v.kind {
            j.num("hz", hz);
        }
        j.num("skipped", v.skipped);
        match v.stats {
            CheckStats::Waiting => j.flag("waiting", true),
            CheckStats::Counter(s) => {
                j.num("checked", s.checked);
                j.num("blind", s.blind);
                j.num("mismatch", s.mismatch);
                j.num("mismatch_frames", s.mismatch_frames);
                j.num("dropout", s.dropout);
                j.num("dropout_frames", s.dropout_frames);
                j.num("slips", s.slips);
                j.num("last_slip", s.last_slip);
                j.opt("lag", s.lag);
                j.flag("no_return", s.no_return);
            }
            CheckStats::Sine(s) => {
                j.num("checked", s.checked);
                j.num("blind", s.blind);
                j.num("discontinuities", s.discontinuities);
                j.num("discontinuity_frames", s.discontinuity_frames);
            }
        }
        j.close('}');
    }
    j.close(']');
}

fn engine_part(j: &mut Json, media: &Media) {
    // One read of the attached engine: its view and its wakes agree.
    let Some(stats) = media.engine_stats() else {
        return;
    };
    let v = stats.view();
    j.open(Some("engine"), '{');
    j.flag("media", v.media);
    j.num("offset", v.offset);
    j.num("playout", v.playout);
    j.num("blocks", v.blocks);
    j.num("late", v.late);
    j.num("missed", v.missed);
    j.num("overruns", v.overruns);
    j.num("rebootstraps", v.rebootstraps);
    j.num("max_process_us", v.max_process_us);
    j.num("rebootstraps_late", v.rebootstraps_late);
    j.num("rebootstraps_clock_back", v.rebootstraps_clock_back);
    j.num("rebootstraps_reanchor", v.rebootstraps_reanchor);
    j.num("rebootstraps_retime", v.rebootstraps_retime);
    j.num("play_at_rejected", v.play_at_rejected);
    j.num("play_at_steps", v.play_at_steps);
    j.num("play_at_max_dev_us", v.play_at_max_dev_us);
    j.num("writes_after_send", v.writes_after_send);
    j.num("wake_behind_max_us", v.wake_behind_max_us);
    if let Some(us) = v.wake_behind_minute_max_us {
        j.num("wake_behind_minute_max_us", us);
    }
    j.num("oversleep_max_us", v.oversleep_max_us);
    j.num("drain_max_us", v.drain_max_us);
    j.num("drain_max_datagrams", v.drain_max_datagrams);
    if let Some(us) = v.max_process_cpu_us {
        j.num("max_process_cpu_us", us);
    }
    j.num("pass_max_us", v.pass_max_us);
    if let Some(us) = v.pass_max_cpu_us {
        j.num("pass_max_cpu_us", us);
    }
    wakes_part(j, stats.wakes());
    threads_part(j, &media.tx.scheduling().threads());
    j.close('}');
}

/// The pump's wake lateness (dstack #281): the buckets, the late wakes'
/// count and the last of them.
fn wakes_part(j: &mut Json, wakes: &crate::stream::wake::WakeLateness) {
    j.open(Some("wake_behind_buckets"), '[');
    for n in wakes.buckets() {
        j.item(n);
    }
    j.close(']');
    j.num("late_wakes", wakes.late_wakes());
    j.open(Some("late_wakes_recent"), '[');
    for w in wakes.recent() {
        j.open(None, '{');
        j.num("unix_ms", w.unix_ms);
        j.num("behind_us", w.behind_us);
        j.flag("rebootstrap", w.rebootstrap);
        if let Some(us) = w.oversleep_us {
            j.num("oversleep_us", us);
        }
        j.close('}');
    }
    j.close(']');
}

/// The media threads' scheduling (dstack #281), each that took its
/// priority: `thread`, `scheduling`, `mmcss_task` (null outside MMCSS),
/// `priority` (the read-back level, null where not read; dstack #461),
/// `slice` and `slice_ns` (the slice request and its read-back, dstack
/// #302).
fn threads_part(j: &mut Json, threads: &[crate::media::tx::Scheduled]) {
    j.open(Some("threads"), '[');
    for t in threads {
        j.open(None, '{');
        j.word("thread", t.thread.word());
        j.word("scheduling", t.outcome.word(crate::clock::Os::current()));
        j.opt("mmcss_task", t.mmcss_task);
        j.opt("priority", t.priority);
        j.word("slice", t.slice.word());
        j.opt("slice_ns", t.slice_ns);
        j.close('}');
    }
    j.close(']');
}

#[cfg(test)]
mod tests;
