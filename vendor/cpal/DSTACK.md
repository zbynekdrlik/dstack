# cpal 0.18.2, vendored by dstack

Upstream: https://crates.io/crates/cpal/0.18.2 (Apache-2.0, see LICENSE), copied unchanged except:

- `src/host/alsa/mod.rs`: an ALSA stream never asks the driver for a link-synchronized audio timestamp. The choice moved into `timestamp_mode_of` (tested in `dstack_tests`): no hardware timestamps gives the creation instant, everything else the system clock (the unused `AudioLink` variant is `#[allow(dead_code)]`). Upstream took `AudioLink` wherever the hardware advertised it and then built every status with `AudioTstampType::LinkSynchronized`, once a period. On an Intel HDA of a Gemini Lake media box the cross-timestamp timed out and the kernel logged `snd_hda_intel ... GTSCC capture Timedout!` 357,587 times in 8 minutes while dlisten played there (dstack #539, 15.12.2026). dstack never reads the stream's callback timestamps (dlisten's callback ignores them), so nothing is lost.
- `Cargo.toml`: the `[[example]]` entries and the dev-dependencies removed, and `examples/` and the crate's own `Cargo.lock` deleted, so the workspace can run `cargo test -p cpal --lib dstack_tests` (CI's test job, Linux).

The workspace takes it through `[patch.crates-io]`. That patch applies to dstack's own builds only (dlisten, dsend, dtray, ...): an application that depends on `dstack-endpoint` by git builds upstream cpal unless its own workspace patches cpal the same way.

Moving to a newer cpal: re-apply the first change to its ALSA host, or drop this copy once upstream lets a caller choose the timestamp type.
