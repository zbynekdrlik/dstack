// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Read-only access to the Windows registry, shared by the checks that read
//! it (the NIC's offload and driver in [`crate::lso`], the QoS policies in
//! [`crate::media::dscp`]). Windows-only glue, so outside the mutation gate
//! (`.cargo/mutants.toml`); the decisions over what it reads are tested on
//! every platform where they live.

use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, FILETIME};
use windows_sys::Win32::System::Registry::{
    KEY_READ, REG_DWORD, REG_EXPAND_SZ, REG_SZ, RRF_RT_ANY, RRF_RT_REG_MULTI_SZ, RRF_RT_REG_SZ,
    RegCloseKey, RegEnumKeyExW, RegEnumValueW, RegGetValueW, RegOpenKeyExW, RegQueryInfoKeyW,
};

pub use windows_sys::Win32::System::Registry::{HKEY, HKEY_LOCAL_MACHINE};

/// A registry value as read: a string (REG_SZ, or REG_EXPAND_SZ expanded)
/// or a DWORD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// A string.
    Text(String),
    /// A DWORD.
    Number(u32),
}

/// A NUL-terminated UTF-16 copy of `s`.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// What `RegQueryInfoKeyW` says of a key ([`Key::info`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Info {
    /// Its number of values.
    pub values: u32,
    /// Its longest value name, in characters without the NUL.
    pub max_name: u32,
    /// Its largest value data, in bytes.
    pub max_data: u32,
    /// Its last-write time (a FILETIME, 100 ns since 1601): moves when a
    /// value of the key changes.
    pub written: u64,
}

/// The buffers [`Key::each_value`] reads into, kept between reads.
#[derive(Debug, Default)]
pub struct Buffers {
    name: Vec<u16>,
    data: Vec<u8>,
}

impl Buffers {
    pub const fn new() -> Self {
        Buffers {
            name: Vec::new(),
            data: Vec::new(),
        }
    }
}

/// An open key, closed on drop.
pub struct Key(HKEY);

impl Key {
    /// Opens `root`\\`path` for reading; the Windows error code when it
    /// cannot (2: no such key).
    pub fn open(root: HKEY, path: &str) -> Result<Self, u32> {
        let path = wide(path);
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: a NUL-terminated path and a writable handle.
        let r = unsafe { RegOpenKeyExW(root, path.as_ptr(), 0, KEY_READ, &mut key) };
        if r == 0 { Ok(Key(key)) } else { Err(r) }
    }

    /// Its subkey `path`, opened for reading (2: no such key).
    pub fn sub(&self, path: &str) -> Result<Self, u32> {
        Key::open(self.0, path)
    }

    /// Its value count, longest value name (characters, no NUL), largest
    /// value data (bytes) and last-write time (`RegQueryInfoKeyW`).
    pub fn info(&self) -> Result<Info, u32> {
        let mut values = 0u32;
        let mut max_name = 0u32;
        let mut max_data = 0u32;
        let mut written = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        // SAFETY: an open key; every out pointer is writable or null (not
        // wanted).
        let r = unsafe {
            RegQueryInfoKeyW(
                self.0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut values,
                &mut max_name,
                &mut max_data,
                std::ptr::null_mut(),
                &mut written,
            )
        };
        if r != 0 {
            return Err(r);
        }
        Ok(Info {
            values,
            max_name,
            max_data,
            written: (u64::from(written.dwHighDateTime) << 32) + u64::from(written.dwLowDateTime),
        })
    }

    /// Every value of this key, its name, type and data each in ONE
    /// `RegEnumValueW` call, into `bufs` (sized from [`Key::info`], grown
    /// only when the key's maxima grew, kept for the next call): `each`
    /// gets the name (UTF-16, no NUL), the type and the data. Any
    /// enumeration error but the end is returned, never a silent stop:
    /// `ERROR_MORE_DATA` (234) means a value grew past the sizes asked at
    /// the start (the key changed during the read).
    pub fn each_value(
        &self,
        bufs: &mut Buffers,
        mut each: impl FnMut(&[u16], u32, &[u8]),
    ) -> Result<(), u32> {
        let info = self.info()?;
        let name_len = info.max_name as usize + 1;
        let data_len = (info.max_data as usize).max(1);
        if bufs.name.len() < name_len {
            bufs.name.resize(name_len, 0);
        }
        if bufs.data.len() < data_len {
            bufs.data.resize(data_len, 0);
        }
        for index in 0u32.. {
            let mut name_chars = bufs.name.len() as u32;
            let mut data_bytes = bufs.data.len() as u32;
            let mut kind = 0u32;
            // SAFETY: an open key; `name` holds `name_chars` characters and
            // `data` `data_bytes` bytes, both writable; `kind` writable.
            let r = unsafe {
                RegEnumValueW(
                    self.0,
                    index,
                    bufs.name.as_mut_ptr(),
                    &mut name_chars,
                    std::ptr::null(),
                    &mut kind,
                    bufs.data.as_mut_ptr(),
                    &mut data_bytes,
                )
            };
            match r {
                0 => {
                    let n = (name_chars as usize).min(bufs.name.len());
                    let d = (data_bytes as usize).min(bufs.data.len());
                    each(&bufs.name[..n], kind, &bufs.data[..d]);
                }
                ERROR_NO_MORE_ITEMS => return Ok(()),
                code => return Err(code),
            }
        }
        Ok(())
    }

