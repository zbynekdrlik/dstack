---
paths:
  - "crates/dstack/src/host/leg_load.rs"
  - "crates/dstack/src/host/leg_load/**"
  - "crates/dstack/src/traffic.rs"
  - "crates/dstack/src/traffic/**"
---

# The NIC watches: the leg's parent NIC (leg_load) and the TX traffic watch

- **Two watches, two counters** (#425): `traffic::TrafficWatch` (#1, #203) reads the LEG's own `tx_bytes`, so on a Dante VLAN it never sees the video on the same NIC. `host::leg_load` reads the leg AND its parent NIC once a minute and judges the NIC's less the leg's. Both run on `daemon::media::Driver::tick` (the control tick), never on a media thread.
- **Linux parent = the leg's ONE `lower_<nic>`** in `/sys/class/net/<leg>/`. A bridge lists its ports as `lower_*` too (dev1: `docker0` -> `lower_veth...`), so a leg with a `bridge/` folder or several lowers is "the leg is the NIC". Test with a temp-dir fake of the root (`read_sys(root, leg)`); `read(127.0.0.1)` maps to `lo` on any Linux runner.
- **Windows parent = the first physical row down the interface stack** (`GetIfStackTable`'s higher -> lower pairs, walked one unique lower at a time from the leg; physical = HardwareInterface, ConnectorPresent, not FilterInterface), falling back to the physical row with the leg's MAC (`parent_row`) when the walk ends on none. Read on the field (resolume-snv, 10.12.2026, #425): the Realtek VLAN adapter `Dante70` (HardwareInterface false) has a MAC of its OWN (06-0A-F7-C5-DF-69 on the USB NIC's 6C-1F-F7-C5-DF-69: the first two bytes differ), so the MAC pick alone found no parent and the device logged "the Dante leg is the NIC itself"; the stack is 11 -> 26 -> 25 -> 24 -> 23 -> 14 (four filter rows between). To read a PC's pick read-only: a throwaway probe calling `dstack::host::leg_load::read(<Dante address>)`, cross-built for x86_64-pc-windows-gnu, stripped, fetched over the LAN from a `python3 -m http.server` on dev1 bound to its LAN address (a `share` URL sits behind Cloudflare Access: a download gets its login page), sha256 checked, deleted after. Stop that server with `kill $(pgrep -f 'http.server 1873[1]')`: a plain `pkill -f` pattern matches the calling shell and kills it.
- **Never `ethtool -S`** for it: on r8152 each read is a USB control transfer on the same NIC.
- **A stub for an OS dstack does not build** (`#[cfg(not(any(linux, windows)))]`) is never compiled on the mutation gate's Linux, so its mutants build and survive: exclude the stub's mutant by name in `.cargo/mutants.toml` (as `traffic.rs.*nic_sent_bytes`).
- **New status keys that exist only after a window** stay absent until then: the exact status-string tests (`a_fresh_device_s_status_is_its_name_and_numbers`) keep passing, and one test sets the figures and checks the keys and `WORDS`.
