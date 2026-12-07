# A Windows box for low latency

What a Windows PC needs before a dstack device on it (dasio) meets a
receiver's latency. Each item was found on the FOH PC (Windows 10,
Realtek 2.5GbE, Ableton and other apps running), judged by a Yamaha card's
latency records and a second receiver's (dstack #1, 1.11.2026). Our own
counters were clean in every case.

| Need | Why | Check |
|---|---|---|
| The device's spinning threads on cores of their own, apart from the NIC's RSS CPUs and dsync | Low_latency spins (yielding) the pump and the TX/RX threads at priority 31. On a CPU in the NIC's RSS set, the NIC's transmit work waits behind them, and on dsync's cores the clock suffers: the card saw our flow 4 to 5.5 ms late, about 170 late packets a second. Own cores (pump on 31, TX/RX on 29, apart from RSS and dsync) brought the peak to 1.2 to 2.4 ms. A WPR trace does not show it: it measures how long a DPC runs, not how long it waited. | `pump_cpu` / `io_cpu` in the config, Process Lasso or affinity so nothing else shares them; `Get-NetAdapterRss` for the NIC's CPUs. |
| Other traffic on the Dante NIC kept short | Every UDP sender on the FOH PC, ours or a plain test program, saw 1 to 2.5 ms gaps (once 5 to 8 ms) every ~285 ms, the period of a web server's 0.5 to 1.6 MB TCP bursts on the same NIC (AbleSet; proven by stopping and starting it). Windows has no priority between packets in one NIC queue without DCB (which consumer NICs lack), so audio waits behind whatever the NIC holds. The packets leave our stack on time (pktmon: ~0.1 ms after their stamp). The other apps stay as they are (owner): the NIC's queue is what is tuned. With Large Send Offload off the gaps fell from 184 to 117 per 30 s; next, the Transmit Buffers at the driver's minimum, so little sits ahead of a packet. | The device's start line warns when large send offload is on (v0.5.3, `lso`), and a warning once a minute names other traffic over 100 kB/s on the NIC (v0.5.5, `traffic`); `Get-NetAdapterAdvancedProperty`: "Large Send Offload v2" disabled, "Transmit Buffers" as the NIC standard says (`docs/nic-standard.json`); dasio's UDP stall test with the other apps running. Only on the NIC that carries Dante, and only where its driver offers these keywords; a PC or driver without them passes (`docs/two-networks.md`, scope). |
| A Realtek 2.5GbE driver without the long receive DPC: rt640x64 10.39.212.2020 (superseded: the driver and its values are now `docs/nic-standard.json`, see `docs/nic-standard.md` conflict 3) | With the Realtek drivers 10.72 and 10.79, a 20 to 30 ms NIC receive DPC (WFP flow-hash maintenance, `NETIO!NetiopUpdateFlowHashSignature`, run on mDNS receive) held every send completion about every 96 to 130 s. Hundreds of packets reached the card 20 to 30 ms late, and sends failed with WSAENOBUFS. Fewer sockets (v0.5.14 `flow_slots`) and no IPv6 mDNS socket (v0.5.15) did not change it; the driver 10.39.212.2020 did: late 0, max 3.07 ms, DPCs at most 2 to 4 ms, with every service and app running (dasio#1, 2.11.2026). | The device's start line judges the driver by `docs/nic-standard.json` (since #466, `lso::driver_verdict`; v0.5.16 to #466 by its own list); Device Manager or `Get-NetAdapter \| Select DriverVersion` on the Dante NIC; an xperf trace with `ndis` DPC durations over 10 minutes. |
| DSCP EF for the audio | Windows ignores `IP_TOS` from a program. Since v0.5.18 the device marks each TX flow EF (46) itself through QoS2 (`QOSAddSocketToFlow`, `QOSSetOutgoingDSCPValue`), which Windows allows only an administrator process (a service is one). Unmarked audio is ranked behind TCP by switches and NIC filters that rank traffic (3.11.2026: dasio's NDIS filter on the FOH PC deferred a DSCP 0 flow, peaks 4–7.5 ms at the receiver). | The log line "TX audio marked DSCP 46 (EF) through QoS2", or the warning "TX audio leaves unmarked". A process that is not admin needs a QoS policy for its executable with `-DSCPAction 46` (`New-NetQosPolicy`). Since v0.6.113 the device reads the policies (`HKLM\SOFTWARE\Policies\Microsoft\Windows\QoS`, where `New-NetQosPolicy` and the group policy editor write them) and, when one names its executable with DSCP 46, protocol any or UDP and no port, address or profile condition, logs "TX audio marked DSCP 46 by QoS policy '<name>'" instead of the warning. |

The gate is the same as on Linux: a real receiver's latency records for
the device's flows, for hours, with no late packet and every peak under
the flow's latency. Two receivers that agree place a fault on the sending
PC's side; a capture at the receiver's NIC (pktmon) shows whether the
packets arrive in bursts.

## The low-latency wait (`spin_tail_ns`)

The low-latency profile's media threads sleep on the high-resolution waitable timer and spin for the last `spin_tail_ns` before each deadline. The default of 50 ms spins every wait at 1 ms: on the FOH PC in October 2026 the timer woke up to 2.7 ms late, measured with the Realtek driver that had a 20–30 ms DPC. Two dasio devices then held 4–6 CPUs at 100 %. On 5.11.2026, with the driver fixed, it woke at most one tick + 140 µs late (1.1 ms at the 1 ms resolution, 0.64 ms at 0.5 ms).

The spin yields (SwitchToThread), on every thread. A yield hands the CPU to any ready thread, a lower priority included, for the rest of that thread's slice: dasio's CSwitch trace on the FOH PC (5.11.2026) caught FanControl (priority 10) holding the band TX thread's CPU (priority 31) for 1.66 ms, and the TX schedule started again. That is the default, and the safe one.

Every spin that did not yield to lower priorities froze a Windows PC (dstack #1):

- Sleep(0) (0.6.28): it yields only to equal or higher priority, so the spin never blocked. FOH and mbc stopped answering.
- The no-yield spin (0.6.34, every thread): two unpinned devices starved dasio's CI runner, and the pump overran hundreds of blocks a second.
- The no-yield spin of pinned threads only (0.6.35), with each spinner alone on its CPU and only blocking threads on its SMT sibling: FOH froze minutes after the start. Some per-CPU system work must run on exactly that CPU.

Never ship a spin that starves lower priorities; a change to this wait is tried on a non-production Windows box before FOH.

### The no-yield tail (`spin_no_yield_tail`, opt-in, off by default)

Since 0.6.158 (dstack #351, dasio#120: on dsg Defender kept the engine pump's CPU 1.4 ms after a yield near its due time, and the pump re-bootstrapped) the spin can skip SwitchToThread in the last 500 µs before a due time (a CPU pause there) and give its CPU at least every 10 ms (a yield, or a timer wait for a pump whose W absorbs the timer's late wake). Since the decision of 17.11.2026 a device turns it on with `spin_no_yield_tail = true` (process-wide, the last device set wins); left out it is off and the spin yields on every turn, the wait of 0.6.157. It stays opt-in until its non-production soak passes (the soak runs with it on); a pass flips the default.

### The bounded escape (`spin_escape_ms`, a trial, off by default)

Since 0.6.38 (dstack #1) a device may set `spin_escape_ms` (100 to 10000; left out: off, the yielding spin above; process-wide, the last device set wins). It is built for a trial on dasio's test PC (iem-snv, no live receivers) before any production PC. When set, on Windows in the low-latency profile:

- The spin does not yield between the blocks, so no lower priority takes the CPU close to a send. Sleep(0) is no shelter on current Windows: on windows-2025 a lower-priority thread pinned to the same CPU ran 21 million turns in 0.3 s of a Sleep(0) spin, and the waits went 3 ms late at the median.
- At least once every `spin_escape_ms`, each spinning media thread blocks on its high-resolution timer for one tick (`clock::ESCAPE_BLOCK_NS`, a 1 ms relative due time). The timer's expiry preempts a lower priority at once, so per-CPU system work and per-CPU programs (FanControl's sensor walk) get the CPU in each block. This is what the Sleep(0) spin of 0.6.28 lacked.
- The engine's pump blocks when its escape is due only if its margin covers the block: W + one block of at least `clock::ESCAPE_MAX_NS` (2.14 ms; FOH's W 4 and 5.3 ms do). A pump with less (the iem-snv trial: block 64 and W 64 at 96 kHz lost 2 blocks at every escape) stays out of the escape and spins yielding; the start log says so. Since 0.6.39.
- The TX thread escapes right after a pass, and a relay thread sends its packets meanwhile (since 0.6.53, dstack #141). The TX thread makes a last pass at a fresh clock read (only the packets due by then), hands its `Transmitter` to the relay thread (`media::tx::relay`), blocks its tick, and takes it back. The relay thread waits blocked on a condition variable and spins without yielding only while it covers, at most `clock::ESCAPE_MAX_NS` (2.14 ms: the 1 ms block + the timer's late wake of one tick + 140 µs at the 1 ms resolution) once a period. No packet leaves before its due time.
- Why not send ahead (0.6.38 to 0.6.52 did): an UltimoX2 card (ESI planet 22) reads a packet that arrives before its media time as latency plus that early time. band-asio-dante's send ahead of up to 2.14 ms once a second read 3.5 ms there; the same device without it read 0.77 ms (dstack #141, 7.11.2026).
- A relay that does not take over within `media::tx::RELAY_TAKE_MAX` (200 µs; the packets due meanwhile wait that long), or a re-anchor since the pass, puts the escape off to a later pass, at most `clock::ESCAPE_DEFER_MAX_NS` (20 ms) past the period; after that it escapes anyway, uncovered. A miss is warned at the first and every 100th. The start log says the mode is on, with its period, and that the relay thread started.

On Linux the field is accepted and ignored (the start log says so): the wait sleeps on `clock_nanosleep` and never spins.

Result of the trial (dstack #217, iem-snv, 12.11.2026): it stays an opt-in and does not become the default. A stress walker holds every CPU 1.7 ms a second at Highest priority. Next to a spinning low-latency device it froze the PC with the escape (case A) and also without it (case B on a second run); one case-B run of 60 min stayed clean. The freeze belongs to that walker plus a spinner, not to the escape, and no real program on our PCs behaves like the walker. Do not run such a walker on a PC you cannot power-cycle.

Where the timer wakes on time (the good driver, nothing else on the NIC's DPC CPUs), a tail of 100–300 µs frees those CPUs. Measure before you keep it: TX-late warnings and a receiver's lateness (rxlat) against the default.

Measured on the FOH PC (November 2026, dstack 0.6.6): one dasio device, block 256, 1 ms, its threads pinned on three cores of one CCD. The receiver was the hardware card, its per-second lateness on the device's five flow slots.

| `spin_tail_ns` | Run | Receiver p99 | Max | Seconds over 1 ms | TX-late warnings | Process CPU |
|---|---|---|---|---|---|---|
| default (50 ms) | 60 min | 0.47–0.65 ms (p99.9 2.8 ms) | 3.9 ms | 12 | 30 | 2.74 |
| 300 µs | 15 min | 0.42–0.60 ms | 3.0 ms | 6 | 0 | 1.20–1.45 |
| 150 µs | 15 min | 0.36–0.48 ms | 2.4 ms | 1 | 0 | 1.43 |

A short tail saves about 1.3 CPU per device and the timing gets better, not worse: the spin no longer takes the cores the device shares.

## The normal profile (dlink apps)

dlink apps (SongPlayer, OBS, the intercom) run the normal timing profile. Their latency is three named terms (since v0.6.106, dstack #244): (a) the Dante network latency (`dlink::Config::network_latency_ns`, 1 ms unless set), (b) the receive buffer, this PC's room for the network and the pump's wake and pass, out of which the hand-off lead H (30 % of P, dstack #476) hands each block to the app before its `play_at` (`dlink::Config::receive_buffer_ns`, sized from the status's `wake_delay_*` and `network_latency_*` fields), and (c) the app hand-off (block + rate converter), which dlink computes and logs. The Dante latency is (a) + (b); unset, (b) keeps the latency of v0.6.105 (the old 15 ms budget's split; the table is in the dlink crate docs). No real-time setup and no CPU pinning are asked of the app (`dlink::Config::pump_cpu`/`io_cpu`/`rx_cpu` were removed in v0.6.28: nobody guards which core is free on every PC). Since v0.6.20 (dstack #90) the stack sets two things for it on a busy Windows PC:

- **Thread priority:** the pump, TX and RX threads ask `THREAD_PRIORITY_HIGHEST` within the process's normal priority class (`clock::thread_priority_for`). It needs no privilege and changes nothing process-wide; the realtime class stays the low-latency profile's. The start log says "runs at THREAD_PRIORITY_HIGHEST" per thread, or warns that the priority was refused (the thread then runs on at normal priority). Linux keeps normal priority. Since dstack #461 each thread reads its priority back after the MMCSS join (`GetThreadPriority`, the level within the class; status `engine.threads[].priority`, log field `read`): a join that returns task index 4294967295, or a read-back not above HIGHEST, is no join (MMCSS off: `HKLM\SYSTEM\CurrentControlSet\Services\MMCSS` Start=4, as on the FOH PC in November 2026, where every dsend thread read base 10 in an AboveNormal process, a level of 0, under the HIGHEST asked before the join; what lowered it is not proven, dstack #461), and a read-back under the level asked reports `refused`. The stack never sets the priority again after such a join (owner ROZHODNUTÉ 20.11.2026: a fallback app like dsend takes no CPU priority from dasio's work on FOH; enabling MMCSS there is dasio's decision). A real join reads far above HIGHEST (resolume-snv, 20.11.2026: 18 after the join, 19 at AVRT_PRIORITY_HIGH, in a BelowNormal process); a refused join (null handle) leaves HIGHEST as it was; a SetThreadPriority after a real join takes the thread out of MMCSS's band (base 25 back to 8).
- **Block:** dlink's pump runs 128 frames a block (1.33 ms at 96 kHz) instead of the stack's 32 (333 µs): a quarter of the wakes, and four times the frames for each rate-conversion call. `dlink::Config::block` sets another of 16, 32, 64, 128 or 256. The pump margin W, how late the pump may run before it starts again and loses blocks, is its own term (`dlink::Config::work_margin_ns`): 6 ms with TX (room for the 2.7 to 3.6 ms preemptions seen on loaded PCs), 15 ms on an RX-only device, at least the block and 2 ms. The Dante latency of a device with TX never goes under the TX floor: a TX packet's own age when it leaves, 32 frames + 0.25 ms + 4 ms of lateness (4.58 ms at 96 kHz; since v0.6.28, dstack #1: songplayer's TX thread left packets up to 3.71 ms past due, and a receiver at the old 4 ms floor counted them late). A 48 kHz app on a 96 kHz network converts through a 123-tap half-band (0.64 ms). A larger block adds to the app hand-off (c), not to the Dante latency.

Why: SongPlayer's Dante output on a busy video PC (video playback running; dlink at block 32, normal priority, 96 kHz device; 3.11.2026, 12 h ledger) lost blocks in bursts (`pump_missed`, the last 17 blocks with the pump 5.85 ms late against W 5 ms) and had overload and overrun pairs every few minutes. The pairs rose from 0–4 to 8–28 per 12 min once the app ran at 48 kHz through `Rated`, whose sinc then ran on the pump thread every 333 µs. The check after the change is the same ledger (`pump_missed`, overruns per 12 min) over a few hours.

## A send the NIC refuses for a moment (WSAENOBUFS)

On a NIC that carries other traffic beside Dante (the FOH PC in November 2026: a Realtek 2.5GbE NIC with 10 to 19 MB/s of other traffic), Windows refuses a send now and then with WSAENOBUFS (10055): the NIC's transmit ring is full for a moment, for every program on the PC. dasio's logs on dstack 0.6.18 showed about 32 bursts a day, 1 to 14 refused packets each, on both of the PC's devices in the same second. Before v0.6.21 each refused packet was lost, and every receiver of the flow saw a hole (16 to 112 frames at a receiver of both devices). The socket's send buffer (1 MiB) does not help: the refusal comes from below it.

Since v0.6.21 (dstack #1) the TX thread sends a refused packet again:

- only on a transient refusal: WSAENOBUFS and WSAEWOULDBLOCK (10035) on Windows; ENOBUFS, EAGAIN and ENOMEM on Linux. Any other error fails at once;
- at most 3 times, 100 µs apart (a yielding spin on the TX thread: up to 300 µs plus the sends per packet; the other flows' sends would fail meanwhile anyway);
- only while the packet's age after the wait stays at least 100 µs under the flow's latency: a packet that would arrive late is not held (`media::tx::send_retry`).

The status counts a packet that went out on a retry in its TX lane's `send_retries` (recovered, not lost); a packet still refused after its retries counts in `send_errors`, as before. The log says the same once a second per flow: a warning "TX sends failed after their retries" for lost packets, an info line "TX sends refused for a moment went out on a retry" when none was lost. dtray turns a device orange while its `send_errors` grow ("send errors +N" on its line). Retries are not shown there: they are the healthy case.

The retry covers short refusals only. Whether to keep bulk traffic (file copies, web servers, other audio protocols) off the Dante NIC is the box owner's call; a second NIC for that traffic removes the refusals at their source. The check is the device's `send_errors` and `send_retries` over a day, and a receiver's holes at the same instants.

**What filled the send path (dstack #195, v0.6.138).** A refusal longer than the retries (15.11.2026 on the FOH PC: about 100 ms on every TX slot during a service) left no record of its cause. Since v0.6.138 each device keeps the last 30 s of its NIC's traffic, second by second, and at the first refusal of a burst (WSAENOBUFS or ENOBUFS, after 10 s without one) logs one warning "NIC refused sends: the last 30 s of traffic" with `slots` (the refused TX slots), `seconds` (per second, oldest first: `-<age>s nic=<B/s> ours=<B/s> other=<B/s> cpu=<process>%/<machine>%`; `other` is the NIC's bytes less our devices' audio, the other dstack devices on the PC at the traffic watch's last minute average) and, on Windows, `processes` (the 5 holding the most TCP and UDP endpoints on the Dante NIC's address, with their total CPU time since they started). The newest entry is the part second that held the refusal; a burst that never goes quiet for 10 s is dumped again once a minute. Large `other` names a program's traffic, a high `cpu` a CPU stall, neither a driver or NIC stall (`traffic::recorder`). Two limits: `cpu` is a share of the whole machine, so one starved core (a long DPC) reads small on a many-core PC; and `processes` counts endpoints bound to the Dante address, so a program sending from a wildcard (0.0.0.0) socket out of the same NIC is in `other` but not named (this device and pid 0, TIME_WAIT, are left out of the list).

## A host's own send path (a frame sender)

The retries cover a short refusal, not the wait below Winsock: on the FOH PC (November 2026, dstack 0.6.21) sends that left on time still waited up to 6 ms below the socket, and after their retries band lost 9 and master 8 packets in one burst, while dasio's kernel test stream (frames built in its NDIS filter and handed straight to the miniport) lost none on the same driver. So since v0.6.22 a host application may hand its device its own kernel send path.

- **Who provides it:** the application, never dstack. dstack defines the interface (`media::bypass::FrameSender`: a batch of whole Ethernet II frames, and which of them the host took) and nothing driver-specific. dasio's NDIS filter is the first; another Windows host with a kernel path can plug in the same way.
- **How it is set:** before the device's threads start, `Media::set_frame_sender` (dlink: `Config::frame_sender`, embed: `Embedded::start_with_sender`). It is used on Windows only; on Linux the device keeps AF_PACKET past the qdisc (or the UDP socket).
- **What dstack does with it:** the TX thread writes each packet as a whole frame (our NIC's MAC from GetAdaptersAddresses, the receiver's MAC from the neighbour table, IPv4 with DSCP EF, don't fragment, TTL 64, and UDP from the flow's own port) and hands every frame due in a pass to the sender in one call. The neighbour table (GetIpNetTable2) is read once a second, off the TX thread.
- **What stays on the UDP socket:** multicast flows, a receiver the neighbour table has not resolved (the socket lets Windows resolve it), and every frame the sender did not take, sent at once with the usual retries. A batch the sender refused whole goes the same way.
- **What to read:** the device's start line names the path ("TX path: host frame sender on <adapter>", "AF_PACKET past the qdisc" or "UDP socket"). A TX lane's `direct` counts the frames the sender took; the rest of its `packets` went through the socket. A sender that refuses whole batches is warned once a second ("TX host frame sender refused whole batches", with the count and the OS error), never per packet. The verdict on latency stays a real receiver's records, as everywhere in this document.

## dsend's own output (drivers/dsend-audio)

dsend sends what Windows plays to Dante by capturing an output's loopback. On a PC where nothing should be heard locally (the FOH PC: Chrome into master Live, dstack #184), that output is dsend's own: a virtual render endpoint from our driver in `drivers/dsend-audio` (from Microsoft's simpleaudiosample, MS-PL for that directory only). It plays nowhere and consumes the audio at the real-time rate; Windows lists it as "Speakers (dsend)". A VB-Audio Matrix VAIO endpoint gave dsend's loopback zeros there (`input silent` at -20 dBFS on the endpoint), which is why we have our own.

- **Install:** the release zip `dsend-audio-<tag>-windows-x86_64.zip` (or the CI job `dsend-audio-driver`'s artifact), unpacked, then `.\install.ps1` as administrator. The package is test-signed with the build's own WDK test certificate, like dasio's NDIS filter: it needs test signing on (`bcdedit /set testsigning on`, a reboot, Secure Boot off). The script refuses and changes nothing when it is off; otherwise it trusts the certificate, creates the root device `ROOT\dsend_audio` once, installs the driver and prints the endpoint. Run it again to update; `.\uninstall.ps1` removes device and package.
- **Windows' default:** set "Speakers (dsend)" as the default output (Settings > System > Sound > Output, or `mmsys.cpl` > Playback > Set Default), so Windows and the browsers play into it.
- **dsend's choice:** with no `--output` and no output saved from dtray's menu, dsend captures the output whose name holds "dsend" when there is one (`dstack_endpoint::outputs::DSEND`), else the default output. `--output` and a saved choice still win. dlisten never takes it by default (it would play into nothing).
- **Formats:** 16-bit stereo at 48 kHz (the default) or 44.1 kHz in shared mode; the engine mixes in float at that rate and its loopback hands dsend the mix.
- **The check:** a tone played on the endpoint at -20 dBFS reads -20 dBFS on dsend's TX L/R at a Dante receiver (dcontroller's meters), and dsend's log line shows the input peak, not `input silent`.

## dsend in far mode on a notebook (dstack #543, #553)

A notebook with no Dante leg (Wi-Fi) sends with `dsend --bridge <host:port>` to a far bridge that dcontroller hosts on a wired PC (marek-nb's runs on companion-snv). A deployment is four parts, each needed (field, marek-nb, 7.12.2026):

- **dtray beside it** (`dtray.exe` and `dtray-cli.exe`, `dtray-cli --autostart on`): the far line (`<host>-dsend: far to <bridge>; <output> (<rate>) ...`) is the only place the user sees what dsend does. A dsend without dtray is not deployed.
- **dsend's default state folder:** never `--state` elsewhere. dtray reads the far status (`<name>.far.json`) only in `%LOCALAPPDATA%\dstack\dsend\`.
- **dsend's own output**, installed as in the section above and renamed "Dante" (Sound settings' rename, or the endpoint's `PKEY_Device_DeviceDesc`), so Windows lists "Dante (dsend)". Set it as Windows' default output, and run dsend with `--output dsend`. Then nothing plays from the notebook, and picking its speakers plays locally only. A real speaker's loopback plays twice (the notebook and Dante). Muting that speaker silences its loopback too, and a VB-Audio Matrix VAIO endpoint's loopback is silence as well (both read -126 dBFS at the bridge).
- **Started at logon in the user's session** (a scheduled task, the logged-on user, `Interactive`): WASAPI loopback needs the user's audio session.
- **On battery too** (#543, marek-nb 7.12.2026): Task Scheduler's defaults are `DisallowStartIfOnBatteries=True` and `StopIfGoingOnBatteries=True`, so a notebook that goes on battery stops the task's dsend (last result `0x8007042B`) and never starts it there. Register every `dsend-far*` task, and any task that starts dtray (a one-shot start in the user's session after a remote install; the HKCU Run entry of `dtray-cli --autostart on` has no battery condition), with these settings; the main `dsend-far` task also restarts on failure:

  ```powershell
  # every other dsend-far* task and a dtray start task
  $set = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit 0
  # the main dsend-far task: the same, and a restart on failure every minute
  $main = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit 0 -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1)
  Register-ScheduledTask dsend-far -Action $action -Trigger $trigger -Principal $principal -Settings $main
  # an existing task: Set-ScheduledTask dsend-far -Settings $main
  ```

  Read it back (expected `False`, `False`, `999`):

  ```powershell
  (Get-ScheduledTask dsend-far).Settings | select DisallowStartIfOnBatteries,StopIfGoingOnBatteries,RestartCount
  ```

The bridge's Dante side runs at the network's rate, 96 kHz, by default since v0.6.257. Before it, it ran at 48 kHz and could not be subscribed to a 96 kHz receiver.

## dtray's latency write without a desktop

dtray (dstack #104) is the one tray for every dstack device on a PC; its device menu writes a device's latency. `dtray --set-latency <device> <ms>` runs that same write from the command line, for a PC with no usable display (a test PC) and for a script that checks it. It works on every platform; nothing in it needs the tray.

- **What it does:** one discovery pass (3 s, as `dtray --print`), then the local device of that name (case-insensitive, the whole name). `<ms>` is any latency in ms inside the range the device states (its ARC settings' minimum and maximum, both included), not only the menu's `0.25`, `0.5`, `1`, `2`, `5` or `10`: digits with an optional point and decimals (`0.333`, `2`, `1.0`), with up to six decimals, whole ns, as `dtray --print` and the menu print a latency (dstack #213: `0.333334` writes 333334 ns, so a device configured there can be set back to it exactly); more decimals are rounded half up at the seventh. A value past a `u32` of ns is outside the range. The menu itself lists Dante's values only. A value already configured writes nothing. Otherwise it writes through the menu's own call (`dstack::arc::control::set_latency`), reads the settings again and compares the configured latency read back.
- **What it prints:** one line per outcome. On stdout with exit 0: `dtray: <device>: the latency is set to 2 ms; it reads back 2 ms`, or `... the latency is already 2 ms; nothing written`. On stderr with exit 1: no device of that name (with the names found), its settings unreadable, no value (`0,5`, `1 ms`) or one outside its range (with the range), the write refused (the device's status), or a read-back that differs. A usage error exits 2.
- **Scripts and automation call `dtray-cli`** (dstack #218): `dtray-cli.exe` on Windows, `dtray-cli` on Linux, released beside dtray as `dtray-cli-<tag>-windows-x86_64.exe` and `dtray-cli-<tag>-linux-x86_64` (with `.sha256`). Install both under their plain names in one folder, `dtray.exe` and `dtray-cli.exe` (the release names carry the tag): its `--autostart` looks for exactly `dtray.exe` beside it. It is a console program with the same command-line modes (`--set-latency`, `--switch`, `--print`, `--version`, `--autostart on|off`), run by the same code, the same lines and exit codes. It never starts a tray: no arguments is a usage error (exit 2). PowerShell's `&` waits for it and sets `$LASTEXITCODE`, and a shell whose output is a pipe (a remote shell, CI) gets its lines: `& dtray-cli.exe --set-latency <device> 2; $LASTEXITCODE`. Its `--autostart on|off` runs the tray program beside it (`dtray.exe`, `dtray` on Linux) with the same arguments and exits with its code, so the start at logon names the tray, never dtray-cli; without the tray program there it exits 1. On Linux it needs no GTK libraries.
- **The tray is `dtray.exe`**, a GUI-subsystem program (no console window at autostart). Its command-line modes still work (`--set-latency`, `--switch`, `--print`, `--autostart`, `--version`, a usage error; not the tray): each attaches to the console of the shell that started it, so its lines show in an interactive console with no redirect (dstack #213); a redirect the caller gives is kept. But an interactive prompt, and PowerShell's `&` when it does not capture the output, do not wait for a GUI-subsystem program: its lines may come after the prompt, `$LASTEXITCODE` stays unset, and in a shell whose output is a pipe (a remote shell, CI) the lines are lost. Use `dtray-cli.exe` there. To read dtray.exe's own exit code, wait for it: in PowerShell `$p = Start-Process dtray.exe -ArgumentList '--set-latency','<device>','2' -NoNewWindow -Wait -PassThru; $p.ExitCode`, in cmd `start /wait /b dtray.exe --set-latency <device> 2` and then `echo %errorlevel%`.

## dtray's source switches

A source switch (dstack #210) is a dtray menu item that moves a receiver's RX channels between sources, one source at a time (Dante cannot sum two sources into one RX channel). The receiver may be any device on the network, not only ours. Which receiver, which RX channels and which sources come from a file on the PC, never from the code: the file is the owner's approval's scope, and dtray writes nothing it does not name.

- **The file:** `switches.toml` beside the expected devices' folder, `%ProgramData%\dstack\switches.toml` on Windows, `/etc/dstack/switches.toml` on Linux (`DSTACK_SWITCHES` names another file). No file is no switch. The names below are made up:

  ```toml
  [[switch]]
  label = "Solo"                    # the menu item's name
  device = "Monitor"                # the receiver
  rx = [1, 2]                       # its RX channels, from 1

  [[switch.sources]]
  label = "band"
  device = "Band PC"                # the transmitter
  channels = ["Mix L", "Mix R"]   # its TX channels, one per RX channel, in order

  [[switch.sources]]
  label = "master"
  device = "Master PC"
  channels = ["Mix L", "Mix R"]
  ```

  Each switch needs a label (one per file, case aside), a device, its RX channels (each once) and at least one source; each source a label (one per switch), a device and one channel name per RX channel. Device and channel names are 1 to 31 bytes of printable ASCII. Unknown keys are refused. A refused file shows as one line "Switch file: <path>: <reason>" in the menu.
- **The menu:** a submenu per switch, "<label>: <current source>", with each source as a check item. The current source is read from the receiver (its RX channels, ARC 0x3000) every 10 s: a source is current when every listed RX channel is subscribed to that source's device and channel (names case aside). "other" means the channels are read but on no source of the file (split, elsewhere, or not subscribed); "unread" means the receiver was not found or did not answer, with the reason inside the submenu. The receiver is found by dtray's own discovery on the PC's addresses and reached from the address that found it.
- **A choice:** reads the receiver; when it is already on that source, nothing is written. Otherwise each listed RX channel is subscribed to the source's channel (ARC 0x3010), in order, stopping at the first refused, and the channels are read back. A read-back on the chosen source shows in the item at once; one that is not, or a refused subscription, shows in an error box, and the receiver is read again a second later.
- **Without a desktop:** `dtray --switch <label> <source>` runs the same choice after one discovery pass (3 s). On stdout with exit 0: `dtray: Solo: switched to master; it reads back master`, or `dtray: Solo: already master; nothing written`. On stderr with exit 1: no such switch or source (with the labels there are), the file refused, the receiver not found or not read, a subscription refused, or a different read-back. `dtray --print` prints each switch's line after the devices ("Solo: band", "Solo: unread (<reason>)"); a refused file goes to stderr and exits 1. A script calls `dtray-cli --switch Solo master` (and `dtray-cli --print`), which gives its lines and exit code to any shell, as for `--set-latency`.
