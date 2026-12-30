// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #612: the link's decisions (which hub, the status word, the
//! warning's minute, the command line); the frames, the hub and a device's
//! link in their own modules.

use super::*;

mod hub;
mod link;
mod relay;
mod service;
mod status;
mod wire;

#[test]
fn a_test_run_tries_only_the_hub_a_test_names_and_production_the_pc_s() {
    let named: SocketAddr = "127.0.0.1:4000".parse().unwrap();
    assert_eq!(hub_for(Some(named), true), Some(named));
    assert_eq!(hub_for(Some(named), false), Some(named));
    assert_eq!(hub_for(None, true), None);
    assert_eq!(hub_for(None, false), Some(SocketAddr::V4(HUB)));
    assert_eq!(HUB, "127.0.0.1:18699".parse().unwrap());
}

#[test]
fn each_via_has_its_word_and_only_the_hub_has_no_warning() {
    assert_eq!(Via::Service.word(), "service");
    assert_eq!(Via::ServiceDown.word(), "service_down");
    assert_eq!(Via::Process.word(), "process");
    assert_eq!(Via::Service.warning(), None);
    assert_eq!(Via::ServiceDown.warning(), Some(DOWN));
    assert_eq!(Via::Process.warning(), Some(PROCESS));
}

#[test]
fn shown_follows_the_link_s_connection() {
    let shown = Shown::default();
    assert_eq!(shown.now(), None);
    shown.set_process();
    assert_eq!(shown.now(), Some(Via::Process));
    let up = Arc::new(AtomicBool::new(true));
    shown.set_hub(Arc::clone(&up));
    assert_eq!(shown.now(), Some(Via::Service));
    up.store(false, Ordering::Relaxed);
    assert_eq!(shown.now(), Some(Via::ServiceDown));
}

#[test]
fn the_warning_comes_once_on_each_change_off_the_hub() {
    use crate::test_log::{capture_at, undecided};
    undecided();
    let mut w = ViaWatch::new();
    assert_eq!(w.watch(None), None, "no device yet");
    assert_eq!(w.watch(Some(Via::Process)), None, "the first look notes it");
    assert_eq!(w.watch(Some(Via::Process)), None, "never repeated");
    let mut w = ViaWatch::new();
    assert_eq!(w.watch(Some(Via::Service)), None);
    assert_eq!(w.watch(Some(Via::ServiceDown)), Some(DOWN));
    assert_eq!(w.watch(Some(Via::ServiceDown)), None, "once");
    let back = capture_at(tracing::Level::INFO, || {
        assert_eq!(w.watch(Some(Via::Service)), None);
    });
    assert!(back.contains("again") && !back.contains("WARN"), "{back}");
    assert_eq!(w.watch(Some(Via::Service)), None);
    assert_eq!(w.watch(Some(Via::ServiceDown)), Some(DOWN), "each change");
    assert_eq!(w.watch(Some(Via::Process)), Some(PROCESS));
}

#[test]
fn an_armed_watch_warns_at_its_first_look_off_the_hub() {
    assert_eq!(ViaWatch::armed().watch(Some(Via::Process)), Some(PROCESS));
    assert_eq!(ViaWatch::armed().watch(Some(Via::Service)), None);
}

#[test]
fn a_device_without_a_hub_logs_why_and_a_test_run_says_it_named_none() {
    use crate::test_log::{capture_at, undecided};
    undecided();
    let log = capture_at(tracing::Level::INFO, || {
        log_process(Some(SocketAddr::V4(HUB)), "no mDNS hub at x")
    });
    assert!(
        log.contains(PROCESS) && log.contains("no mDNS hub at x"),
        "{log}"
    );
    assert!(log.contains("WARN"), "{log}");
    let log = capture_at(tracing::Level::INFO, || log_process(None, "no hub named"));
    assert!(log.contains("TEST RUN") && !log.contains("WARN"), "{log}");
}

fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

/// A status API starter that must not be called (the command line's
/// answers end before any hub).
fn no_api(_: &cli::Api, _: super::hub::Watch) -> Result<std::net::SocketAddr, String> {
    panic!("no API in this test")
}

