---
paths:
  - "crates/dstack/src/discover.rs"
  - "crates/dstack/src/discover/**"
  - "crates/dstack/src/subscribe/instance.rs"
---

# Discovery (`dstack::discover`)

- **The list is one entry per name, the answers one per device** (#527). `Devices` keys by the lower-case name and takes each service's field from whichever record came last, so two devices of one name are one mixed `Device`; keep it that way for its consumers (dtray, traffic, ctl). Anything per device reads `discover::answers`, keyed by the datagram's SOURCE, the name (an mDNS conflict's ` (N)` off) and the instance, each record keeping every CMC id it gave. Every datagram discovery reads reaches it with its source: the sweeper and group sockets (`reads::drain`), the daemon's tap (`Datagram.from`) and the records' queries (`Instances::start_heard`, called after the table took the answer).
- **A dstack device's CMC id carries its address** (`cmc::device_id(ip, process)`): an address change changes the id. So "two ids under one name" is no duplicate by itself; `same_names` also needs both fresh (120 s) and heard side by side for `SIDE_BY_SIDE_NS` (30 s). Test a new duplicate rule against all three no-warning cases (several addresses with one id, an address change, several devices from one source) on fake times, with `announce::responder::answers` building the datagrams.
- **Pruning is destructive:** `Answers::answers`/`same_names` forget what is older than 120 s at the `now` they are given, so a test cannot ask an earlier time after a later one (#527's first draft asked 180 s after asking 300 s).
- **A second source in a live test:** bind a sender on 127.0.0.2 and send its answers to the group listener stand-in; sources are keyed by IP, so two sockets on 127.0.0.1 are one source.
- **A device state a controller alarms on rides as an ARC TXT key** (#609, v0.6.298: `dstack_old_client`, `dstack_leg_filter`, `dstack_mdns`). One place decides them all: `announce::states::States`, normalised at `States::new` to "worth an alarm or absent", so two equal `States` are an equal TXT and `daemon::serve`'s tick re-announces only on a real change (compare the `States`, never the raw sources: a `filtered` leg checked for the first time must announce nothing). A reader gets a typed accessor on `discover::Device` (`leg_filter`, `mdns_via`, via the state's `from_word`), as `status_port` reads `dstack_ctl`. A new key: its word function + `States` field + `txt()` order, the accessor, the daemon test counting ARC registrations per change (`daemon/tests/net_states.rs`), and the CHANGELOG line naming the key. Both registry paths take a changed TXT: the process's daemon replaces the record, and the hub re-registers a name its own link holds (`Claim::Taken`).
