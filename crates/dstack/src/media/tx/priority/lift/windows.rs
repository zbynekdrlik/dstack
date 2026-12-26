// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The Windows calls of [`super`]. SetThreadPriority ends at 15 below the
//! real-time class; `NtSetInformationThread(ThreadPriority)` gives one
//! thread a level of the real-time band and leaves its process where it is.
//! Its decisions are `priority::raise` and
//! `go_above` (tested on every OS), it by
//! `tests/it/starved.rs` on Windows CI.

use std::io;
use std::sync::{Mutex, PoisonError};

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationThread, NtSetInformationThread, ThreadBasicInformation, ThreadPriority,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LUID, NTSTATUS};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_INC_BASE_PRIORITY_NAME,
    SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, OpenProcessToken,
};

/// One thread at a time: a second one would find the right enabled by the
/// first, which takes it back before the second has used it.
static ONE: Mutex<()> = Mutex::new(());

/// See [`super`]: the calling thread at [`super::LIFTED`].
pub fn lift_above_lent() -> io::Result<i32> {
    super::go_above(read_level, set_level)
}

fn set_level() -> io::Result<()> {
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let right = Right::enable()?;
    let level = super::LIFTED;
    // SAFETY: the calling thread's pseudo handle; `level` is the i32 this
    // class reads.
    let set = unsafe {
        NtSetInformationThread(
            GetCurrentThread(),
            ThreadPriority,
            (&raw const level).cast(),
            size_of::<i32>() as u32,
        )
    };
    drop(right);
    ok(set)
}

/// THREAD_BASIC_INFORMATION (winternl.h names no field of it).
#[repr(C)]
struct Basic {
    exit: NTSTATUS,
    teb: *mut core::ffi::c_void,
    process: HANDLE,
    thread: HANDLE,
    affinity: usize,
    priority: i32,
    base: i32,
}

/// The calling thread's level now.
fn read_level() -> io::Result<i32> {
    let mut basic = Basic {
        exit: 0,
        teb: std::ptr::null_mut(),
        process: std::ptr::null_mut(),
        thread: std::ptr::null_mut(),
        affinity: 0,
        priority: 0,
        base: 0,
    };
    // SAFETY: the calling thread's pseudo handle; `basic` has the size and
    // layout this class writes.
    ok(unsafe {
        NtQueryInformationThread(
            GetCurrentThread(),
            ThreadBasicInformation,
            (&raw mut basic).cast(),
            size_of::<Basic>() as u32,
            std::ptr::null_mut(),
        )
    })?;
    Ok(basic.priority)
}

fn ok(status: NTSTATUS) -> io::Result<()> {
    if status >= 0 {
        return Ok(());
    }
    Err(io::Error::other(format!("NTSTATUS 0x{status:08X}")))
}

/// SeIncreaseBasePriorityPrivilege enabled in the process's token, and put
/// back as it was in `drop`.
struct Right {
    token: HANDLE,
    before: TOKEN_PRIVILEGES,
}

impl Right {
    /// An account without the right is no error here: the call that needs it
    /// says so.
    fn enable() -> io::Result<Self> {
        let mut luid = LUID::default();
        // SAFETY: a NUL-terminated name, a valid LUID to write.
        if unsafe {
            LookupPrivilegeValueW(std::ptr::null(), SE_INC_BASE_PRIORITY_NAME, &raw mut luid)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: the process's pseudo handle; `token` is closed in `drop`.
        if unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
                &raw mut token,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut right = Right {
            token,
            before: TOKEN_PRIVILEGES::default(),
        };
        let wanted = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        let mut size = 0;
        // SAFETY: an open token; `before` has room for the one privilege
        // changed, and is left with a count of 0 when none was.
        if unsafe {
            AdjustTokenPrivileges(
                token,
                0,
                &raw const wanted,
                size_of::<TOKEN_PRIVILEGES>() as u32,
                &raw mut right.before,
                &raw mut size,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(right)
    }
}

impl Drop for Right {
    fn drop(&mut self) {
        // SAFETY: the token opened in `enable`, closed once; `before` is
        // what the call there wrote.
        unsafe {
            if self.before.PrivilegeCount > 0 {
                AdjustTokenPrivileges(
                    self.token,
                    0,
                    &raw const self.before,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
            }
            CloseHandle(self.token);
        }
    }
}
