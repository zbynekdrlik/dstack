// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A ring as dasio's filter writes it, built in memory for the reader's
//! tests (dasio `core/rx_ring.c` `pacer_rx_put`: the slot written, then the
//! head stored with release order). Test code only. Its methods take
//! `&self` (the memory is the filter's, written beside the reader), so a
//! test can put packets from inside a drain (`intake::ring::AFTER_HEAD`).

use std::cell::{Cell, UnsafeCell};
use std::io;
use std::net::SocketAddrV4;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::layout::{
    HEADER_BYTES, MAGIC, META_BYTES, OFF_DETACHED, OFF_HEAD, OFF_TAIL, RingMem, SLOT_BYTES, VERSION,
};
use super::{Attached, Device, RingInfo};

/// The Ethernet, IPv4 and UDP headers in front of a payload.
pub const HEADERS: usize = 14 + 20 + 8;

/// A ring's memory and its producer's own head.
#[derive(Debug)]
pub struct TestRing {
    words: Box<[UnsafeCell<u64>]>,
    slots: u32,
    head: Cell<u64>,
}

impl TestRing {
    /// A version-1 ring of `slots` slots, its header written.
    pub fn new(slots: u32) -> TestRing {
        let bytes = HEADER_BYTES + slots as usize * SLOT_BYTES;
        let ring = TestRing {
            words: (0..bytes / 8).map(|_| UnsafeCell::new(0)).collect(),
            slots,
            head: Cell::new(0),
        };
        ring.header(
            MAGIC,
            VERSION,
            slots,
            SLOT_BYTES as u32,
            HEADER_BYTES as u32,
        );
        ring
    }

    fn base(&self) -> *mut u8 {
        UnsafeCell::raw_get(self.words.as_ptr()).cast()
    }

    /// Copies `src` to byte `at` of the ring.
    fn write(&self, at: usize, src: &[u8]) {
        assert!(at + src.len() <= self.words.len() * 8);
        // SAFETY: inside the box, whose words are `UnsafeCell`s; the
        // reader reads a slot only once the head published it.
        unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), self.base().add(at), src.len()) };
    }

    /// Writes the header's fields as given (a test of a bad one).
    pub fn header(&self, magic: u32, version: u32, slots: u32, slot_bytes: u32, data: u32) {
        let mut h = [0u8; 20];
        for (i, v) in [magic, version, slots, slot_bytes, data]
            .into_iter()
            .enumerate()
        {
            h[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
        }
        self.write(0, &h);
    }

    /// The ring's memory for a reader.
    pub fn mem(&self) -> RingMem {
        let len = self.words.len() * 8;
        // SAFETY: the box lives as long as the test's ring, 8-aligned.
        unsafe { RingMem::new(self.base(), len) }.unwrap()
    }

    fn word64(&self, at: usize) -> &AtomicU64 {
        // SAFETY: an 8-aligned word of the box, an `UnsafeCell`.
        unsafe { AtomicU64::from_ptr(self.base().add(at).cast()) }
    }

    /// The tail the reader gave back.
    pub fn tail(&self) -> u64 {
        self.word64(OFF_TAIL).load(Ordering::Acquire)
    }

    /// The head as published.
    pub fn head(&self) -> u64 {
        self.head.get()
    }

    /// Publishes `head` as it is (a lap or a head gone back).
    pub fn set_head(&self, head: u64) {
        self.head.set(head);
        self.word64(OFF_HEAD).store(head, Ordering::Release);
    }

    /// The filter detaches the ring.
    pub fn detach(&self) {
        // SAFETY: a 4-aligned word of the box, an `UnsafeCell`.
        let w = unsafe { AtomicU32::from_ptr(self.base().add(OFF_DETACHED).cast()) };
        w.store(1, Ordering::Release);
    }

    /// Writes packet number `n`'s slot: metadata `meta` and `frame`.
    pub fn write_slot(&self, n: u64, meta: [u8; META_BYTES], frame: &[u8]) {
        let at = HEADER_BYTES + (n & u64::from(self.slots - 1)) as usize * SLOT_BYTES;
        self.write(at, &meta);
        self.write(at + META_BYTES, frame);
    }

    /// Puts one packet as the filter does: its frame (`frame`, the payload
    /// at `offset`, `len` bytes), the addresses and the receive time, into
    /// the next slot, then publishes the head.
    pub fn put(
        &self,
        src: SocketAddrV4,
        dst: SocketAddrV4,
        time_100ns: u64,
        frame: &[u8],
        offset: usize,
        len: usize,
    ) {
        let n = self.head.get();
        let meta = meta(src, dst, time_100ns, offset, len, frame.len(), n);
        self.write_slot(n, meta, frame);
        self.set_head(n + 1);
    }

    /// Puts one datagram `payload` in a frame of its own, the lengths of
    /// its headers right.
    pub fn put_datagram(
        &self,
        src: SocketAddrV4,
        dst: SocketAddrV4,
        time_100ns: u64,
        payload: &[u8],
    ) {
        let f = frame(src, dst, payload, payload.len());
        self.put(src, dst, time_100ns, &f, HEADERS, payload.len());
    }
}

