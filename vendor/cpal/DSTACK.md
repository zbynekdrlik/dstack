# cpal 0.18.2, vendored by dstack

Upstream: https://crates.io/crates/cpal/0.18.2 (Apache-2.0, see LICENSE), copied unchanged except:

- `src/host/alsa/mod.rs`: an ALSA stream never asks the driver for a link-synchronized audio timestamp. The `AudioLink` timestamp mode is removed: `timestamp_mode_of` gives the creation instant without hardware timestamps, else the system clock (the DMA interrupt's `htstamp`), and `audio_ts_type_of` makes every status ask the compat type; `dstack_tests` checks both. Upstream took `AudioLink` wherever the hardware advertised it and then built every status with `AudioTstampType::LinkSynchronized`, once a period. On an Intel HDA of a Gemini Lake media box the cross-timestamp timed out and the kernel logged `snd_hda_intel ... GTSCC capture Timedout!` 357,587 times in 8 minutes while dlisten played there (dstack #539, 15.12.2026). Who reads the callback timestamps: dlisten no; dsend's Linux capture feeds `info.timestamp().capture` to its gap watch, which now gets the DMA interrupt's time instead of the link time: only its logged discontinuity estimate follows that interrupt's timing (dlisten's callback ignores the timestamp: `crates/dlisten/src/audio.rs`, `move |data, _|`).
- `Cargo.toml`: the `[[example]]` entries and the dev-dependencies removed, and `examples/` and the crate's own `Cargo.lock` deleted, so the workspace can run `cargo test -p cpal --lib dstack_tests` (CI's test job, Linux).

The workspace takes it through `[patch.crates-io]`. That patch applies to dstack's own builds only (dlisten, dsend, dtray, ...): an application that depends on `dstack-endpoint` by git builds upstream cpal unless its own workspace patches cpal the same way.

Moving to a newer cpal: re-apply the first change to its ALSA host, or drop this copy once upstream lets a caller choose the timestamp type.
