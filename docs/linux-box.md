# A Linux box for low latency

What a Linux box needs before a dstack device on it meets a receiver's
latency of 250 µs to 1 ms. Each item was found on the gen3 box (N100,
Realtek r8169) with the IEM card's latency records as the judge
(dstack #1, 31.10.2026). Our own counters were clean in every case:
only a real receiver showed the fault.

| Need | Why | Check |
|---|---|---|
| Real-time priority for the service (`LimitRTPRIO=49` or a limits file) | TX runs at `SCHED_FIFO` 47, RX at 44, the engine pump at 40, all below the IRQ threads and dsync at 50, so on a shared core our sends never delay the clock. At normal priority, any other task delays a send. | Start line: `runs SCHED_FIFO thread="TX thread" priority=47`. |
| `tx_priority` above the NIC's NAPI thread, only where NAPI is threaded and TX has a CPU of its own (0.6.333) | A send takes the NIC's transmit lock. On PREEMPT_RT its holder runs at the TX thread's priority only, so a NAPI thread above 47 on the holder's CPU goes first and the send waits, on an idle CPU: with NAPI at 60, up to 4308 µs at 47, 26 µs at 61 (#676, one ssh stream leaving the box). Where TX shares a CPU with NAPI or dsync, leave it out: each raised pass, about 20 µs, would go before the clock. | `tx_priority = 61` in the device config (47 to 98), and `LimitRTPRIO` at least that. Start line: `priority=61`; a refused one warns `tx_priority was refused` and runs at 47. |
| No deep CPU idle states while TX runs | With C6/C8/C10 on, the package sleeps between packets and every send waits for it to wake: card peak 490 µs and late packets. The TX thread holds `/dev/cpu_dma_latency` at 0 (0.4.9), but the device is root's by default. | Grant the device to the service's group (udev: `KERNEL=="cpu_dma_latency", GROUP="<group>", MODE="0660"`), or disable the idle states. Start line: `CPU wake latency held while TX runs`. |
| `noqueue` on the Dante NIC (without `CAP_NET_RAW`) | fq_codel, the kernel's default, holds our packets behind a preempted low-priority sender: card peak 812 µs and late packets with our side clean; `noqueue` gave peak 229 µs and none late. | `tc qdisc replace dev <nic> root noqueue`, made permanent. Start line: `the Dante NIC sends without a queue` (warns otherwise, from 0.4.16 only when audio cannot bypass the qdisc). Watch `send_errors` in the status: with no queue, a full NIC ring drops. |
| TSO and GSO off on the Dante NIC | A NIC with one TX ring (r8169) sends a 64 kB TSO segment from another program on the box in about 525 µs, and our packet waits behind it: with `noqueue`, an hour gave card peak 750 µs and 47 late packets. With TSO/GSO off, peaks of 198 to 260 µs and 1 late packet in an hour. | `ethtool -K <nic> tso off gso off`, made permanent (a udev rule or the network manager's link config). `ethtool -k <nic>` shows `tcp-segmentation-offload: off`. |
| `CAP_NET_RAW` for the service (0.4.15) | With one TX queue, every sender on the box shares the qdisc. On PREEMPT_RT, a preempted low-priority sender that holds it keeps our packet waiting: a TCP burst or an ssh login gave card peaks of 250 to 1800 µs. With `CAP_NET_RAW`, unicast audio goes past the qdisc to the driver. | `AmbientCapabilities=CAP_NET_RAW` in the service unit. Start line: `audio TX bypasses the qdisc`. The status's `direct` count grows with `packets`. Keep shaping the non-audio traffic (prio + tbf). A second NIC for that traffic is better still. |
| RX apart from TX | A received flood on the TX core delayed sends by up to 247 µs. TX preempts RX (0.4.10), RX reads in passes (0.4.11). | Optionally `rx_cpu` (0.4.12) on the core the NIC's interrupts land on. That core must run no other thread above RX's priority (44): on an N100 with 7 flows and 114 000 packets/s (#658), RX on a core shared with the system was held up to 1.9 ms by dsync's `SCHED_FIFO` 50 threads and its channels counted 22774 holes in 10 minutes; with an isolated core of its own, a later soak counted none. |
| `tx_margin_ns` small | The margin adds 1:1 to every packet's lateness at the receiver. | 0 to 30 µs at 250 µs. |

The gate: read the receiver's own latency records (the data behind Dante
Controller's Latency tab) for the flows from the device, for hours: no
late packet, and every peak under the flow's latency.

## The set-up: `dante-box`

One command sets what the table asks of the computer, and what a computer
that carries sound needs besides (dstack #741). It is for Ubuntu with grub
and systemd, 4 to 32 CPUs, and a receiver's latency of 1 ms and less. A
program on the `normal` profile (about 10 ms) does not need it.

The release carries it as `dante-box-<tag>.tar.gz` with its `.sha256`. On the
computer, with dsync installed (it comes from its own project, never from
here) and the program stopped:

```sh
tar -xzf dante-box-<tag>.tar.gz
sudo install -d /etc/dstack && sudoedit /etc/dstack/box.toml
sudo python3 -I -B dante-box setup --dry-run   # lists what it would change
sudo python3 -I -B dante-box setup             # a second run changes nothing
sudo reboot                                 # when it says RESTART
sudo python3 -I -B /usr/local/lib/dstack/dante-box check
```

Always with `-B`: without it Python leaves root's compiled files in the folder.

`/etc/dstack/box.toml`:

```toml
dante_nic = "enp1s0"                  # the card that carries Dante
second_nic = "enp2s0"                 # optional: a card for another network
program_group = "myprogram"           # optional: may hold /dev/cpu_dma_latency
programs = ["myprogram.service"]      # optional: refused while one runs, started after the values are set
```

| Step | What it sets |
|---|---|
| `journal` | the journal on the disk, 1 GiB, 30 days; rsyslog away |
| `realtime` | `linux-image-realtime` as grub's saved default; the last three CPUs free for the program (its pump, Dante's RX and TX); the computer's other kernel arguments stay |
| `apt` | no unattended upgrades, the kernel's packages held |
| `sleep`, `swap` | never sleeps; a swap file as large as the memory, 2 to 8 GiB |
| `clock` | dsync the one time owner |
| `display` | the graphics chip never sleeps: each wake holds CPU 0 for 0.4 to 2 ms |
| `mdns-cap` | `dante-mdns-cap.nft`; with a second card on the Dante card only |
| `boot` | `dstack-box.service`, at every boot before dsync and the programs: the Dante card's NAPI threads at FIFO 60 and its interrupts on CPU 0, 100 Mbit/s for everything that is neither PTP nor sent past the queue, the [NIC standard](nic-standard.md) (`low_latency`) on every wired card, every idle state deeper than C1E off, kernel work off the free CPUs, irqbalance off |

- **The program still needs its own part:** `CAP_NET_RAW`, or its sound goes
  into the 100 Mbit/s queue; `LimitRTPRIO`; `tx_priority = 61`, above the
  card's threads; its threads on the three free CPUs.
- **The second card** gets the NIC standard and nothing else.
- **A card's firmware** other than the standard's is a note, not a failure:
  it comes with the kernel and the chip's revision.
- It never restarts the computer, never stops a program, and refuses with
  nothing changed when a program runs, dsync is missing, a second PTP program
  is enabled or the root is a read-only overlay.
- Its own user, folders, secrets and units stay each program's.
