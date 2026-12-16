// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The kernel ring's Windows glue (dstack #464): the adapter's IfIndex,
//! `CreateFileW` of `\\.\dasiopacer`, `IOCTL_DASIO_RX_OPEN` and
//! `IOCTL_DASIO_RX_MATCH`, the interrupt clock. Every decision (the bytes,
//! the errors' meaning, the layout's check) is `ioctl.rs`'s and
//! `layout.rs`'s, tested on every OS; this file is excluded from the
//! mutation gate and built by the Windows clippy and test jobs.

use std::io;
use std::net::Ipv4Addr;

use windows_sys::Win32::Foundation::{
    CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::WindowsProgramming::QueryInterruptTimePrecise;

use super::ioctl::{self, IOCTL_RX_MATCH, IOCTL_RX_OPEN, OPENED_BYTES, Step};
use super::layout::{Reader, RingMem};
use super::{Attached, Device, Fallback, RingInfo};

/// The open control handle; its close closes the ring and its mapping.
#[derive(Debug)]
struct Handle(HANDLE);

// SAFETY: a kernel object handle, usable from any thread; DeviceIoControl
// on it is thread-safe.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: opened by `open`, closed once here.
        unsafe { CloseHandle(self.0) };
    }
}

impl Handle {
    /// One synchronous IOCTL: the bytes it returned.
    fn call(&self, code: u32, input: &[u8], out: &mut [u8]) -> io::Result<usize> {
        let mut got: u32 = 0;
        // SAFETY: both buffers outlive the synchronous call, their lengths
        // are theirs.
        let ok = unsafe {
            DeviceIoControl(
                self.0,
                code,
                input.as_ptr().cast(),
                input.len() as u32,
                out.as_mut_ptr().cast(),
                out.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(got as usize)
    }
}

impl Device for Handle {
    fn set_match(&self, input: &[u8]) -> io::Result<()> {
        self.call(IOCTL_RX_MATCH, input, &mut []).map(|_| ())
    }
}

/// The interrupt time now, 100 ns: the clock of the ring's receive times.
fn interrupt_now() -> u64 {
    let mut t: u64 = 0;
    // SAFETY: a valid out pointer.
    unsafe { QueryInterruptTimePrecise(&mut t) };
    t
}

/// Opens a ring of `slots` slots on the adapter holding `ip`: the device
/// first (no filter is the usual case, and then no adapter lookup runs).
pub(super) fn open(ip: Ipv4Addr, slots: u32, steal: bool) -> Result<Attached, Fallback> {
    let path: Vec<u16> = ioctl::DEVICE_PATH.encode_utf16().chain(Some(0)).collect();
    // SAFETY: a NUL-terminated path; no security attributes, so the handle
    // is not inheritable (the filter's reader contract).
    let raw = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        let code = io::Error::last_os_error().raw_os_error();
        return Err(ioctl::fallback_of(Step::Device, code));
    }
    let handle = Handle(raw);
    let if_index = crate::host::windows::win_nic::of_with_index(ip)
        .map(|(_, _, _, index, _)| index)
        .map_err(|_| Fallback::NoAdapter)?;
    let mut out = [0u8; OPENED_BYTES];
    let got = handle
        .call(
            IOCTL_RX_OPEN,
            &ioctl::open_input(if_index, slots, steal),
            &mut out,
        )
        .map_err(|e| ioctl::fallback_of(Step::Open, e.raw_os_error()))?;
    let (address, bytes) = ioctl::opened(&out[..got.min(OPENED_BYTES)])
        .filter(|_| got == OPENED_BYTES)
        .ok_or(Fallback::OlderFilter)?;
    let bytes = usize::try_from(bytes).map_err(|_| Fallback::OlderFilter)?;
    // SAFETY: the filter mapped `bytes` bytes at `address` into this
    // process for as long as the handle is open; the handle closes only
    // with the `Attached` that holds this memory, after its readers.
    let mem = unsafe { RingMem::new(address as *mut u8, bytes) }.ok_or(Fallback::OlderFilter)?;
    let reader = Reader::new(mem).map_err(Fallback::WrongLayout)?;
    let info = RingInfo {
        if_index,
        slots: reader.slots(),
        steal,
    };
    Ok(Attached::new(Box::new(handle), mem, info, interrupt_now))
}
