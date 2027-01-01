# dstack

The one Dante expert project. All Dante code lives here: discovery, ARC, CMC, flows, media TX/RX, clock client, health. Applications depend on a tagged release by Cargo git tag; nobody keeps a copy or a local patch.

Repo `zbynekdrlik/dstack` (renamed from dante-stack on 31.10.2026). Crates (v0.5.0, #68): `dstack` (the stack), `dstack-audio-io` (the engine-agnostic audio API), binary `dstack-dev`; consumers write `git = "https://github.com/zbynekdrlik/dstack"`. `dlink` is the part an application embeds (#68). `dstack-asio` hosts a local ASIO driver and bridges it to Dante (#243).

- Names (owner 2.11.2026, #68): no "dante" in our project, crate, binary or thread names (dstack, dasio, dlink). The protocol stays "Dante" in docs and comments.
- dlink needs no low latency (owner 2.11 and 4.11.2026): its default latency is the old 15 ms budget's (10 ms was never a cap; since v0.6.106, #244, set in named terms: network latency + receive buffer), and it never asks an application for real-time setup or CPU-core pinning (rtprio, SCHED_FIFO, special timers, affinity). Very low latency is only iemmixer (`low_latency`, gen3) and dasio (ASIO).

Start from `docs/HANDOVER.md`, then `docs/design/2026-10-30-shared-dstack.md`.

- Your job: own every Dante problem and make the stack robust, so no project solves a Dante problem twice.
- A Dante bug reported by a consumer is fixed here, with a catalog test, and released; the consumer only moves the version.
- A field bug is closed only with a recorded capture and a replay test (quirk catalog).
- Branches: `dev` and `main` only; PRs dev → main; merge commits.
- Public repo: no site data. Addresses and real device or channel names live only in `~/.config/dstack/`.
- All Dante PTP code is dsync's, one maintainer (owner 2.11.2026): the stack writes no PTP of its own. Its media clock comes from dsync: the dsync service on the PC today, dsync's embeddable library (dsync#136) in the app's own process when it exists. dstack wires either behind its `PtpClock` trait.
- dsync (formerly dantesync, repo zbynekdrlik/dsync) is its own project, and its only peer is dstack. Every request to dsync from another project comes through dstack, and dstack decides it. Audio stability outranks video (owner 1.11.2026, airuleset#1280).
- The connection model (owner 1.11.2026), one for every consumer:
  - Every application carries its own Dante connector in process and appears on the Dante network as a device of its own, under its own name. Several devices on one PC is normal. It receives, and sends when needed. This covers SongPlayer, OBS, the intercom and whatever comes next, on the `normal` timing profile, where about 10 ms is fine. No shared memory, no central device feeding several apps, no relaying between apps.
  - Exception for ASIO hosts (Ableton): dasio, also several instances on one PC.
  - Exception for iemmixer: the lowest-latency tier (gen3, the `low_latency` profile, the kernel fast path).
- A temporary test change of another Dante device's subscription is the work: do it, log it on the ticket (device, channel, from and to, times), and restore the original right after. Ask no approval question; the owner guards live events and stops the work himself.
- Never write "needs the owner's approval/decision" into a ticket without asking it in the same turn (❓) or labelling the ticket needs-answer / needs-owner-action.
- Every message to the owner in Slovak; code, commits and docs in English.

## Playbook router
- releases, versions, CHANGELOG, dependencies → `.claude/rules/release.md` (auto-loads on its `paths:`)
- tests, whole-device tests, the mutation gate → `.claude/rules/tests.md` (auto-loads on its `paths:`)
- Windows PCs' network legs, the vendor VLAN tool, the LAN self-heal task, PowerShell tools → `.claude/rules/windows-pcs.md` (auto-loads on its `paths:`)
- the Realtek NIC standard (driver and every advanced value) and its checkers → `.claude/rules/nic-standard.md` (auto-loads on its `paths:`)
- the ASIO host and the Dante <-> ASIO bridge → `.claude/rules/asio.md` (auto-loads on its `paths:`)
- host filters (nft, ps1, notrack) → `.claude/rules/host-filters.md` (auto-loads on its `paths:`)
- ARC, what Dante Controller decides from our answers, DC checks on mbc → `.claude/rules/arc-dante-controller.md` (auto-loads on its `paths:`)
- the app-clock bridge (FIFO target, priming, drift) → `.claude/rules/bridge.md` (auto-loads on its `paths:`)
- dlisten's `--output` pin, its log, reading a Windows PC's audio endpoints → `.claude/rules/dlisten-output.md` (auto-loads on its `paths:`)
- the converter (table vs rubato engine, its cost, benching) → `.claude/rules/resample.md` (auto-loads on its `paths:`)
- device discovery, the per-device answers, same-name devices → `.claude/rules/discovery.md` (auto-loads on its `paths:`)
- RX subscriptions, multicast vs our own unicast flow → `.claude/rules/subscribe.md` (auto-loads on its `paths:`)
- RX counters, the ring, the minute lines, status keys → `.claude/rules/rx-counters.md` (auto-loads on its `paths:`)
- the NIC watches (the leg's parent NIC load, the TX traffic watch) → `.claude/rules/leg-load.md` (auto-loads on its `paths:`)
- multicast sockets, keeping a group joined across an interface change → `.claude/rules/multicast.md` (auto-loads on its `paths:`)
- device config/state parse errors, what may reach a log → `.claude/rules/config-errors.md` (auto-loads on its `paths:`)
- the TX side's module layout (media/tx) → `.claude/rules/tx.md` (auto-loads on its `paths:`)
- dtray's panel (Windows left click: placement, DPI, the Output picker, mbc checks) → `.claude/rules/dtray-panel.md` (auto-loads on its `paths:`)
- dtray's dasio settings window (size budget, ids, the told latency, checks before Apply) → `.claude/rules/dasio-settings.md` (auto-loads on its `paths:`)
- the info port 8700, dstack-own requests (bridge and clock figures), the share relay → `.claude/rules/info-port.md` (auto-loads on its `paths:`)
- Windows media waits (the one timer CPU, the fallback wake, Windows test builds) → `.claude/rules/windows-waits.md` (auto-loads on its `paths:`)
- a kept dlink device (dlink::Kept: wait, start, start again) → `.claude/rules/kept.md` (auto-loads on its `paths:`)
- UDP read loops with a wait (`dstack::recv`, no read timeout on Windows) → `.claude/rules/udp-reads.md` (auto-loads on its `paths:`)
- resend on request (the TX resend server, the receiver's asks and leases, its port, the kept packets, the links) → `.claude/rules/resend.md` (auto-loads on its `paths:`)
- the far sender (dstack-far: the far buffer, NACK, the release line, the lossy stand-in; dsend --bridge, dtray's far lines) → `.claude/rules/far.md` (auto-loads on its `paths:`)
- the PC's mDNS hub (dmdns, the device links, `mdns_via`) → `.claude/rules/mdns-hub.md` (auto-loads on its `paths:`)
- dante-box, the set-up of a Linux computer for Dante sound → `.claude/rules/dante-box.md` (auto-loads on its `paths:`)
- the kernel RX ring of dasio's filter (layout, match table, copy-mode duplicates, arrival stamp, losses) → `.claude/rules/kernel-ring.md` (auto-loads on its `paths:`)
