// SPDX-License-Identifier: MIT OR Apache-2.0

//! Resend on request (dstack #524, the owner's approval of 8.12.2026): a
//! dstack receiver asks a dstack transmitter for the packets of a unicast
//! flow it missed, and gets them again in time to play them. Standard
//! Dante has no resend; this runs beside it between dstack devices only.
//!
//! This is the SENDER's half (a server in every dstack TX device):
//!
//! - [`wire`]: the protocol, version 1, on a UDP port of its own
//!   ([`crate::device::ports::resend_port`]: 31848 + the device's slot),
//!   never the flow's.
//! - [`history`]: the packets the TX pass keeps for a flow a receiver
//!   holds a lease on (a fixed ring of seqlocked words a slot; no lock, no
//!   allocation, no log in the TX pass), and nothing for any other flow.
//! - [`server`]: the decisions, pure on an injected clock: a lease on a
//!   HELLO from the flow's own receiver, the resends a NACK asks for, the
//!   caps.
//! - [`run`]: the server's thread and sockets.
//!
//! The rules (the design of #524, issuecomment-7276026719): nothing new
//! is ever sent first and nothing to a group; only a reply to a datagram
//! that came on our resend port (a WELCOME to a HELLO, RESENDs to a NACK),
//! only to an address one of our flows goes to, resends only to the
//! lease's asker while its lease lives; the flow's own packets, ports and
//! Dante answers are unchanged; the TX pass never sends a resend; a
//! lease's resends are capped ([`server::Budget`]). A receiver asks from
//! its own device's resend port, which the leg filters accept, and the
//! replies come from ours. Left out, `resend_serve` serves on the `normal`
//! timing profile only ([`crate::device::ports::resend_serving`]); `false`
//! opens no socket and keeps nothing.

pub mod asking;
pub mod asks;
pub mod client;
pub mod history;
pub mod links;
pub mod run;
pub mod server;
pub mod wire;

pub use history::History;
pub use run::ResendServer;
pub use server::{ResendStats, Server};
