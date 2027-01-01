# The Realtek NIC standard (dstack #465)

One standard for every Realtek NIC on a production PC: which driver it runs and every advanced value it holds, each with its evidence. It is part of the production network standard (`docs/two-networks.md`, #155), and dstack owns it. The owner's rule (20.11.2026): one uniform working setup, not a different setting and driver version per project.

- **The file:** [`docs/nic-standard.json`](nic-standard.json), machine-readable, `schema` `dstack-nic-standard/2`, `version` 18 (2: text only, #466; 3: the EEE rule for every wired NIC, below; 4: no link, no speed verdict, wireless out; 5, schema 2: each allowed Windows driver file with its own minimum, mbc's `rtu56cx22x64.sys` 1156.22.113.2026 beside `rtucx22x64.sys` 11.19.602.2025; 6: `PendingTransmits` 8 settled against 32, below; 7: the Windows entries judge the negotiated link speed and duplex; 8: the RTL8153 on Windows; 9: Linux prints the pause the NIC advertises, `report`; 10: flow control and power saving off on every wired NIC, [below](#flow-control-and-power-saving-off-on-every-wired-nic-version-10); 11: the Linux pause rule binds the NICs with a Dante leg, a `--no-dante` NIC may autonegotiate pause, and the rt640x64 entry wakes on LAN, [below](#a-nic-with-no-dante-leg-version-11); 12: the file states how an entry and the every-NIC rules meet on a keyword (#551); 13: `absent` means no value written, hidden keywords included (#551); 14: Linux entries matched by kernel driver, the rig's 10G NICs, [below](#the-rigs-10g-nics-version-14); 15: 64 Receive URBs on the RTL8156B under Windows (#672); 16: receive aggregation off on the RTL8153 (#498; 17: the RTL8156B on Windows has one driver, 1156.22, and may lack `EEE` and `*SelectiveSuspend`, #743; 18: `rx-copybreak` 1600 on the RTL8156B under Linux, #408)). It is the only source: this page explains it, the file decides.
- **The checkers:** `tools/windows/nic-standard-check.ps1` and `tools/linux/nic-standard-check.py`. Both are read-only: they never set a value, install a driver or restart an adapter.
- **The Linux setter** (version 11): `tools/linux/nic-standard-apply.py` sets what the Linux checker judges and a tool can set, [below](#the-linux-setter-version-11).
- **Scope:** every Realtek NIC that is up on a PC with a Dante leg (`docs/two-networks.md`, scope: a PC without one is not checked). Another vendor's NIC has an entry only where one matches its Linux kernel driver (the editing PCs' 10G NICs: `atlantic`, `ixgbe`, version 14, [below](#the-rigs-10g-nics-version-14)); the rest have none, but **the EEE rule and the flow-control and power-saving rule hold for every wired NIC of a rig PC, whatever the vendor, up or down** ([EEE](#eee-off-on-every-wired-nic-version-3), [flow control and power saving](#flow-control-and-power-saving-off-on-every-wired-nic-version-10)).

## How a project uses it

Read the file, or call the checker; never copy its values into your own constants.

- **Pin a tag.** Read `https://raw.githubusercontent.com/zbynekdrlik/dstack/<tag>/docs/nic-standard.json`, the tag your project already pins for the stack. The default URL (`main`) is for a person's manual check only.
- **Windows:** `powershell -ExecutionPolicy Bypass -File nic-standard-check.ps1 -Standard <path|url> [-LatencyProfile low_latency] [-IncludeDown] [-Name <adapter>,...]`. Windows PowerShell 5.1, no module beyond the inbox NetAdapter/PnpDevice cmdlets. The output is plain pipeline text, so a setup script can capture it (`$lines = & .\nic-standard-check.ps1 -Standard $url`).
- **Linux:** `python3 -I nic-standard-check.py --standard <path|url> [--profile low_latency] [--all] [--no-dante IFACE ...] [IFACE ...]`. Python 3 and `ethtool`, no root. `--no-dante` names a NIC that carries no Dante leg ([version 11](#a-nic-with-no-dante-leg-version-11)).
- **Only some NICs:** `-Name` (Windows) or `IFACE` arguments (Linux) check just those against their entries, up or not; a named one that is missing, or neither Realtek nor matched by its driver (Linux), fails. The two every-NIC rules still cover every wired NIC of the PC. A PC whose second Realtek NIC is not a Dante leg (dsg's SoundGrid NIC) names its Dante NIC.
- **Exit status:** 0 when every judged value passes, 1 on any FAIL, 2 when the file cannot be read, is not of this schema, or is malformed.
- **The lines:** `PASS` and `FAIL` judge a value and show the expected and the actual value. `INFO` prints a value the standard does not decide yet. `SKIP` marks a value of another profile, or an adapter that is down. Lines other than PASS carry the evidence or the open plan.
- **A NIC without a link** (no carrier: a cable-less onboard NIC checked with `--all`/`-IncludeDown` or by name) gets no speed or duplex verdict (version 4, camera-box's `--all` runs 20.11.2026). Linux: ethtool's `Link detected: no` turns `link:speed` and `link:duplex` into `INFO ... actual=no link`; Windows prints one `INFO <name>  link  expected=(a link)  actual=no link` line for a Disconnected adapter and gives its `link:speed` and `link:duplex` rows `INFO ... actual=no link` too. Its driver, auto-negotiation, EEE and every other value are still judged. **Pause too** (Linux, v0.6.255, camera-box#1577): ixgbe's `ethtool -a` reports the pause of the last link (`hw->fc.current_mode`, which takes a set pause only at link up), so without a carrier the `every_nic` pause rows and a Realtek entry's own `pause:rx`/`pause:tx` read `INFO ... actual=no link` (the value read in the note); in the rule's rows "not supported" still passes and an unreadable pause still FAILs, and an entry's pause value that was not read (`(absent)`) still FAILs. A down port cabled later gets its pause verdict at the next checker run.
- **Wireless NICs are out of the scan.** Linux: an interface with a `wireless` or `phy80211` node, or a device of PCI class 0x0280 ("network controller, other", the WiFi cards' class, for a WiFi driver that registers neither node; every wired NIC in the fleet reads 0x020000). Windows: `NdisPhysicalMedium` 9 or a `PhysicalMediaType` of 802.11. So the Realtek WiFi RTL8852BE (`10ec:b852`, on the SNV editing PC and both stream PCs) is no Realtek chip without an entry; naming one fails as no such Realtek NIC.
- **A Realtek NIC without an entry FAILs** ("no standard for this Realtek adapter"). A new chip, or a known chip on a new OS, is measured and added here before it carries production traffic. The RTL8153 has a Windows entry since version 8 (alex-nb); on Linux none is in use, so it has no Linux entry.
- **The negotiated link on Windows** (version 7, #465, 28.11.2026). `*SpeedDuplex` is a setting (0 = auto negotiation); what the link came up at is another thing: resolume-pp's RTL8156B came up at 100 Mbps half duplex after a boot (18.9 % ping loss, dsg's `rx_late` up to 31594 a minute) with `*SpeedDuplex` 0, and the checker passed it. Since version 7 the Windows entries carry `link:speed` and `link:duplex` rows, as the Linux ones do: the PowerShell checker takes them from `Get-NetAdapter` (`LinkSpeed`, e.g. `2.5 Gbps`; `FullDuplex` True/False as `Full`/`Half`) and FAILs a link below the entry's speed or at half duplex. The RTL8156B expects `2.5 Gbps`; the one PCIe entry covers a 2.5 Gbit chip (RTL8125) and a 1 Gbit one (RTL8168), so it takes `2.5 Gbps` or `1 Gbps` (an RTL8125 at 1 Gbps passes it). A Python judge run on Windows facts takes the same keys, plus `link:detected` `no` for an adapter without a link.
- **Profiles:** `normal` (default, every dlink app) and `low_latency` (the iemmixer box, dasio). A value marked `"profile": "low_latency"` (TSO/GSO off on Linux) is checked only with that profile.
- **Setting the values:** on Linux with dstack's setter `nic-standard-apply.py` (version 11; camera-box drops its own), on Windows still the project's own setup (songplayer's `setup-prod-pc.ps1`, dasio's baseline), written from this file. Either way the checker proves it.

## EEE off on every wired NIC (version 3)

The owner, 20.11.2026: EEE enabled on any of our rig devices is a serious failure. So the file has one rule that is not per chip: `eee`. Both checkers run it first, on every wired physical NIC of the PC, before the Realtek entries:

- **Every wired NIC:** any vendor (Realtek, Intel, Aquantia, any), with or without an entry, up, down or disabled, and whatever `-Name` / `IFACE` limits the Realtek check to. A down onboard NIC counts: its EEE is on the moment a cable goes in. Windows: a hardware adapter that is not virtual with medium 802.3 (`NdisPhysicalMedium` 14; Wi-Fi, Bluetooth and the Realtek Virtual Adapter are not checked; one that is Not Present is a SKIP line). Linux: an interface with a device, not wireless, of type 1.
- **Windows:** the keywords `*EEE`, `EEE`, `AdvancedEEE`, `EnableGreenEthernet`, `*EnableGreenEthernet`, `GreenEthernet` and Intel's `EEELinkAdvertisement`, in any case and hidden ones included (`-AllProperties` returns the registry-only keywords the 11.19 RTL8156B driver hides), must be `0`. Any other keyword whose display name says Energy Efficient, Energy-Efficient, EEE or Green Ethernet (an Aquantia or other driver's own keyword: no Windows Aquantia NIC is in the fleet to read its name) is judged by its display value: Disabled/Off passes, Enabled/On fails, anything else is INFO (Realtek's `EEEMaxSupportSpeed`, "1.0 Gbps Full Duplex", is a speed, not a switch). A NIC with no EEE keyword at all is one INFO line: its driver's default holds and Windows shows no state for it.
- **Linux:** `ethtool --show-eee`: only `disabled` and `not supported` pass; `enabled - active` and `enabled - inactive` (on, waiting for the link partner) FAIL. A driver without EEE support (ethtool's "Operation not supported", ixgbe) is `not supported`; no answer at all FAILs.
- **Display strings are English.** The display-name and display-value patterns match the drivers' English strings; a driver showing localised strings on a non-English Windows gives an unlisted keyword no row or an INFO row. Every rig PC read on 20.11.2026 shows English strings.
- **The Realtek entries keep their own EEE values** (`*EEE`, `EEE`, `AdvancedEEE`, `EnableGreenEthernet`, `eee:status`): there they say more than the rule can, the keyword must be written for that chip (`absent` fails, conflict 10), unless its driver has no such keyword (`"absent": "pass"`, the RTL8156B's `EEE`, version 17). So a Realtek NIC with EEE on shows it twice: once under the rule, once under its entry.
- **The line:** a FAIL names the NIC, its driver and the keyword, `FAIL  enp1s0  eee:status  expected=disabled|not supported  actual=enabled - inactive  (driver r8169; ...)` or `FAIL  Ethernet 3  *EEE  expected=0  actual=1 (Enabled)  (driver rtu56cx22x64.sys 1156.22.113.2026; ...)`, then `N wired NIC(s) checked for EEE, F FAIL`. Any FAIL exits 1.
- **Turning it off** is the owning project's setup, persistently (a Windows advanced property; on Linux `ethtool --set-eee <if> eee off` from a boot-time unit or NetworkManager), proved with the checker.

### The fleet's EEE (20.11.2026, read only)

Every reachable rig PC, every wired NIC, read through the fleet MCP (Windows `Get-NetAdapter -Physical` and `Get-NetAdapterAdvancedProperty -AllProperties`, with the adapter's class key in the registry; Linux `ethtool --show-eee` per physical interface). One light read on dsg and FOH. Nothing was changed. iem-snv is sold.

| PC | NIC | Driver | EEE | Owner project |
|---|---|---|---|---|
| resolume-snv | Ethernet 4, RTL8156B USB | `rtucx22x64.sys` 11.19.602.2025 | off (`*EEE`, `EEE`, `AdvancedEEE`, `EnableGreenEthernet` 0, hidden) | songplayer |
| resolume-snv | Ethernet, Intel I225-V (Not Present) | `e2fn.sys` 2.1.5.7 | off in the registry (`*EEE`, `EEE`, `AdvancedEEE`, green 0); the device is not present | songplayer |
| resolume-pp | Ethernet 4, RTL8156B USB | `rtucx22x64.sys` 11.19.602.2025 | off (hidden keywords 0) | songplayer |
| resolume-pp | soundgrid-pcie, RTL8168 PCIe (disabled) | `rt640x64.sys` 10.79.50.1003 | off (Energy-Efficient Ethernet Disabled, Advanced EEE Disabled, Green Ethernet Disabled) | songplayer |
| mbc | Ethernet 3, RTL8156B USB | `rtu56cx22x64.sys` 1156.22.113.2026 | off: `*EEE`, `AdvancedEEE`, `EnableGreenEthernet`, `EnableExtraPowerSaving`, `GigaLite` 0 (dasio peer 25.11 pc-profile; on at the 20.11 read: `*EEE` 1, `EnableGreenEthernet` 1) | dasio |
| dsg | Ethernet (Dante), RTL8168H PCIe | `rt640x64.sys` 10.79.50.1003 | off (`*EEE`, `AdvancedEEE`, green 0) | dasio |
| dsg | soundgrid, RTL8168H PCIe | `rt640x64.sys` 10.79.50.1003 | off | dasio |
| FOH | Ethernet, RTL8125BG PCIe | `rt640x64.sys` 10.79.50.1003 (read 1.12.2026; 10.79.20.1003 until dasio's update of 28.11) | off (`*EEE`, `AdvancedEEE`, green 0) | dasio (fohmixer: its Dante side) |
| stream-snv | rig0, RTL8156B USB | `r8152` | disabled | camera-box |
| stream-snv | enp56s0, RTL8168 PCIe (down) | `r8169` | disabled (1.12.2026; ON, enabled - inactive, at the 20.11 read) | camera-box |
| the PP stream PC | rig0, RTL8156B USB | `r8152` | disabled | camera-box |
| the iemmixer box | enp2s0, RTL8168H PCIe (Dante) | `r8169` | disabled (6.12.2026: EEE advertised for 100baseT/Full only, so not on at 1 Gb/s) | iemmixer |
| the iemmixer box | enp1s0, RTL8168H PCIe (down) | `r8169` | disabled (6.12.2026; ON, enabled - inactive, at the 20.11 read) | iemmixer |
| companion-snv | enp2s0, RTL8168H PCIe | `r8169` | not supported | presenter |
| the PP presenter PC | enp2s0, RTL8168H PCIe | `r8169` | disabled (on until presenter#988 turned it off, 20.11.2026) | presenter |
| the PP presenter PC | enp1s0, RTL8168 PCIe (down) | `r8169` | disabled | presenter |
| the SNV editing PC | enp7s0, Aquantia (`1d6a:04c0`, Dante) | `atlantic` | disabled | camera-box |
| the SNV editing PC | enp2s0, RTL8168 PCIe (down) | `r8169` | disabled (1.12.2026; ON, enabled - inactive, at the 20.11 read) | camera-box |
| the PP editing PC | enp5s0f0, enp5s0f1, Intel 82599 (`8086:10fb`) | `ixgbe` | not supported | camera-box |
| the PP editing PC | enp6s0, RTL8125 PCIe (down) | `r8169` | disabled (30.11.2026; ON, enabled - inactive, at the 20.11 read) | camera-box |
| the PP editing PC | enp7s0, RTL8168 PCIe (down) | `r8169` | disabled (30.11.2026; ON, enabled - inactive, at the 20.11 read) | camera-box |

EEE on, by owner project, to turn off persistently and prove with the checker: **dasio** (mbc's RTL8156B, one of its FAILs since version 1; off since, dasio peer 25.11 pc-profile), **camera-box** (stream-snv's onboard RTL8168, the SNV editing PC's RTL8168, the PP editing PC's RTL8125 and RTL8168: all four down onboard NICs), **iemmixer** (the iemmixer box's second RTL8168H, down). songplayer and presenter pass. The checkers at version 3, run read-only: resolume-snv exit 0 (1 wired NIC, 0 FAIL; the Intel one is Not Present), mbc exit 1 (`*EEE` and `EnableGreenEthernet` FAIL, `EEEMaxSupportSpeed` INFO), the iemmixer box exit 1 (enp1s0), the PP editing PC exit 1 (enp6s0, enp7s0; the ixgbe pair not supported, a PASS).

**The re-scan of 30.11 and 1.12.2026** (read only, every reachable rig PC, #465): no reachable NIC has EEE on. The onboard NICs of stream-snv, the SNV editing PC and the PP editing PC read disabled now; FOH, dsg, mbc, resolume-snv, companion-snv, the PP presenter PC and the PP stream PC read off as before. The PP editing PC's ixgbe pair answers `Operation not supported` (not a proof of off). Not re-read: the iemmixer box and resolume-pp (unreachable through the fleet gateway).

**The last two, 6.12.2026** (read only, #465): the iemmixer box (kernel 7.0.0-38-realtime, rtl8168h-2_0.0.2) reads `EEE status: disabled` on both RTL8168H, the down enp1s0 included, which read on at 20.11; resolume-pp's RTL8156B reads `*EEE`, `EEE`, `AdvancedEEE` and `EnableGreenEthernet` 0 (it came up at 2.5 Gbps full duplex after its 08:55 boot). With them, no rig PC reads EEE on.

## Flow control and power saving off on every wired NIC (version 10)

The owner's rules: power saving off on every wired NIC (7.11.2026, songplayer#285), and one standard for every project, not a setting per project (20.11.2026). SongPlayer's production gate held four more every-NIC keywords in its own list (`ALWAYS`, songplayer#346); on its ask the rule `every_nic` took them into the file (decided 6.12.2026 on #465), so every project reads them here. Both checkers run it right after `eee`, on the same NICs (every wired physical NIC, any vendor, with or without an entry, up, down or disabled, whatever `-Name` / `IFACE` says):

- **Windows:** `*FlowControl`, `EnableExtraPowerSaving` (Idle Power Saving), `GigaLite` (Gigabit Lite) and `*SelectiveSuspend`, in any case and hidden ones included, must be `0` where the driver offers them. A keyword the driver does not offer passes as `(not offered)` (the 11.19 RTL8156B driver hides the power ones, the 1156.22 driver has no `*SelectiveSuspend`); one offered with no value and no display value is INFO `(no value)`. Another vendor's own keyword is found by its display name (Flow Control, Idle Power Saving, Gigabit Lite, Selective Suspend) and judged by its display value: Disabled/Off passes, anything Enabled (`Rx & Tx Enabled`, `Tx Enabled`) or On fails, anything else is INFO (`Selective Suspend Idle Timeout`, a number). The EEE and Green keywords stay in `eee`: no keyword is in both rules.
- **Linux:** `ethtool -a` RX and TX must read `off`; a driver without pause settings (ethtool's `Operation not supported`) is `not supported` and passes; no answer FAILs. The Windows-only power keywords have no Linux row. The pause the NIC **advertises** (`pause:advertised`, the RTL8156B's Linux entry) stays `report` (INFO) until a value is agreed with camera-box (#465's open line).
- **One row per keyword a NIC:** where a Realtek entry judges the same keyword on that NIC in the same run (its `*FlowControl`, `GigaLite`, `pause:rx`, …), the rule leaves it to the entry, whose row says more (`absent` fails there: the keyword must be written for that chip). Since version 12 (dstack #551) the JSON states it too, in `fields.absent`, `fields.every_nic`, `fields.eee` and both rules' `scope`: `every_nic` leaves the entry's keywords to the entry, `eee` judges them beside it (either FAIL fails the NIC), and in both the entry's `absent` decides an absent keyword. A consumer that reads only the file (songplayer's gate) then gives the checkers' verdict. A NIC the Realtek pass does not judge (down without `--all`/`-IncludeDown`, not named, another vendor, no entry) gets the rule's rows. A `report` value or another profile's value in the entry is no judgment, so the rule still judges that keyword.
- **The lines:** `--    every wired NIC: Flow control and power saving off on every wired NIC (every_nic)`, a FAIL naming the NIC, its driver and the keyword (`FAIL  enp38s0  pause:rx  expected=off|not supported  actual=on  (driver igb; ...)`, `FAIL  Ethernet  *FlowControl  expected=0  actual=3 (Rx & Tx Enabled)  (driver e2fn.sys 2.1.5.7; ...)`), then `N wired NIC(s) checked for flow control and power saving, F FAIL`. Any FAIL exits 1. On Windows each NIC's advanced properties are read once for both rules.
- **Not yet scanned on the rig PCs** (version 10 went out without a fleet read): a NIC that still has flow control or a power keyword on now FAILs, and goes to its owner project as the EEE ones did. A Linux driver may default to pause on: Intel's `igb` reads RX on (seen on a dev box, 6.12.2026).
- **An application reads the rule** from the file (`every_nic` beside `eee`), or in Rust from the stack's embedded copy: `dstack::lso::standard::embedded()` gives `eee` and `every_nic` (`WiredRule`: `windows.keywords`, `windows.off`, the display patterns; `linux.keys`, `linux.off`), and `Standard::wired_windows_keywords()` lists both rules' Windows keywords.

**The first `every_nic` scan, 6.12.2026** (read only, one checker run a PC, v0.6.251, #465): **FAIL** on two Linux Dante NICs, both camera-box's: the SNV editing PC's enp7s0 (Aquantia, `atlantic`) and the PP editing PC's enp5s0f0/enp5s0f1 (Intel 82599, `ixgbe`) read `ethtool -a` RX on and TX on (asked to turn off persistently, 6.12.2026). PASS: stream-snv, the PP stream PC, the iemmixer box, companion-snv, the PP presenter PC, mbc, resolume-pp, FOH. Not read: dsg, resolume-snv (off).

### A NIC with no Dante leg (version 11)

Decided 7.12.2026 on camera-box#1577's questions (#465, ROZHODNUTÉ). The Linux pause rows bind **every NIC that carries a Dante leg**: the harm is a stopped Dante send queue (#425: a PAUSE stops the NIC's whole send queue).

- **`--no-dante IFACE`** (repeatable; checker and setter) names a NIC with no Dante leg. There, a pause that would FAIL reads `INFO` while `ethtool -a` reads `Autonegotiate: on` (RX or TX on: negotiated, the link partner decides), in the rule's rows and in the NIC's own Realtek entry's pause rows alike: `INFO  rig0  pause:rx  expected=off|not supported  actual=on  (no Dante leg (--no-dante): ...)`.
- **A forced pause still FAILs** on any NIC (`Autonegotiate: off` with RX or TX on): nothing negotiates it. The SNV and PP editing PCs (atlantic, ixgbe) read exactly that on 7.12.2026; the SNV editing PC's InDroppedDma rose 3272 -> 30178 under load on 24.11 (camera-box#1425, which read no pause itself; the decision on camera-box#1577 takes the same forced pause as in place then) and stopped with the IRQ spread, not with pause: no backpressure benefit seen there.
- **Why the exception:** camera-box#1234 (31.8.2026) measured 8-14x less loss with pause negotiated on the camboxes' segment behind an unmanaged switch, and no cambox carries Dante. A direct CRS310 link still negotiates pause off.
- **A NIC that gets a Dante leg loses the exception** (the intercom design for the camboxes): its pause goes off, and the unmanaged segment then needs its own ports or a managed switch.
- A `--no-dante` name that is no wired NIC of the PC: the checker prints `INFO  --no-dante <name>: no such wired NIC` (the real NIC's pause then FAILs, visibly); the setter FAILs and sets nothing (a typo, or a USB NIC renamed by a re-enumeration, would otherwise turn a negotiated pause off). Windows has no `--no-dante`: its rule is unchanged.

## The rig's 10G NICs (version 14)

camera-box asked on 8.12.2026 (camera-box#1543 issuecomment-7508898179, the ring read issuecomment-7509714349) for entries for the editing PCs' 10G NICs, which are no Realtek chips. Read 8.12 08:3x CET:

| PC | NIC | Driver | Firmware | RX ring (current of max) | Drops |
|---|---|---|---|---|---|
| strih-snv | enp7s0, AQC113 | `atlantic` | 1.5.45 | 2048 of 8184 | `InDroppedDma` 3430; the 06:44:12 Dante burst (160 frames of one flow never reached our socket) while the E2E was starting the JPEG XS senders one after another; 5 JXS inputs lost slices in that second |
| strih-pp | enp5s0f0/f1 | `ixgbe` | 0x000161c1 | 512 of 8192 | f1 `rx_missed_errors` 2145, `rx_dropped` 960 (cumulative counters at the read, no time window established) |

- **Matched by driver** (`"match": {"driver": ["atlantic"]}`, the name of the NIC's sysfs `device/driver`): one entry covers every chip of the driver (AQC107/AQC113; 82599/X540/X550), whatever its PCI id, which nobody read. A USB/PCI id entry still wins over a driver entry. Another vendor's NIC that no entry matches gets the two every-NIC rules only (no FAIL for the missing entry, unlike a Realtek chip).
- **One value each, `ring:rx` = the driver's pre-set maximum** (atlantic 8184, ixgbe 8192), `"status": "open"`, plan: zero `InDroppedDma` / `rx_missed_errors` steps across the E2E JXS-start window and one service. Until then the 8.12 rings FAIL: `FAIL  enp7s0  ring:rx  expected=8184  actual=2048  (open: ...)`. Pause stays the `every_nic` rule's (the entries have no pause row), EEE the `eee` rule's. TX ring, offloads, coalescing and the driver's version and firmware have no standard yet (not judged; the driver row checks the module only).
- **Setting it:** the setter runs `ethtool -G <nic> rx 8184|8192`, only when it differs, with the link-reset `WARN` (`--dry-run` shows the plan). `ethtool -G` restarts the link (an atlantic NIC once took its PC off the network on one, 24.11.2026), and camera-box runs the setter from its install, boot and device-add hooks: moving its pin to this release sets the ring at its next install or device add, so camera-box picks the time by moving the pin, then proves it with the checker.
- **The lines** name both kinds: `--    enp7s0  Aquantia AQC113 (atlantic-linux)`, then `N Realtek or driver-matched NIC(s) checked, F FAIL` (was `N Realtek NIC(s) checked`).

## The Linux setter (version 11)

`tools/linux/nic-standard-apply.py`, beside the checker, sets a Linux PC's NICs to this file (decided 7.12.2026 on camera-box#1577: camera-box drops its own setter and pins the release). It imports the checker, so the wired-NIC walk, the reads, the validation and `--no-dante` are the checker's own. **Fetch both scripts from the same tag or SHA into one folder** (the setter loads `nic-standard-check.py` from its own folder), with the json of that tag.

    sudo python3 -I nic-standard-apply.py --standard <path|url> [--profile low_latency] [--all] [--no-dante IFACE ...] [--dry-run] [IFACE ...]

- **What it sets:** `eee` on every wired NIC (`ethtool --set-eee <nic> eee off`); `every_nic`'s pause on every wired NIC (`ethtool -A <nic> autoneg off rx off tx off`; a `--no-dante` NIC keeps a pause it autonegotiated, a forced one goes off there too); and each matching Linux entry's settable values in the run's profile (a Realtek chip's, or a driver-matched NIC's: the 10G NICs' `ring:rx`, version 14): `ring:rx|tx` (`ethtool -G`), `coalesce:rx-usecs|tx-usecs` (`ethtool -C`), `tunable:rx-copybreak` (`ethtool --set-tunable`, no link restart; asked only of an `r8152`, version 18), the offload features (`ethtool -K`, all in one command when one differs: scatter-gather alone would bring back a GSO that reads `off [requested on]`), `usb:power/control` / `pci:power/control` (the NIC's own sysfs node) and `usbcore:no_lpm` (the `k` flag in usbcore's `quirks` parameter: it acts at the device's next enumeration; a boot keeps it only from the kernel command line `usbcore.quirks=0bda:8156:k`, the project's setup).
- **`--standard` is required** (no default): name the pinned tag's copy, never `main`; a URL must be `https://` (it runs as root; only the given URL's scheme is checked, and raw.githubusercontent.com serves a tag's file without a redirect).
- **Set:** settled and `open` values (an open value is the standard's until its measurement decides). **Never set:** a value with status `report` or of another profile, and every value no tool here sets (link): printed `INFO ... (not set by this tool)` when it differs, as is a failing driver or firmware row. The checker gives the whole verdict. A value the entry allows to be absent (`absent: pass`) and the NIC does not report is left alone.
- **Only what differs** is changed, and every differing value of one ethtool option goes in one command (`ethtool -G <nic> rx 256 tx 256`: one link reset). Each change prints `SET` with its before value, then `DONE` (or `FAIL`) with the value read back after it. A pause change reads back only when RX and TX read off (a driver that negotiates pause on again is a `FAIL`, `--no-dante` or not). **On a NIC with no carrier** (before the set and still at the read-back: `ethtool -A` itself resets a live link, which then still counts as linked) the pause is set all the same, and a read-back that differs prints `INFO ... (applies at link up: ...)` (an unreadable read-back still FAILs), no mismatch, exit 0 (the summary ends `, N applies at link up`; v0.6.255, camera-box#1577: ixgbe shows a set pause only once a link is up); with a link it stays strict. **No `ethtool -C` on a running r8152 link** (it restarts the MAC, #290): such a change is a `FAIL`, not made; an r8152 with no carrier is set.
- **Exit status:** 1 when a read-back differs; when a command or a sysfs write fails (the run stops there, the rest is left undone and counted); when a value to set cannot be read; when its entry names several values (r8152's coalescing, 15 us on Realtek's driver and 15000 ns on the kernel's: never guessed); when a coalescing change would hit a running r8152 link; when a named interface or a Realtek chip has no entry; when a `--no-dante` name is no wired NIC (nothing is set then). 2 when the file cannot be read, `--standard` is missing or is a plain `http://` URL; else 0.
- **`--dry-run`** prints the plan (`PLAN  <nic>  <key>  <before> -> <target>  (<command>)`) and changes nothing. `ethtool -A`, `-G`, `-C` and `--set-eee` can renegotiate or reset the link (an atlantic NIC reset its link for ~8 s on a VLAN add and took its PC off the network on an `ethtool -G`, 24.11.2026; `ethtool -C` restarts a running r8152's MAC, #290): each such change carries a `WARN` line, so the project picks the moment and reads it back.
- **Tests:** `tools/linux/tests/nic_standard_apply_test.py` (and, for the driver-matched entries, `nic_standard_driver_test.py`) on a fake ethtool that keeps each NIC's state and a temporary sysfs tree; CI runs it beside the checker's tests.

## The file's shape

```json
{
  "schema": "dstack-nic-standard/2",
  "version": 5,
  "adapters": [
    {
      "id": "rtl8156b-windows", "chip": "RTL8156B", "os": "windows",
      "match": {"hardware_id": ["USB\\VID_0BDA&PID_8156"]},
      "driver": {
        "allowed": [
          {"file": "rtucx22x64.sys", "min_version": "11.19.602.2025", "evidence": "..."},
          {"file": "rtu56cx22x64.sys", "min_version": "1156.22.113.2026", "evidence": "..."}
        ],
        "bad": [...], "evidence": "..."
      },
      "values": [
        {"key": "PendingTransmits", "name": "Transmit URBs", "expected": "8", "evidence": "..."}
      ]
    }
  ]
}
```

- `match`: Windows by the device's first hardware id (prefix, any case); Linux by the sysfs `usb` or `pci` vendor:product id, or (version 14) by `driver`, the kernel driver names (sysfs `device/driver`), for a NIC of any vendor. An id match wins over another entry's driver match. A Windows entry takes `hardware_id` only.
- `driver`: Windows `allowed` (a list of objects: `file`, an allowed `DriverFileName` matched in any case and named once, with its own optional `min_version` and `evidence`; a driver passes its version row against its own file's minimum), `bad` (a file, or a file and a version, that fails with its evidence); Linux `modules` and an optional `firmware`.
- A value: `key` (the Windows registry keyword; on Linux `feature:<ethtool -k name>`, `ring:rx|tx`, `coalesce:rx-usecs|tx-usecs`, `tunable:rx-copybreak` (`r8152` only), `pause:rx|tx`, `eee:status`, `link:autoneg|speed|duplex`, `usb:power/control`, `pci:power/control`, `usbcore:no_lpm` (the `k` flag of usbcore's `quirks` for this USB id), `firmware`), `expected` (a string, or a list any of which passes), `compare` (`equals`, `bits`: every bit set, `contains`), `absent` (`fail`, or `pass` where a driver without the keyword is fine), `status` (`settled`, `open` with its `plan`, `report`: no value yet, never fails), `profile`, and `evidence`.
- `eee` (one object, not per chip): `windows` (`keywords` that must be in `off`, and `display_name` / `display_off` / `display_on`, regular expressions matched without regard to case), `linux` (`off`: the passing `ethtool --show-eee` states), and its `evidence`. Both checkers refuse a file without it.
- `every_nic` (one object, not per chip, version 10): `eee`'s shape, its `windows` keywords judged where the driver offers them, and `linux` `keys` (the `ethtool -a` rows it judges: `pause:rx`, `pause:tx`, each once) with their passing values in `off`. Both checkers refuse a file without it, or a `keys` entry they cannot read.
- **`evidence`** names a ticket, a measurement or a vendor document. Where nothing measured a value, the standard keeps the value the fleet's working PCs already share and says `none yet: fleet value`. No value is invented.
- **Versioning:** `version` goes up by one with every change of a value, a driver rule or an entry, in the same commit as its evidence. `schema` changes only when the shape changes, and both checkers refuse a schema they do not know. Both checkers validate the file first, with the same case-sensitive rules (Python `validate`, PowerShell `Test-NicStandard`), and exit 2 on a malformed one: an unknown key, a value with no evidence, an open value or driver rule with no plan, a `report` value with an expected value, an unknown status, compare, absent or profile, a repeated key, a non-decimal `bits` value, a Windows driver without `allowed` (or with a file named twice, or an item that is not an object) or a Linux one without `modules`. CI runs both test suites (`linux-tools`, `windows-tools`).

## The standard, version 1

The file holds every value; this is the summary.

| Chip | OS | Driver | Key values |
|---|---|---|---|
| RTL8156B (USB 2.5GbE; covers the RTL8156) | Windows | Realtek's NetAdapterCx `rtu56cx22x64.sys` ≥ 1156.22.113.2026 (version 17, #743: 11.19 loses Dante packets under video load). Bad: Microsoft's inbox `rtucx21x64.sys` (3-URB queue), Realtek's NDIS `rtump64x64.sys` (19 ms DPCs) | Transmit URBs 8 (settled against 32, version 6), Transmit Buffers 64, Receive URBs 64 (version 15), Receive Buffers 16; flow control, EEE, Green Ethernet, Advanced EEE, Idle Power Saving, Gigabit Lite, selective suspend all 0 (`EEE` and `*SelectiveSuspend` may be absent: 1156.22 has neither); PnPCapabilities with 0x08; LSO 0 where present; speed auto; negotiated link 2.5 Gbps full duplex; Priority & VLAN 3; checksum offloads 3 |
| RTL8156B | Linux | `r8152`, in-tree or Realtek's v2.21.4 (**open**, #408) | RX ring 4096; `rx-copybreak` 1600 (version 18: with the driver's 256 a download that a program reads slowly keeps the receive memory, and the card loses everybody's packets, #408; no link restart, set again at every start and replug); rx-usecs the default 15 µs (never changed on a running link); pause off (the negotiated result: with auto-negotiation on r8152's `ethtool -a` shows what was agreed with the partner, so the pause the NIC advertises, `ethtool <if>`'s `Advertised pause frame use`, is printed as `pause:advertised`, `report`, since version 9, until a value is agreed for the stream boxes); EEE off; USB autosuspend off; usbcore NO_LPM quirk (`usbcore.quirks=0bda:8156:k`); TSO/GSO off in the low-latency profile |
| RTL8125 / RTL8168 (PCIe) | Windows | `rt640x64.sys` ≥ 10.79.20.1003, never 10.72.524.2024 (**open**: one version for the family; 10.79 measured clean only with dasio's deferred receive) | interrupt moderation 0; flow control, EEE, green, power saving 0; LSO 0; jumbo 1514; speed auto; negotiated link 2.5 or 1 Gbps full duplex; wake on magic packet and shutdown (S5) wake on LAN 1 (version 11: FOH restarts only by shutdown + WoL, dasio#26, dasio#278), wake on pattern 0; ASPM 0; PnPCapabilities with 0x08. Low-latency profile (dasio's tuning): Receive and Transmit Buffers 4096 (**open** on the RTL8168), RSS 1 with 4 queues |
| RTL8168 (PCIe) | Linux | the kernel's `r8169`, firmware `rtl8168h-2_0.0.2 02/26/15` | rings 256/256; coalescing 0; pause off; EEE off; runtime PM off; TSO/GSO off in the low-latency profile |
| RTL8125 (PCIe), version 4 | Linux | the kernel's `r8169`, firmware `rtl8125b-2_0.0.2 07/13/20` (fleet value) | rings 256/256; pause off; EEE off; offloads on; runtime PM off; TSO/GSO off in the low-latency profile (the RTL8168's measurement, same driver); speed and duplex `report` (no link ever read); no coalescing (r8169 has none for this chip). From the fleet's one Linux RTL8125, the PP editing PC's unused onboard NIC (read 20.11.2026), nothing measured |
| RTL8153 (USB 3 GbE), version 8 | Windows | Realtek's NetAdapterCx `rtu53cx22x64.sys` ≥ 1153.22.113.2026 (the newest Catalog driver; 1153.13.420.2023 before) | Transmit URBs 8, Transmit Buffers 64, Receive URBs 8, Receive Buffers 34; `EnableRxAggregation` 0 (version 16, a hidden keyword); flow control 0; EEE, Green Ethernet, Advanced EEE, Idle Power Saving, idle restriction, adaptive link speed, battery-mode link speed 0; PnPCapabilities with 0x08; LSO 0; jumbo 1514; speed auto; negotiated link 1 Gbps full duplex; Priority & VLAN 3; checksum offloads 3; RSC and wake on magic packet `report`. From the fleet's one RTL8153, alex-nb (dasio#234, read 25.11.2026). **Receive aggregation:** at the driver's default the chip held sparse inbound frames for about 1 ms, so a PTP follower on it ran that far behind; with 0 its packets arrive within 0.1 ms of another PC's, with or without other inbound traffic (#498, 24.12.2026). The silent RX flow used until then is not needed while the value is set. A driver install resets the advanced values to the INF defaults: set the profile again after it |
| Realtek Virtual Adapter (the VLAN leg) | Windows | `RtVlan640.sys` ≥ 10.4.1117.2020 | none (its VLAN ID is per PC); never disable or restart one (#239) |

### Transmit URBs: 8, not 32 (decided 28.11.2026, version 6)

`PendingTransmits` is **8**, settled. The measurement that was open here is closed:

- **Why it was open.** On 20.11 resolume-pp's RTL8156B driver held Dante behind NDI's video bursts in its one send queue: with two NDI receivers Dante waited up to 18.4 ms between NetAdapterCx and the miniport (p99 9.4 ms, capture ndiD, #425). 3 → 8 URBs had already cut dsg's late packets about 100x; the question was whether 32 drains the burst faster.
- **The method** (#425's, `.claude/rules/windows-pcs.md`): `pktmon` on resolume-pp limited to the TCPIP component on the Dante VLAN adapter and the base adapter, the RtVlan, Pacer and NetAdapterCx edges and the `rtucx22x64` miniport (`--comp <ids> --pkt-size 64`), detached captures of 60 s or less whose `finally` stops them and removes the filter; Dante packets timed by their Dante stamp, maxima trusted over counts. A-B-A in one hour, two NDI receivers connected throughout, every capture at 2.5 Gbps full duplex (the NIC had come up at 100 Mbps half duplex after the boot and was restarted once first, #425).
- **The result** (28.11.2026 CET, #465 issuecomment-7239847314), Dante TCPIP → miniport:

| capture | PendingTransmits | n | p50 | p99 | p99.9 | max |
|---|---|---|---|---|---|---|
| ndiE8 (14:05) | 8 | 50699 | 0.027 ms | 0.120 ms | 0.185 ms | 1.349 ms |
| ndiE32 (14:09) | 32 | 28171 | 0.027 ms | 0.114 ms | 0.156 ms | 0.786 ms |
| ndiF8 (14:12) | 8 | 31649 | 0.028 ms | 0.121 ms | 0.188 ms | 3.055 ms |
| ndiD (20.11, before) | 8 | 6328 | 0.045 ms | 9.379 ms | 16.138 ms | 18.350 ms |

- **The decision:** 32 is no better than 8 within the run-to-run spread (E8 against F8), so the standard keeps 8 and no PC changes. The 20.11 wait (p99 9.4 ms) reproduced at neither value: it came with other conditions (a link problem on that NIC, #425, and the PP switch side re-patched since). Bulk traffic on this NIC still reaches Dante's receivers (a paced 40 Mbit/s upload gave ~100 late Dante packets a minute at dsg): that stays #425's question, not a queue value.

## Inventory (20.11.2026, read only)

Every reachable production PC, read through the fleet MCP (`Get-NetAdapter`, `Get-NetAdapterAdvancedProperty -AllProperties`; `ethtool -i/-k/-c/-g/-a/--show-eee`, sysfs). Nothing was changed. iem-snv is sold.

| PC | OS | Realtek NIC in use | Driver | Legs on it | What it holds |
|---|---|---|---|---|---|
| resolume-snv | Windows 11 | RTL8156B USB (REV_31F4) | `rtucx22x64.sys` 11.19.602.2025 | LAN untagged + Dante VLAN (Realtek Virtual Adapter, `RtVlan640.sys` 10.4.1117.2020) | Transmit URBs 8, Transmit Buffers 64, Receive URBs 6, Receive Buffers 16; flow control, EEE, Green, Advanced EEE, Idle Power Saving, Gigabit Lite, selective suspend 0 (hidden keywords: the 11.19 driver does not offer them); PnPCapabilities 24; no LSO keyword |
| resolume-pp | Windows 11 | the same RTL8156B, the same driver and values | `rtucx22x64.sys` 11.19.602.2025 | LAN untagged + Dante VLAN | as resolume-snv. A PCIe RTL8168 (`rt640x64` 10.79.50.1003) is disabled |
| mbc | Windows 11 | RTL8156B USB (REV_31F4) | `rtu56cx22x64.sys` 1156.22.113.2026 (oem69.inf; the standard's one allowed file since version 17) | one leg (Dante untagged) | Transmit URBs 8, Transmit Buffers 64 since 21.11.2026 12:46 CET (dasio#24; 3 / 37 at the 20.11 read); Receive URBs 10, Receive Buffers 32 (20.11 read); EEE, Advanced EEE, Green Ethernet, Idle Power Saving, Gigabit Lite 0 (dasio peer 25.11 pc-profile; on at the 20.11 read); no `EEE` or `*SelectiveSuspend` keyword; LSO 0; RSC on; wake on magic packet on |
| dsg | Windows 11 | RTL8168H PCIe | `rt640x64.sys` 10.79.50.1003 | Dante untagged + LAN VLAN (virtual adapter) | Receive and Transmit Buffers 4096 (the INF's ranges are 32-512 and 32-128); interrupt moderation, flow control, EEE, green, power saving 0; LSO 0; RSS 1, 4 queues; Priority & VLAN 0; CLKREQ 1. A second RTL8168H (`soundgrid`, SoundGrid's leg, disconnected at the read) holds 512 / 128 and Priority & VLAN 3 |
| FOH | Windows 10 | RTL8125BG PCIe | `rt640x64.sys` 10.79.50.1003 (read 1.12.2026; 10.79.20.1003 at this read) | one leg | Receive and Transmit Buffers 4096 (ranges 32-4096, 64-4096); interrupt moderation, flow control, EEE, green, power saving 0; LSO 0; RSS 1, 4 queues; Priority & VLAN 3; CLKREQ 0 |
| stream-snv | Linux | RTL8156B USB (bcdDevice 31.00) | Realtek's out-of-tree `r8152` v2.21.4 | LAN untagged + Dante VLAN | RX ring 4096; rx-usecs 15 (µs); pause off; EEE off; TSO/GSO on; USB autosuspend off; NO_LPM quirk. Its onboard RTL8168 is down |
| the PP stream PC | Linux | RTL8156B USB (bcdDevice 31f4, firmware rtl8156b-2 v3 10/20/23) | the kernel's `r8152` | LAN untagged + Dante VLAN | RX ring 4096; rx-usecs 15000 (ns, the same 15 µs); pause off; EEE off; TSO/GSO on; USB autosuspend off; NO_LPM quirk |
| the iemmixer box (gen3) | Linux, RT kernel | RTL8168H PCIe | `r8169`, firmware rtl8168h-2_0.0.2 | one leg (Dante) | rings 256/256; coalescing 0; pause off; EEE off; **TSO/GSO off**; qdisc prio. A second RTL8168H is down |
| companion-snv | Linux | RTL8168H PCIe | `r8169`, the same firmware | LAN untagged + Dante VLAN | rings 256/256; coalescing 0; pause off; EEE not supported; TSO/GSO on |
| the PP presenter PC | Linux | RTL8168H PCIe | `r8169`, the same firmware | LAN untagged + Dante VLAN | rings 256/256; coalescing 0; pause off; EEE disabled (enabled, inactive, at this read; presenter#988 turned it off on 20.11.2026); TSO/GSO on. A second RTL8168 is down |
| the editing PCs | Linux | none in use | | Dante on Aquantia (`atlantic`) and Intel (`ixgbe`) NICs | their onboard RTL8168H and RTL8125B are down, judged with `--all` (the RTL8125B by entry `rtl8125-linux` since version 4); the SNV one also has a Realtek WiFi RTL8852BE, out of the scan |

Every USB NIC in the fleet but one is an RTL8156B: the 1156.22 driver's INF matches REV_31F4 to its `RTL8156Bx64` section, and Linux's in-tree driver loads `rtl8156b-2` firmware on bcdDevice 31f4. No RTL8156 (non-B) is in use. The exception is alex-nb's RTL8153 (a notebook, read 25.11.2026: entry `rtl8153-windows`, version 8).

Measured against version 1, from these reads: resolume-snv, resolume-pp, dsg's Dante NIC and FOH (low-latency profile, as dasio hosts; dsg's SoundGrid NIC was disconnected, conflict 12), stream-snv, the PP stream PC, companion-snv and the iemmixer box (low-latency profile) pass; **mbc fails 11 values**; **the PP presenter PC fails EEE**.

## Conflicts found

Where PCs or projects disagree today. Each is either decided in the file with its evidence or marked open there.

1. **Settled in version 17 (dstack #743): 1156.22 is the RTL8156B's one driver.** On songs-snv on 1.1.2027 (the same PC and switch port, songs playing) 11.19 lost packets at 5 moments in 18 minutes and at 2 in 32, 1156.22 at 2 in 37, single packets; the switch port dropped none of 82 million audio packets in the two runs on 11.19. Better, not cured. The history: **mbc ran another RTL8156B driver and setup.** Driver settled in version 5: `rtu56cx22x64.sys` from 1156.22.113.2026 is the RTL8156B's second allowed file. dasio measured it at the standard's queue (mbc since 21.11.2026 12:46 CET, PendingTransmits 8 / TransmitBufferLen 64): dcontroller's per-second max arrival lateness 21.11 12:50-14:36 CET read stream-obs <- mbc p50 1125, p99 1729, p999 3041, max 3083 us against a 13041 us latency, 0 over it, and MBC-SNV-dlisten <- mbc p50 854, p99 927, max 1239 us; the same as before at 3 / 37 (p99 1708, max 3270 us), no change beyond noise (dasio#24, comments of 21.11; dasio peer 25.11.2026). The owner's rule is the newest Realtek driver, not an old pin. mbc's EEE values read 0 since (dasio peer 25.11 pc-profile). The checker at version 5 on mbc (read-only, 25.11.2026): driver and version PASS, the EEE rule 0 FAIL, 4 FAIL left: PendingReceives 10 and ReceiveBufferLen 32 (conflict 11), `EEE` and `*SelectiveSuspend` absent (the 1156.22 driver has neither keyword). The 20.11 read, as first found (superseded by the above): `rtu56cx22x64.sys` 1156.22.113.2026 (a newer Cx package) instead of the standard's `rtucx22x64.sys` 11.19.602.2025, with Transmit URBs 3 / Buffers 37 (the 11.19 PCs: 8 / 64), Receive URBs 10 / Buffers 32 (6 / 16), and EEE, Green Ethernet, Idle Power Saving and Gigabit Lite on. The 1156.22 driver was measured only against NDIS (#290), never at 8 / 64 against 11.19. mbc is dasio's PC: dstack does no Windows OS work there, so dasio moves it to the standard, or brings a measurement that puts 1156.22 into the file.
2. **Two rt640x64 versions.** FOH runs 10.79.20.1003, dsg 10.79.50.1003 (dasio#188, the owner's rule on dasio#120: newer drivers are tested and deployed). Both pass `min_version`; one version for the family is the open plan in the file.
3. **The rt640x64 version and dstack's own start line.** The 20-30 ms receive DPC was measured on 10.72 AND 10.79 on FOH's RTL8125, with 10.39.212.2020 clean there (dasio#1, `docs/windows-box.md`). dasio then kept 10.79.20.1003 together with its own deferred receive (`dasio_pacer` RxdEnable: TCP and discovery receive leave the NIC's DPC) and kernel TX, and its baseline records 10.79.20.1003 as best and 10.39 as worse on that path. So 10.79 is clean only on a dasio host. Every rt640x64 PC in the fleet is one, and the file says so; a PC on rt640x64 without dasio's deferred receive is measured before it carries Dante. dstack's start line follows the file (#466, `crates/dstack/src/lso.rs`, the file embedded at build time from `crates/dstack/nic-standard.json`, a copy a test keeps equal to this one): it warns on a bad driver, another file, a version under the minimum or a Realtek adapter without an entry, with the entry's evidence or plan; before #466 it kept its own list, which named 10.79.20.1003 bad and warned on FOH at every start. The checker cannot see dasio's deferred receive: it passes rt640x64 10.79 on any PC, so the "measured first" rule for a non-dasio PC is a process rule, not a check. The standard keeps 10.72.524.2024 bad, which nothing contradicts.
4. **Transmit Buffers in opposite directions on the PCIe Realteks.** dasio's baseline writes 4096 receive and transmit buffers to every rt640x64 Dante NIC; on dsg's RTL8168 that is above the INF's ranges (32-512, 32-128) and what the driver applies is not measured. `docs/windows-box.md` named "Transmit Buffers at the driver's minimum" as FOH's next step, never measured. The standard keeps the fleet's 4096 in the low-latency profile, marked open, with an A/B on dsg as the plan. These and RSS are dasio's tuning, so a normal-profile check skips them; the power, flow-control, offload and interrupt-moderation values hold for every profile (songplayer#285 sets them on every wired NIC).
5. **Priority & VLAN and CLKREQ** differ between dsg and FOH (0 / 3, 1 / 0). No measurement either way: `report`.
6. **Two r8152 drivers on Linux.** stream-snv runs Realtek's v2.21.4, the PP stream PC the kernel's; both lose `rx_missed` bursts next to near-line-rate video. Open in #408. On v2.21.4 stream-snv's OBS device lost nothing for good from 16.12. to the service of 20.12.2026 but one burst on the evening of 18.12. (dcontroller's history: 2 packets recovered by resend during that service); the in-tree driver's count comes from the PP PC's next service. Their `rx-usecs` read 15 and 15000, the same 15 µs in two units: the standard accepts both.
7. **EEE on the PP presenter PC** was enabled (inactive until the partner offers it), off or unsupported everywhere else: FAIL. presenter#988 turned it off (read disabled 20.11.2026). The version 3 rule then found EEE on in five more NICs besides mbc's, all of them down onboard ones no Realtek check looked at ([EEE section](#the-fleets-eee-20112026-read-only)).
8. **TSO/GSO on Linux** are on everywhere but the iemmixer box. `docs/linux-box.md` measured them off on the gen3 RTL8168 for the 250 µs-1 ms profile only; nothing measured them for the normal profile, so the standard checks them only with `--profile low_latency`. The mechanism (one TX ring) applies to the r8152 too.
9. **Two writers with different scopes.** songplayer writes its power-saving values to every wired NIC (songplayer#285) and its RTL8156 queue to a Dante-leg RTL8156; dasio writes its rt640x64 values to the Dante NIC and pins its own driver (`config/baseline-pc-profile.toml`, `[[nic_driver]]`). Both now read this file instead (below).
10. **Hidden keywords** (in the JSON's `fields.absent` since version 13, dstack #551: absent means no value written, a hidden keyword with a written value is there). On the 11.19 driver the power-saving keywords are in the registry but not offered by the driver (songplayer writes them). A value the driver does not declare proves the setting, not the PHY's state (songplayer#337's note); the standard judges the setting, as songplayer's gate does.
11. **The RTL8156B's receive queue: decided, Receive URBs 64** (version 15, dstack #672). Until then the file held the 6 of the 11.19 PCs, which nobody had measured. dasio counted 6 against 64 on mbc in the same evening hours of 22. and 23.12.2026: moments where 3 or more incoming flows lost packets together 24 -> 1, single packets lost from the FOH card's flows 14 -> 0. The PC stops for 1 to 2.3 ms at times; 6 transfers are full after about 0.3 ms, 64 after about 3 ms. 64 is the driver's maximum, adds no delay and takes about 1 MB. Receive Buffers stay 16 (mbc's count ran with it). resolume-snv and resolume-pp still hold 6 and fail the checker until they are set; the value takes effect at the PC's next start.
12. **dsg's SoundGrid NIC.** dsg's second RTL8168H (`soundgrid`) is SoundGrid's leg, not a Dante leg, and was disconnected at the read. When it is up, a whole-PC run checks it too. Read 20.11: its power-saving, flow-control, interrupt-moderation and LSO values match the standard, but its speed is set to 1 Gbit/s full duplex (`*SpeedDuplex` 6, the standard 0), `WolShutdownLinkSpeed` 2 (0) and ARP/NS offload 0 (1), and under the low-latency profile its 512 / 128 buffers fail against the Dante NIC's 4096. Whether a SoundGrid NIC takes the Dante NIC's tuning is dasio's call; until then dasio checks dsg with `-Name` on the Dante NIC.

## The checkers run on real PCs (20.11.2026, read only, the final version 1 file)

resolume-snv, `nic-standard-check.ps1` at version 1 (exit 0; in versions 5 to 16 the driver line read `expected=rtucx22x64.sys|rtu56cx22x64.sys`, since 17 this driver fails):

```
nic-standard v1 (<tmp>\s.json), profile normal
--    Ethernet 4  RTL8156B (rtl8156b-windows)
PASS  Ethernet 4  driver  expected=rtucx22x64.sys  actual=rtucx22x64.sys
PASS  Ethernet 4  driver:version  expected=>=11.19.602.2025  actual=11.19.602.2025
PASS  Ethernet 4  PendingTransmits  expected=8  actual=8
PASS  Ethernet 4  TransmitBufferLen  expected=64  actual=64
PASS  Ethernet 4  PendingReceives  expected=6  actual=6
PASS  Ethernet 4  ReceiveBufferLen  expected=16  actual=16
PASS  Ethernet 4  *FlowControl  expected=0  actual=0
PASS  Ethernet 4  *EEE  expected=0  actual=0
PASS  Ethernet 4  EEE  expected=0  actual=0
PASS  Ethernet 4  AdvancedEEE  expected=0  actual=0
PASS  Ethernet 4  EnableGreenEthernet  expected=0  actual=0
PASS  Ethernet 4  EnableExtraPowerSaving  expected=0  actual=0
PASS  Ethernet 4  GigaLite  expected=0  actual=0
PASS  Ethernet 4  *SelectiveSuspend  expected=0  actual=0
PASS  Ethernet 4  PnPCapabilities  expected=8  actual=24
PASS  Ethernet 4  *InterruptModeration  expected=0  actual=(absent)
PASS  Ethernet 4  *LsoV2IPv4  expected=0  actual=(absent)
PASS  Ethernet 4  *LsoV2IPv6  expected=0  actual=(absent)
PASS  Ethernet 4  *JumboPacket  expected=1514  actual=(absent)
PASS  Ethernet 4  *SpeedDuplex  expected=0  actual=0
PASS  Ethernet 4  *PriorityVLANTag  expected=3  actual=3
PASS  Ethernet 4  *IPChecksumOffloadIPv4  expected=3  actual=3
PASS  Ethernet 4  *TCPChecksumOffloadIPv4  expected=3  actual=3
PASS  Ethernet 4  *UDPChecksumOffloadIPv4  expected=3  actual=3
PASS  Ethernet 4  *TCPChecksumOffloadIPv6  expected=3  actual=3
PASS  Ethernet 4  *UDPChecksumOffloadIPv6  expected=3  actual=3
PASS  Ethernet 4  EnableUSBInterrupt  expected=0  actual=0
INFO  Ethernet 4  *RscIPv4  expected=(no standard yet)  actual=(absent)  (only mbc's 1156.22 driver has it (on); no measurement)
INFO  Ethernet 4  *WakeOnMagicPacket  expected=(no standard yet)  actual=(absent)  (only mbc's 1156.22 driver has it (on); no measurement)
--    Dante70  Realtek Virtual Adapter (realtek-vlan-windows)
PASS  Dante70  driver  expected=RtVlan640.sys  actual=RtVlan640.sys
PASS  Dante70  driver:version  expected=>=10.4.1117.2020  actual=10.4.1117.2020
2 Realtek NIC(s) checked, 0 FAIL
```

mbc, `nic-standard-check.ps1` at version 1 (the 20.11 read), the lines other than PASS (exit 1; long notes cut). Since version 5 its driver passes (`rtu56cx22x64.sys` 1156.22.113.2026 is allowed), and dasio set PendingTransmits 8 / TransmitBufferLen 64 (21.11) and the EEE values to 0 (dasio peer 25.11 pc-profile):

```
--    Ethernet 3  RTL8156B (rtl8156b-windows)
FAIL  Ethernet 3  driver  expected=rtucx22x64.sys  actual=rtu56cx22x64.sys  (Realtek's NetAdapterCx driver 11.19.602.2025 carries the transmit-queue keywords ...)
FAIL  Ethernet 3  PendingTransmits  expected=8  actual=3  (open: 8 vs 32 on resolume-pp with two NDI receivers, by #425's ndiD capture ...)
FAIL  Ethernet 3  TransmitBufferLen  expected=64  actual=37  (with PendingTransmits: the same A/B (songplayer#255/#285, dstack #425))
FAIL  Ethernet 3  PendingReceives  expected=6  actual=10  (none yet: fleet value)
FAIL  Ethernet 3  ReceiveBufferLen  expected=16  actual=32  (none yet: fleet value)
FAIL  Ethernet 3  *EEE  expected=0  actual=1  (power saving off on every wired NIC (owner 7.11.2026, songplayer#285); docs/two-networks.md)
FAIL  Ethernet 3  EEE  expected=0  actual=(absent)  (songplayer#285)
FAIL  Ethernet 3  EnableGreenEthernet  expected=0  actual=1  (songplayer#285; docs/two-networks.md)
FAIL  Ethernet 3  EnableExtraPowerSaving  expected=0  actual=1  (songplayer#285)
FAIL  Ethernet 3  GigaLite  expected=0  actual=1  (songplayer#285)
FAIL  Ethernet 3  *SelectiveSuspend  expected=0  actual=(absent)  (songplayer#285; docs/two-networks.md)
INFO  Ethernet 3  *RscIPv4  expected=(no standard yet)  actual=1  (only mbc's 1156.22 driver has it (on); no measurement)
INFO  Ethernet 3  *WakeOnMagicPacket  expected=(no standard yet)  actual=1  (only mbc's 1156.22 driver has it (on); no measurement)
1 Realtek NIC(s) checked, 11 FAIL
```

stream-snv, `nic-standard-check.py` (exit 0):

```
nic-standard v1 (<tmp>/s.json), profile normal
SKIP  enp56s0  pci 10ec:8168 is down
--    rig0  RTL8156B (rtl8156b-linux)
PASS  rig0  driver  expected=r8152  actual=r8152
INFO  rig0  driver:version  expected=(no standard yet)  actual=v2.21.4 (2025/10/28)  (open: dstack #408: the in-tree r8152 against v2.21.4 on the PP stream PC under the same JPEG XS load, rx_missed steps over a working day)
PASS  rig0  ring:rx  expected=4096  actual=4096
PASS  rig0  coalesce:rx-usecs  expected=15|15000  actual=15
PASS  rig0  pause:rx  expected=off  actual=off
PASS  rig0  pause:tx  expected=off  actual=off
PASS  rig0  eee:status  expected=disabled|not supported  actual=disabled
SKIP  rig0  feature:tcp-segmentation-offload  expected=off  actual=on  (low_latency profile only)
SKIP  rig0  feature:generic-segmentation-offload  expected=off  actual=on  (low_latency profile only)
PASS  rig0  feature:rx-checksumming  expected=on  actual=on
PASS  rig0  feature:tx-checksumming  expected=on  actual=on
PASS  rig0  feature:scatter-gather  expected=on  actual=on
PASS  rig0  feature:generic-receive-offload  expected=on  actual=on
PASS  rig0  feature:rx-vlan-offload  expected=on  actual=on
PASS  rig0  feature:tx-vlan-offload  expected=on  actual=on
PASS  rig0  link:autoneg  expected=on  actual=on
PASS  rig0  link:speed  expected=2500Mb/s  actual=2500Mb/s
PASS  rig0  link:duplex  expected=Full  actual=Full
PASS  rig0  usb:power/control  expected=on  actual=on
PASS  rig0  usbcore:no_lpm  expected=on  actual=on
INFO  rig0  firmware  expected=(no standard yet)  actual=  (the in-tree driver names rtl8156b-2 v3 10/20/23, v2.21.4 names none)
1 Realtek NIC(s) checked, 0 FAIL
```

The PP presenter PC, `nic-standard-check.py`, the lines other than PASS (exit 1):

```
SKIP  enp1s0  pci 10ec:8168 is down
--    enp2s0  RTL8168 (rtl8168-linux)
INFO  enp2s0  driver:version  expected=(no standard yet)  actual=7.0.0-38-generic  (...)
FAIL  enp2s0  eee:status  expected=disabled|not supported  actual=enabled  (power saving off on every wired NIC (owner 7.11.2026, songplayer#285); ...)
SKIP  enp2s0  feature:tcp-segmentation-offload  expected=off  actual=on  (low_latency profile only)
SKIP  enp2s0  feature:generic-segmentation-offload  expected=off  actual=on  (low_latency profile only)
1 Realtek NIC(s) checked, 1 FAIL
```

The iemmixer box with `--profile low_latency`: 1 NIC checked, 0 FAIL (TSO and GSO off pass).

## The checker fixes (version 4, 20.11.2026, read only)

camera-box's `nic-standard-check.py --all` runs on its four PCs (20.11) failed beyond EEE on three checker gaps: a cable-less NIC's speed and duplex ("Unknown!"), the Realtek WiFi as a Realtek chip without an entry, and the PP editing PC's RTL8125 without an entry. After the fixes, run read-only with `--all`:

- **the PP editing PC** (`strih-pp`): exit 0. enp6s0 (RTL8125, entry `rtl8125-linux`) and enp7s0 (RTL8168): every value PASS, `link:speed`/`link:duplex` INFO `no link`, TSO/GSO SKIP (low-latency profile); EEE on the four wired NICs 0 FAIL (the ixgbe pair `not supported`).
- **stream-snv**: no FAIL from a missing link or a wireless NIC: enp56s0 (RTL8168, no cable) passes with speed/duplex `no link`, the Intel WiFi `wlo1` is not scanned. Exit 1 only on rig0's EEE: `enabled - inactive` again after a USB reset re-enumerated rig0 at 23:16 (kernel log: `reset SuperSpeed USB device`, then `renamed from eth0`), so camera-box's EEE-off does not survive a re-enumeration of the USB NIC (camera-box's setup to make persistent).
- **resolume-snv**, `nic-standard-check.ps1 -IncludeDown`: exit 0 (its Wi-Fi is Not Present; its Ethernet 4 has a link, no `link` line).

## The consuming projects

Each reads the file at its pinned dstack tag (or calls the checker) instead of its own constants, and keeps setting the values in its own setup.

| Project | Its PCs here | What it changes |
|---|---|---|
| songplayer | songs-snv, resolume-pp | `RTL8156_VALUES`, `ALWAYS`, `WHERE_PRESENT` and the driver gate (`prod_env_audio_wired.rs`, `setup-prod-pc.ps1`) read entry `rtl8156b-windows`. Since version 17 the gate names 1156.22 (songs-snv has it); resolume-pp runs 11.19 and fails until it gets the package. PP's `PendingTransmits` 32 experiment stays cancelled; 8 vs 32 is decided: 8 (version 6). |
| dasio | FOH, dsg, mbc | the baseline's rt640x64 keys and `[[nic_driver]]` pin read entry `rtl8125-rtl8168-windows`; mbc's absent `EEE` and `*SelectiveSuspend` pass since version 17, and it runs Receive URBs 64 since 22.12.2026 (conflicts 1 and 11); FOH and dsg on one driver version (conflict 2); the RTL8168 buffers' A/B (conflict 4). |
| camera-box | stream-snv, the PP stream PC (obs runs there) | its r8152 ring, coalescing and USB quirk settings read entry `rtl8156b-linux`; both pass; the driver choice stays #408. |
| presenter | companion-snv, the PP presenter PC | its setup reads entry `rtl8168-linux`; the PP presenter PC fails EEE (on). |
| iemmixer | the iemmixer box | its NIC checks call the checker with `--profile low_latency`; it passes. |
| wall-bridge, intercom, obs, fohmixer | no Realtek PC of their own in the inventory | any PC they set up runs the checker; a Realtek chip without an entry fails until dstack measures and adds it. |

## Changing the standard

1. A measurement on a PC (or a ticket's evidence) shows a better value or driver.
2. The value goes into `docs/nic-standard.json` with that evidence, `version` + 1, in one dstack commit; both checkers' tests stay green.
3. The release notes name the change; the consumers move with the weekly consumer sync (`.claude/rules/release.md`) and their setups write the new value, proved by the checker.
