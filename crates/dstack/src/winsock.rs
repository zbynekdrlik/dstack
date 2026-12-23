// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Windows' UDP "connection reset" (dasio plan Task 2). After a
//! datagram to a closed port draws an ICMP port-unreachable, Windows fails
//! the socket's next `recv_from` with `WSAECONNRESET`; the device's servers
//! end on a receive error, so one closed peer port would end the device.
//! [`no_connreset`] turns that report off (`SIO_UDP_CONNRESET`) on every
//! UDP socket the device opens; elsewhere it does nothing.
//!
//! And a clone's handle (dstack #664): Windows gives the clone of a socket
//! an inheritable handle, whatever the original's was, so every program the
//! app starts holds the clone, and its port, until that program ends.
//! [`ClonePrivate`] clones without that; clippy refuses a plain `try_clone`
//! (`clippy.toml`).

use std::io;
use std::net::{TcpStream, UdpSocket};

/// A socket's second handle that no program the app starts inherits.
///
/// On Windows the flag is cleared just after the clone is made: Windows has
/// no way to make a clone without it, so a program another thread starts
/// within those microseconds still inherits the handle.
pub trait ClonePrivate: Sized {
    /// As `try_clone`, but not inherited.
    fn clone_private(&self) -> io::Result<Self>;
}

impl ClonePrivate for UdpSocket {
    #[allow(clippy::disallowed_methods)] // the one place that clears the flag
    fn clone_private(&self) -> io::Result<Self> {
        let s = self.try_clone()?;
        not_inherited(&s)?;
        Ok(s)
    }
}

impl ClonePrivate for TcpStream {
    #[allow(clippy::disallowed_methods)] // the one place that clears the flag
    fn clone_private(&self) -> io::Result<Self> {
        let s = self.try_clone()?;
        not_inherited(&s)?;
        Ok(s)
    }
}