#[test]
fn the_command_line_serves_the_default_port_or_the_one_named() {
    use cli::{Mode, parse};
    assert_eq!(parse(&[]), Ok(Mode::Serve(cli::Options::with_api(None))));
    assert_eq!(
        parse(&args(&["--port", "4000"])),
        Ok(Mode::Serve(cli::Options {
            port: 4000,
            ..cli::Options::with_api(None)
        }))
    );
    assert_eq!(parse(&args(&["--version"])), Ok(Mode::Version));
    assert_eq!(parse(&args(&["--help"])), Ok(Mode::Help));
    assert_eq!(parse(&args(&["-h"])), Ok(Mode::Help));
    assert!(parse(&args(&["--port"])).is_err());
    assert!(parse(&args(&["--port", "0"])).is_err());
    assert!(parse(&args(&["--port", "70000"])).is_err());
    assert!(parse(&args(&["--bind", "x"])).is_err());
}

#[test]
fn the_command_line_s_errors_and_answers_end_the_process_at_once() {
    use std::process::ExitCode;
    assert_eq!(cli::main(&args(&["--nope"]), no_api), ExitCode::from(2));
    assert_eq!(cli::main(&args(&["--version"]), no_api), ExitCode::SUCCESS);
    assert_eq!(cli::main(&args(&["--help"]), no_api), ExitCode::SUCCESS);
}

/// A stream that takes `room` bytes, then fails every write; it records
/// its close.
struct Tight {
    room: usize,
    took: Vec<u8>,
    closed: std::cell::Cell<bool>,
}

impl std::io::Write for Tight {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.room == 0 {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        let n = buf.len().min(self.room);
        self.room -= n;
        self.took.extend_from_slice(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Stream for Tight {
    fn close(&self) {
        self.closed.set(true);
    }
}

fn tight(room: usize) -> Tight {
    Tight {
        room,
        took: Vec::new(),
        closed: std::cell::Cell::new(false),
    }
}

#[test]
fn a_frame_sent_whole_keeps_the_stream_and_a_cut_one_closes_it() {
    let mut s = tight(100);
    assert!(send_or_close(&mut s, &[0x05]));
    assert_eq!(s.took, [0, 1, 0x05]);
    assert!(!s.closed.get());
    // Room for part of the frame: what went is a cut frame, so the stream
    // cannot go on (the hub's replies, its listener and the device's
    // sends all close on it, #612's review).
    let mut s = tight(2);
    assert!(!send_or_close(&mut s, &[0x06, 0, 0, 0, 1]));
    assert_eq!(s.took, [0, 5]);
    assert!(s.closed.get());
    let mut s = tight(0);
    assert!(!send_or_close(&mut s, &[0x05]));
    assert!(s.closed.get());
}

/// A real stream whose write fails is shut both ways: its own read ends at
/// once (the reader thread beside it sees the end), for the stream and for
/// a reference to it.
#[test]
fn a_failed_write_on_a_real_stream_shuts_it_both_ways() {
    use std::io::Read;
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::time::Instant;
    for by_ref in [false, true] {
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut ours = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (_peer, _) = l.accept().unwrap();
        // The next write fails (EPIPE, WSAESHUTDOWN).
        ours.shutdown(Shutdown::Write).unwrap();
        ours.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let sent = if by_ref {
            send_or_close(&mut &ours, &[0x05])
        } else {
            send_or_close(&mut ours, &[0x05])
        };
        assert!(!sent);
        let since = Instant::now();
        let read = ours.read(&mut [0u8; 1]);
        let timed_out = read.as_ref().is_err_and(|e| {
            matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            )
        });
        assert!(!timed_out, "by_ref {by_ref}: {read:?}");
        assert!(since.elapsed() < Duration::from_secs(1), "by_ref {by_ref}");
    }
}

#[test]
fn a_goodbye_is_confirmed_or_unneeded_while_unlinked_else_an_error() {
    use client::{Settle, goodbye_of};
    assert_eq!(goodbye_of(Ok(())), Ok(()));
    assert_eq!(
        goodbye_of(Err(Settle::NotLinked)),
        Ok(()),
        "no hub holds them"
    );
    let e = goodbye_of(Err(Settle::Late(3000))).unwrap_err();
    assert!(
        e.contains("not confirmed: the mDNS hub did not confirm within 3000 ms"),
        "{e}"
    );
}
