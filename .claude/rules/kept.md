---
paths:
  - "crates/dlink/src/kept.rs"
  - "crates/dlink/src/kept/**"
  - "crates/dstack/src/daemon/place.rs"
  - "crates/dlink/src/slots.rs"
---

# A kept dlink device (dlink::Kept, #537)

- **Who waits for the place:** `Link::start*` fail at once on a place not there (#230: a blocking start hung songplayer's and the intercom's own retry); `Link::start_until` blocks its caller; `Kept::spawn` returns at once and waits, starts and starts again on its own `dlink-kept` thread. An app whose start runs on a thread it may not block (OBS's source creation) uses `Kept`. Never make `Link::start` wait again.
- **What restarts the device:** an end by itself (`Link::ended`) or ANOTHER IPv4 address on the interface. An address only gone and back is the running device's own watches' (`.claude/rules/multicast.md`): `Kept` never stops a device for it.
- **One lock for the device and its state** (`Shared::inner`): an app that sees the device sees it running, and no second lock can be taken in the other order (the first draft had two, state then device, while `with` held the device and could read the state: a review found the inversion). `with` holds it while the app's closure runs: the closure never calls the `Kept`'s methods. The app's stop is checked before a start and after it (a start takes seconds), and a start closure that panics is a failed start (`catch_unwind`), so the keeper never dies with the app's code.
- **Tests:** the decisions run on `Keeper<Fake>` (the crate-private generic behind `Kept`) with a fake `Look` and ms periods (`FAST`), waiting on counts the keeper moved (looks, starts, stops), never a fixed sleep; every stop goes through `stop_within` (a keeper that misses its stop then FAILS in 10 s instead of timing the mutant out). The keeper logs to its spawner's subscriber (`dispatcher::get_default` carried into the thread), so a test captures its lines with `subscriber::with_default` around the spawn (`Lines`, plus the once-set global `undecided`, as dstack's `test_log`); the log choices are pure (`wait_note`, `Seen::look`). The real `Link` runs only in `tests/it/kept.rs` (an integration test: it binds the Dante ports on 127.0.0.1, which parallel mutant jobs would share); `Kept::` and `impl Device for Link` are excluded in `.cargo/mutants.toml` as glue. A RED for a new type: commit the tests with a stub whose thread only waits for the stop, so they compile and fail at run time.
- **Logging:** every line starts `dlink kept:` and names the kind of place only (P6), as `daemon::place`'s waits; a repeating line (the wait, a failed start) is logged at its first and once a minute (`per_minute`), a look error once per streak.
- **Control ports** (`dlink::slots`, #713, v1.5.0): `pick` keeps the slot in `<state>.slot` and takes it again; given ports are never written there. A set learned while a fixed device was away heals at the first start that finds it taken. The very first start of a new app still goes by order: give it a slot by hand on a PC with fixed devices.
