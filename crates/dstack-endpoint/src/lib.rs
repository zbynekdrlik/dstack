// SPDX-License-Identifier: MIT OR Apache-2.0

//! A PC's audio endpoint (an output device: speakers, a monitor's audio, a
//! sound card) bridged to a dlink device: what dlisten (Dante into an
//! output, dstack #139) and dsend (an output's sound into Dante, dstack
//! #164) share, so the two directions run one ASRC path, never two copies.
//!
//! The root problem is two clocks: Dante media runs on PTP, the endpoint on
//! its own crystal, often at another rate. One side writes a lock-free
//! [`fifo::Fifo`] on its clock; the other pulls through the
//! [`player::Player`] on its own: `dstack-resample`'s drifting converter,
//! its ratio steered by the ASRC controller on the FIFO's depth at the
//! device's app buffer (dstack #247: [`cli::WASAPI_PERIOD_NS`] and one pump
//! block, about 11.3 ms at 96 kHz, or `--app-buffer-ms`). In dlisten the network writes and the
//! output callback pulls; in dsend the endpoint's loopback capture writes
//! and the device's pump pulls. The FIFO, the player and the map are
//! dlink's [`dlink::bridge`] (dstack #241), re-exported here at their old
//! paths.
//!
//! - [`map`]: the producer's channels on the consumer's (L/R, mono on both).
//! - [`outputs`] and [`settings`]: the endpoint's choice (`--output`, the
//!   one dtray's menu saved, the default) and the file that keeps it.
//! - [`status`]: the shared parts of the app status dtray shows and of its
//!   `app output <n>` command.
//! - [`contract`]: the rig-service contract's HTTP API (dstack #602), and
//!   [`dmdns`]: the PC's mDNS hub's status on it (dstack #612; the `dmdns`
//!   binary is this crate's, since the hub's own crate cannot use the
//!   contract).
//! - [`cli`]: the command line's shared parts (ports, the default name, the
//!   state file's folder).
//! - [`stream`]: whether a stream's error needs the endpoint opened again.
//! - [`callback`]: the priority of a sound card's callback thread (#737).
//! - [`alert`]: where a failure the user must see goes (Windows).
//! - [`logfile`] (dstack's, through dlink): the run's log file, the run
//!   before kept as `<name>.log.1` (dstack #470).
//! - [`alsa_quiet`]: alsa-lib's own messages dropped while the output
//!   list is read (Linux).
//! - [`endpoints`], [`host`] and `win` (Windows only): thin glue (cpal's
//!   device list, the PC's name and routed address, the log, Ctrl+C, the
//!   console and the error box), run by the binaries.

pub mod alert;
pub mod alsa_quiet;
pub mod callback;
pub mod cli;
pub mod contract;
pub mod dmdns;
pub mod endpoints;
pub mod host;
/// The run's log file, now dstack's (`dstack::logfile`, re-exported by
/// dlink: dtray's tray, dstack #571, and dmdns's Windows service, dstack
/// #612, write theirs the same way); kept here by name.
pub use dlink::logfile;
pub mod outputs;
pub mod settings;
/// The control-port slots, now dlink's (`dlink::slots`, so an app
/// without cpal takes them too, songplayer#324); kept here by name.
pub use dlink::slots;
pub mod status;
pub mod stream;
#[cfg(windows)]
pub mod win;

// The bridge moved to dlink (dstack #241), so an app embeds it without
// this crate's cpal, tokio and log setup; its paths here stay.
pub use dlink::bridge::{fifo, map, player};