/// The filter's handle as a test sees it: the match tables it was given,
/// and a switch to refuse them (the filter's STATUS_INVALID_PARAMETER).
#[derive(Debug, Clone, Default)]
pub struct TestDevice {
    pub tables: Arc<Mutex<Vec<Vec<u8>>>>,
    pub refuse: Arc<AtomicBool>,
}

impl Device for TestDevice {
    fn set_match(&self, input: &[u8]) -> io::Result<()> {
        if self.refuse.load(Ordering::Relaxed) {
            return Err(io::Error::from_raw_os_error(87));
        }
        self.tables.lock().unwrap().push(input.to_vec());
        Ok(())
    }
}

/// The match tables `device` was given, each as its pairs.
pub fn tables(device: &TestDevice) -> Vec<Vec<SocketAddrV4>> {
    device
        .tables
        .lock()
        .unwrap()
        .iter()
        .map(|t| {
            let count = u32::from_le_bytes([t[0], t[1], t[2], t[3]]) as usize;
            assert_eq!(t.len(), 8 + 8 * count, "only the entries named");
            (0..count)
                .map(|i| {
                    let e = &t[8 + 8 * i..16 + 8 * i];
                    let ip = std::net::Ipv4Addr::new(e[0], e[1], e[2], e[3]);
                    SocketAddrV4::new(ip, u16::from_le_bytes([e[4], e[5]]))
                })
                .collect()
        })
        .collect()
}

thread_local! {
    /// The ring's clock in tests, 100 ns, per thread (a drain reads it on
    /// the test's own thread): [`set_clock`] sets it.
    static CLOCK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub fn set_clock(t: u64) {
    CLOCK.with(|c| c.set(t));
}

pub fn clock() -> u64 {
    CLOCK.with(std::cell::Cell::get)
}

/// An open ring over `ring`'s memory with `device` as its handle, on
/// clock [`clock`].
pub fn attached(ring: &TestRing, device: &TestDevice) -> Attached {
    let info = RingInfo {
        if_index: 7,
        slots: ring.slots,
        steal: false,
    };
    Attached::new(Box::new(device.clone()), ring.mem(), info, clock)
}

/// A slot's metadata as the filter writes it.
pub fn meta(
    src: SocketAddrV4,
    dst: SocketAddrV4,
    time_100ns: u64,
    offset: usize,
    len: usize,
    frame: usize,
    n: u64,
) -> [u8; META_BYTES] {
    let mut m = [0u8; META_BYTES];
    m[0..8].copy_from_slice(&time_100ns.to_le_bytes());
    m[8..12].copy_from_slice(&src.ip().octets());
    m[12..16].copy_from_slice(&dst.ip().octets());
    m[16..18].copy_from_slice(&src.port().to_le_bytes());
    m[18..20].copy_from_slice(&dst.port().to_le_bytes());
    m[20..22].copy_from_slice(&(offset as u16).to_le_bytes());
    m[22..24].copy_from_slice(&(len as u16).to_le_bytes());
    m[24..26].copy_from_slice(&(frame as u16).to_le_bytes());
    m[28..32].copy_from_slice(&(n as u32).to_le_bytes());
    m
}

/// An Ethernet II, IPv4, UDP frame carrying `payload`, its IP and UDP
/// lengths saying `claimed` bytes of payload (a joined frame's slot keeps
/// the run's: more than its one packet's).
pub fn frame(src: SocketAddrV4, dst: SocketAddrV4, payload: &[u8], claimed: usize) -> Vec<u8> {
    let mut f = vec![0u8; HEADERS];
    f[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
    f[14] = 0x45;
    f[16..18].copy_from_slice(&((20 + 8 + claimed) as u16).to_be_bytes());
    f[22] = 64;
    f[23] = 17;
    f[26..30].copy_from_slice(&src.ip().octets());
    f[30..34].copy_from_slice(&dst.ip().octets());
    f[34..36].copy_from_slice(&src.port().to_be_bytes());
    f[36..38].copy_from_slice(&dst.port().to_be_bytes());
    f[38..40].copy_from_slice(&((8 + claimed) as u16).to_be_bytes());
    f.extend_from_slice(payload);
    f
}