/// Keeps the socket `s` from the programs the app starts (Windows); a no-op
/// elsewhere, where std opens and clones every socket close-on-exec.
#[cfg(windows)]
pub fn not_inherited(s: &impl std::os::windows::io::AsRawSocket) -> io::Result<()> {
    use windows_sys::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};
    // SAFETY: a valid socket's handle; the call changes its flag only.
    if unsafe { SetHandleInformation(s.as_raw_socket() as HANDLE, HANDLE_FLAG_INHERIT, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A no-op off Windows.
#[cfg(not(windows))]
pub fn not_inherited<T>(_s: &T) -> io::Result<()> {
    Ok(())
}

/// Turns off the connection-reset report on the UDP socket `s` (Windows);
/// a no-op elsewhere.
#[cfg(windows)]
pub fn no_connreset(s: &impl std::os::windows::io::AsRawSocket) -> io::Result<()> {
    use windows_sys::Win32::Networking::WinSock::{SIO_UDP_CONNRESET, SOCKET, WSAIoctl};
    let off: u32 = 0;
    let mut returned: u32 = 0;
    // SAFETY: a valid socket, a 4-byte input the call only reads, no output
    // buffer, no overlapped I/O.
    let r = unsafe {
        WSAIoctl(
            s.as_raw_socket() as SOCKET,
            SIO_UDP_CONNRESET,
            (&off as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
            None,
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// A no-op off Windows.
#[cfg(not(windows))]
pub fn no_connreset<T>(_s: &T) -> io::Result<()> {
    Ok(())
}

/// Whether the UDP port `at` is free within 5 s, for a test that a socket is
/// gone. Not at once: a program another test starts holds a copy of every
/// socket of this process from its fork to its exec, up to 23 ms measured
/// (dev1, 23.12.2026, dstack #664).
#[cfg(test)]
pub(crate) fn comes_free(at: std::net::SocketAddr) -> bool {
    let from = std::time::Instant::now();
    while UdpSocket::bind(at).is_err() {
        if from.elapsed() > std::time::Duration::from_secs(5) {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    true
}

#[cfg(all(test, windows))]
mod tests {
    use std::net::{TcpListener, TcpStream, UdpSocket};
    use std::os::windows::io::AsRawSocket;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};

    use super::{ClonePrivate, no_connreset, not_inherited};

    /// Whether a program started now would hold `s`.
    fn inherited(s: &impl AsRawSocket) -> bool {
        let mut flags = 0u32;
        // SAFETY: a valid socket's handle; `flags` is a u32 the call writes.
        let r = unsafe { GetHandleInformation(s.as_raw_socket() as HANDLE, &raw mut flags) };
        assert_ne!(r, 0, "{}", std::io::Error::last_os_error());
        flags & HANDLE_FLAG_INHERIT != 0
    }

    #[test]
    #[allow(clippy::disallowed_methods)] // what the plain clone gives
    fn a_private_clone_is_not_inherited_and_a_plain_one_is() {
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        assert!(!inherited(&udp));
        assert!(inherited(&udp.try_clone().unwrap()));
        assert!(!inherited(&udp.clone_private().unwrap()));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let tcp = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        assert!(!inherited(&tcp.clone_private().unwrap()));
        let (accepted, _) = listener.accept().unwrap();
        not_inherited(&accepted).unwrap();
        assert!(!inherited(&accepted));
    }

    /// The sockets of this process on UDP port 5353, as inherited or not:
    /// every handle value is tried, the ones that are no socket fail.
    fn on_the_mdns_port() -> Vec<bool> {
        use windows_sys::Win32::Networking::WinSock::{
            AF_INET, SOCKADDR, SOCKADDR_IN, SOCKET, getsockname,
        };
        (4..65_536usize)
            .step_by(4)
            .filter_map(|handle| {
                let mut at = SOCKADDR_IN::default();
                let mut len = std::mem::size_of::<SOCKADDR_IN>() as i32;
                // SAFETY: `at` has room for `len` bytes; the call fails on
                // a handle that is no socket.
                let r = unsafe {
                    getsockname(
                        handle as SOCKET,
                        (&raw mut at).cast::<SOCKADDR>(),
                        &raw mut len,
                    )
                };
                if r != 0 || at.sin_family != AF_INET || u16::from_be(at.sin_port) != 5353 {
                    return None;
                }
                let mut flags = 0u32;
                // SAFETY: as in `inherited`; a handle closed meanwhile fails.
                let r = unsafe { GetHandleInformation(handle as HANDLE, &raw mut flags) };
                (r != 0).then_some(flags & HANDLE_FLAG_INHERIT != 0)
            })
            .collect()
    }

    /// The vendored mDNS daemon's socket and the clone it polls
    /// (vendor/mdns-sd/DSTACK.md).
    #[test]
    fn the_mdns_daemon_s_sockets_are_not_inherited() {
        let daemon = mdns_sd::ServiceDaemon::new().unwrap();
        let from = std::time::Instant::now();
        loop {
            let seen = on_the_mdns_port();
            if seen.len() >= 2 && !seen.contains(&true) {
                break;
            }
            assert!(from.elapsed() < Duration::from_secs(5), "{seen:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = daemon.shutdown();
    }

    /// A socket that sent to a closed port on loopback, then a datagram
    /// from a live peer: what its next receive gives.
    fn receive_after_a_closed_port(off: bool) -> std::io::Result<Vec<u8>> {
        let a = UdpSocket::bind("127.0.0.1:0")?;
        if off {
            no_connreset(&a)?;
        }
        let closed = UdpSocket::bind("127.0.0.1:0")?.local_addr()?;
        a.send_to(b"to nobody", closed)?;
        std::thread::sleep(Duration::from_millis(100));
        let live = UdpSocket::bind("127.0.0.1:0")?;
        live.send_to(b"hello", a.local_addr()?)?;
        a.set_read_timeout(Some(Duration::from_secs(1)))?;
        let mut buf = [0u8; 64];
        let (n, _) = a.recv_from(&mut buf)?;
        Ok(buf[..n].to_vec())
    }

    #[test]
    fn windows_reports_a_closed_port_on_the_next_receive() {
        let e = receive_after_a_closed_port(false).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::ConnectionReset, "{e}");
    }

    #[test]
    fn with_the_report_off_the_next_datagram_arrives() {
        assert_eq!(receive_after_a_closed_port(true).unwrap(), b"hello");
    }
}