    /// The names of its subkeys; on an enumeration error the names read
    /// before it and the error code.
    pub fn subkeys(&self) -> (Vec<String>, Option<u32>) {
        let mut names = Vec::new();
        for index in 0u32.. {
            // A key name holds 255 characters at most.
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            // SAFETY: an open key; `name` holds `len` characters; the
            // other out pointers are null (not wanted).
            let r = unsafe {
                RegEnumKeyExW(
                    self.0,
                    index,
                    name.as_mut_ptr(),
                    &mut len,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            match r {
                0 => names.push(String::from_utf16_lossy(
                    &name[..(len as usize).min(name.len())],
                )),
                ERROR_NO_MORE_ITEMS => return (names, None),
                code => return (names, Some(code)),
            }
        }
        (names, None)
    }

    /// Every string and DWORD value of its subkey `sub` (other types are
    /// left out); the Windows error code when the subkey cannot be opened.
    pub fn values(&self, sub: &str) -> Result<Vec<(String, Value)>, u32> {
        let sub = Key::open(self.0, sub)?;
        let mut out = Vec::new();
        for index in 0u32.. {
            // A value name holds 16383 characters at most.
            let mut name = vec![0u16; 16384];
            let mut len = name.len() as u32;
            // SAFETY: an open key; `name` holds `len` characters; no data
            // wanted (null type, data and size).
            let r = unsafe {
                RegEnumValueW(
                    sub.0,
                    index,
                    name.as_mut_ptr(),
                    &mut len,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if r != 0 {
                break;
            }
            let name = String::from_utf16_lossy(&name[..(len as usize).min(name.len())]);
            if let Some(v) = sub.get(&name, RRF_RT_ANY) {
                out.push((name, v));
            }
        }
        Ok(out)
    }

    /// The value `name` of this key, restricted to the `RRF_RT_*` types
    /// `types`; none when absent or of another type.
    fn get(&self, name: &str, types: u32) -> Option<Value> {
        let name = wide(name);
        let mut buf: Vec<u16> = vec![0; 128];
        // An expanded string can outgrow the size asked first: try again.
        for _ in 0..4 {
            let mut len = (buf.len() * 2) as u32;
            let mut kind = 0u32;
            // SAFETY: an open key, a NUL-terminated name, `buf` is `len`
            // writable bytes, `kind` writable; no subkey (null).
            let r = unsafe {
                RegGetValueW(
                    self.0,
                    std::ptr::null(),
                    name.as_ptr(),
                    types,
                    &mut kind,
                    buf.as_mut_ptr().cast(),
                    &mut len,
                )
            };
            if r == ERROR_MORE_DATA {
                buf = vec![0; (len as usize).div_ceil(2) + 64];
                continue;
            }
            if r != 0 {
                return None;
            }
            let bytes: Vec<u8> = buf.iter().flat_map(|w| w.to_le_bytes()).collect();
            return match kind {
                REG_DWORD => Some(Value::Number(u32::from_le_bytes(
                    bytes.get(..4)?.try_into().ok()?,
                ))),
                REG_SZ | REG_EXPAND_SZ => {
                    let n = (len as usize / 2).min(buf.len());
                    Some(Value::Text(
                        String::from_utf16_lossy(&buf[..n])
                            .trim_end_matches('\0')
                            .to_string(),
                    ))
                }
                _ => None,
            };
        }
        None
    }

    /// The REG_MULTI_SZ value `name` of this key, its strings in order;
    /// none when absent or of another type.
    fn get_multi(&self, name: &str) -> Option<Vec<String>> {
        let name = wide(name);
        let mut buf: Vec<u16> = vec![0; 256];
        // The value can grow between the size asked and the read: try again.
        for _ in 0..4 {
            let mut len = (buf.len() * 2) as u32;
            // SAFETY: an open key, a NUL-terminated name, `buf` is `len`
            // writable bytes; no subkey and no type wanted (null).
            let r = unsafe {
                RegGetValueW(
                    self.0,
                    std::ptr::null(),
                    name.as_ptr(),
                    RRF_RT_REG_MULTI_SZ,
                    std::ptr::null_mut(),
                    buf.as_mut_ptr().cast(),
                    &mut len,
                )
            };
            if r == ERROR_MORE_DATA {
                buf = vec![0; (len as usize).div_ceil(2) + 64];
                continue;
            }
            if r != 0 {
                return None;
            }
            let n = (len as usize / 2).min(buf.len());
            return Some(
                buf[..n]
                    .split(|&w| w == 0)
                    .filter(|part| !part.is_empty())
                    .map(String::from_utf16_lossy)
                    .collect(),
            );
        }
        None
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the key this value opened.
        unsafe { RegCloseKey(self.0) };
    }
}

/// The string value `value` of HKLM\\`key` among the `RRF_RT_*` types
/// `types`; none when absent or of another type.
fn read_string(key: &str, value: &str, types: u32) -> Option<String> {
    match Key::open(HKEY_LOCAL_MACHINE, key).ok()?.get(value, types)? {
        Value::Text(s) => Some(s),
        Value::Number(_) => None,
    }
}

/// The string value `value` of HKLM\\`key`, a REG_SZ or a REG_EXPAND_SZ
/// (expanded: a driver's `ImagePath`); none when absent or of another type.
pub fn read_text(key: &str, value: &str) -> Option<String> {
    read_string(key, value, RRF_RT_ANY)
}

/// The string value `value` of HKLM\\`key`; none when absent.
pub fn read_sz(key: &str, value: &str) -> Option<String> {
    read_string(key, value, RRF_RT_REG_SZ)
}

/// The REG_MULTI_SZ value `value` of HKLM\\`key`, its strings in order (a
/// device's `HardwareID`); none when absent or of another type.
pub fn read_multi_sz(key: &str, value: &str) -> Option<Vec<String>> {
    Key::open(HKEY_LOCAL_MACHINE, key).ok()?.get_multi(value)
}
