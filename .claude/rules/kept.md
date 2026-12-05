---
paths:
  - "crates/dlink/src/kept.rs"
  - "crates/dlink/src/kept/**"
  - "crates/dstack/src/daemon/place.rs"
---

# A kept dlink device (dlink::Kept, #537)

- **Who waits for the place:** `Link::start*` fail at once on a place not there (#230: a blocking start hung songplayer's and the intercom's own retry); `Link::start_until` blocks its caller; `Kept::spawn` returns at once and waits, starts and starts again on its own `dlink-kept` thread. An app whose start runs on a thread it may not block (OBS's source creation) uses `Kept`. Never make `Link::start` wait again.
- **What restarts the device:** an end by itself (`Link::ended`) or ANOTHER IPv4 address on the interface. An address only gone and back is the running device's own watches' (`.claude/rules/multicast.md`): `Kept` never stops a device for it.
- **Lock order is state, then device.** The start stores the device and moves the state to Running under the state's lock, so an app that sees one sees the other (`with` then `state`, or the reverse). A test that waited for `with(..).is_some()` and then read `Running` raced before that.
- **Tests:** the decisions run on `Keeper<Fake>` (the crate-private generic behind `Kept`) with a fake `Look` and ms periods (`FAST`), waiting on counts the keeper moved (looks, starts, stops), never a fixed sleep; one real `Link` on the test run's loopback place proves the wiring. A RED for a new type: commit the tests with a stub whose thread only waits for the stop, so they compile and fail at run time.
- **Logging:** every line starts `dlink kept:` and names the kind of place only (P6), as `daemon::place`'s waits; a repeating line (the wait, a failed start) is logged at its first and once a minute (`per_minute`), a look error once per streak.
