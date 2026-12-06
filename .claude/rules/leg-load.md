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
- **Windows parent = the physical `GetIfTable2` row** (HardwareInterface, ConnectorPresent, not FilterInterface) with the leg's MAC and another index. NDIS filter rows and the other VLAN adapter (the LAN VLAN of a one-NIC PC) share the MAC, so HardwareInterface alone picks wrong. Not yet read on a field PC (6.12.2026; a `- [ ]` field-check line on #425): a Realtek VLAN adapter's MAC changes on a USB replug, and if it ever differs from the base adapter's, no parent is found and the device logs "the Dante leg is the NIC itself" (no warning, never a false one). Check that INFO line on the first Windows PC that runs v0.6.248.
- **Never `ethtool -S`** for it: on r8152 each read is a USB control transfer on the same NIC.
- **A stub for an OS dstack does not build** (`#[cfg(not(any(linux, windows)))]`) is never compiled on the mutation gate's Linux, so its mutants build and survive: exclude the stub's mutant by name in `.cargo/mutants.toml` (as `traffic.rs.*nic_sent_bytes`).
- **New status keys that exist only after a window** stay absent until then: the exact status-string tests (`a_fresh_device_s_status_is_its_name_and_numbers`) keep passing, and one test sets the figures and checks the keys and `WORDS`.
