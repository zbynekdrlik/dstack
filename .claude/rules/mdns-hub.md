---
paths:
  - "crates/dstack/src/announce/link.rs"
  - "crates/dstack/src/announce/link/**"
  - "crates/dstack/src/bin/dmdns.rs"
  - "crates/dstack/tests/mdns_service.rs"
---

# The PC's mDNS hub (`dmdns`, `announce::link`, #612)

- **What moves and what stays** (owner 15.12.2026, #609): only the Dante mDNS moves to the one `dmdns` process per PC; audio, ARC, CMC, flows and info stay in each app's process. The hub runs the same `announce::mdns::Mdns` a device process ran (one per address, bound on Windows, reopen watch); a device links to it over loopback TCP 127.0.0.1:18699 (`link::PORT`), one link per process and address (`Link::shared`).
- **No hub = today's behaviour, never silent**: the device's start tries the hub once (`host::mdns_side`, 200 ms + 1 s); without it, its own daemon, `mdns_via: process` and a WARN once a minute (`ViaWatch`, ticked from `Driver::tick`). A linked device never opens a daemon mid-run (two answerers of one name must not overlap); it reconnects every second (`service_down` meanwhile).
- **Tests on loopback**: the hub's and the link's unit tests (`announce/link/tests/{hub,link}.rs`) run the process's daemon on 127.0.0.1, so they take `announce::mdns::tests::ONE_DAEMON` and sit in nextest's `mdns-bound` group (`.config/nextest.toml`). A test that counts the daemon's `register`/`unregister` metrics HOLDS `Mdns::shared(LO)` from its start: the hub's daemon ends with its last link, and a later `Mdns::shared` opens a NEW daemon whose counts start at 0 (the first draft's 8 failures).
- **The whole device** (`tests/mdns_service.rs`): `dmdns` is `CARGO_BIN_EXE_dmdns` on a test port, the device `Prepared::link_to(port)`; a test run names its hub or tries none, so a `dmdns` on a dev box never takes a test's records. Killing the child is the crash case (no goodbyes); a second `dmdns` on the same port is the restart (the link comes back by itself within ~1 s).
- **The frames** (`wire.rs`): length-prefixed, versioned (`PROTO`); a reader keeps partial frames across read timeouts (`Frames::push`/`take`), never a `read_exact` under a timeout. A record of a type other than our four `_netaudio-*` ends the link (the hub must never announce what an app asks: that is the bypass the firewall rule closes).
- **Names across links** (`hub::Owners`, #612's review): a name another APP's link holds is refused; a newer link of the SAME app and address takes it over (a device reconnects within 1 s, maybe before the hub's thread closed its old link), and the old link's end or withdrawal then takes nothing of it. A test of the race registers on a second raw link of the same app before closing the first (`tests/hub.rs`).
- **Mixed on one Windows PC** (multicast.md: Windows hands a unicast to the FIRST socket bound to `<address>:5353`): an app still in process mode (started before `dmdns`) holds `<address>:5353` before the hub, so unicast queries to the address reach only it and the linked devices are not answered by unicast. Roll out by restarting every dstack app on the PC after `dmdns` runs, and read `mdns_via` of each.
- **Not through the hub yet**: the devices' lookups (`subscribe::instance`, discovery's sweeps) still leave from the app's ephemeral port, so the Dante-leg group keeps 5353 open until #612's query relay ships; never change `tools/windows/dante-leg.ps1`'s 5353 rules before consumers report `mdns_via: service` on a release with that relay.
