// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack's integration tests as one program (dstack #654): each file is a
//! module here, so the crate is linked once. The tests that meet over a
//! port, the mDNS socket or the CPU take [`one_device::hold`]; a test that
//! needs a process of its own stays a file beside this folder, its reason
//! in its first line. Every device here runs the low-latency timing profile
//! (the default; one per process).

#[cfg(any(target_os = "linux", windows))]
mod bridge_figures;
#[cfg(any(target_os = "linux", windows))]
mod clock_figures;
/// The independent walkers, shared by path with the unit tests of `info`.
#[cfg(any(target_os = "linux", windows))]
mod conformance {
    pub(crate) mod bridge_figures;
    pub(crate) mod clock_figures;
    pub(crate) mod loss_figures;
    pub(crate) mod sub_changes;
    pub(crate) mod walk;
}
mod dante_leg;
#[cfg(any(target_os = "linux", windows))]
mod heartbeat_walk;
mod leg_allow_linux;
#[cfg(any(target_os = "linux", windows))]
mod loopback;
#[cfg(any(target_os = "linux", windows))]
mod loss_figures;
#[cfg(target_os = "linux")]
mod mdns_answer_only;
#[cfg(target_os = "linux")]
mod mdns_reply_source;
mod one_device;
mod recv_under_load;
mod rx_stall;
#[cfg(windows)]
mod starved;
#[cfg(any(target_os = "linux", windows))]
mod sub_changes;
#[cfg(any(target_os = "linux", windows))]
mod system_clock;
