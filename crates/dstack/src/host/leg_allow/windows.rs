// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The approved-programs filter's WFP calls (dstack #629): [`Wfp`], the
//! [`super::cli::Os`] of a Windows PC. Glue only, outside the mutation
//! gate (`.cargo/mutants.toml`): what to install, the gate and the
//! read-back are `super`'s (tested on every OS); the calls themselves were
//! tried in `examples/wfp_spike.rs` on a non-production PC. Needs an
//! elevated process (the Base Filtering Engine refuses an unelevated one).
//!
//! The objects: our provider ([`super::PROVIDER`]), our sublayer
//! ([`super::SUBLAYER`]) under it, and the filters, each with our provider
//! key and its [`super::Filter::describe`] as its description, which is
//! how [`Wfp::read`] finds them and what [`super::compare`] reads. An
//! install deletes every one of ours first, in the same transaction, so a
//! failure leaves the PC as it was.

use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{
    CloseHandle, FWP_E_PROVIDER_NOT_FOUND, FWP_E_SUBLAYER_NOT_FOUND, HANDLE,
};
use windows_sys::Win32::NetworkManagement::IpHelper::ConvertInterfaceIndexToLuid;
use windows_sys::Win32::NetworkManagement::Ndis::NET_LUID_LH;
use windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::*;
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::core::GUID;

use super::cli::Os;
use super::{Action, Bound, Filter, Layer, Leg, On, PROVIDER, Read, SUBLAYER, SUBLAYER_WEIGHT};

/// `RPC_C_AUTHN_WINNT`: the engine's authentication service.
const RPC_C_AUTHN_WINNT: u32 = 10;
/// IP protocol numbers the Blocks name.
const TCP: u8 = 6;
const UDP: u8 = 17;
/// The name every object of ours shows.
const NAME: &str = "dstack leg-allow (dstack #629)";

const PROVIDER_KEY: GUID = GUID::from_u128(PROVIDER);
const SUBLAYER_KEY: GUID = GUID::from_u128(SUBLAYER);

/// Whether two GUIDs are equal (windows-sys's has no `PartialEq`).
fn same(a: &GUID, b: &GUID) -> bool {
    (a.data1, a.data2, a.data3, a.data4) == (b.data1, b.data2, b.data3, b.data4)
}

/// A NUL-terminated wide string.
fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// A wide NUL-terminated string's text; empty for null.
///
/// # Safety
/// `p` is null or a NUL-terminated UTF-16 string.
unsafe fn text(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    // SAFETY: the string ends at its NUL, read up to it.
    while unsafe { *p.add(n) } != 0 {
        n += 1;
    }
    // SAFETY: `n` u16s, read above.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) })
}

/// `rc` as a result: 0 is success, else the call's name and code.
fn check(what: &str, rc: u32) -> Result<(), String> {
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("{what} failed (0x{rc:08x})"))
    }
}

/// The WFP key of a plan's layer.
fn layer_key(layer: Layer) -> GUID {
    match layer {
        Layer::BindV4 => FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V4,
        Layer::ConnectV4 => FWPM_LAYER_ALE_AUTH_CONNECT_V4,
        Layer::RecvV4 => FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V4,
        Layer::BindV6 => FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V6,
        Layer::ConnectV6 => FWPM_LAYER_ALE_AUTH_CONNECT_V6,
        Layer::RecvV6 => FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V6,
    }
}

/// Whether a plan's layer is an IPv6 one.
fn v6(layer: Layer) -> bool {
    matches!(layer, Layer::BindV6 | Layer::ConnectV6 | Layer::RecvV6)
}

/// A condition's value, kept alive (and freed) while its filter is added.
enum Value {
    U8(u8),
    U32(u32),
    /// Flags of which none may be set.
    NoFlag(u32),
    U64(Box<u64>),
    Bytes16(Box<FWP_BYTE_ARRAY16>),
    /// An application id WFP allocated (`FwpmGetAppIdFromFileName0`).
    AppId(*mut FWP_BYTE_BLOB),
}

impl Drop for Value {
    fn drop(&mut self) {
        if let Value::AppId(blob) = self {
            let mut p = (*blob).cast::<core::ffi::c_void>();
            // SAFETY: a blob WFP allocated, freed once.
            unsafe { FwpmFreeMemory0(&mut p) };
        }
    }
}

/// A filter's condition on `field` matching `v`.
fn condition(field: GUID, v: &Value) -> FWPM_FILTER_CONDITION0 {
    let mut c = FWPM_FILTER_CONDITION0 {
        fieldKey: field,
        matchType: FWP_MATCH_EQUAL,
        ..Default::default()
    };
    match v {
        Value::U8(x) => {
            c.conditionValue.r#type = FWP_UINT8;
            c.conditionValue.Anonymous.uint8 = *x;
        }
        Value::U32(x) => {
            c.conditionValue.r#type = FWP_UINT32;
            c.conditionValue.Anonymous.uint32 = *x;
        }
        Value::NoFlag(x) => {
            c.matchType = FWP_MATCH_FLAGS_NONE_SET;
            c.conditionValue.r#type = FWP_UINT32;
            c.conditionValue.Anonymous.uint32 = *x;
        }
        Value::U64(x) => {
            c.conditionValue.r#type = FWP_UINT64;
            c.conditionValue.Anonymous.uint64 = (&**x as *const u64).cast_mut();
        }
        Value::Bytes16(x) => {
            c.conditionValue.r#type = FWP_BYTE_ARRAY16_TYPE;
            c.conditionValue.Anonymous.byteArray16 = (&**x as *const FWP_BYTE_ARRAY16).cast_mut();
        }
        Value::AppId(b) => {
            c.conditionValue.r#type = FWP_BYTE_BLOB_TYPE;
            c.conditionValue.Anonymous.byteBlob = *b;
        }
    }
    c
}

/// A program's WFP application id.
fn app_id(path: &str) -> Result<Value, String> {
    let w = wide(path);
    let mut blob: *mut FWP_BYTE_BLOB = std::ptr::null_mut();
    // SAFETY: a NUL-terminated path; WFP allocates the blob (freed by
    // `Value`'s drop).
    check(&format!("the application id of {path}"), unsafe {
        FwpmGetAppIdFromFileName0(w.as_ptr(), &mut blob)
    })?;
    Ok(Value::AppId(blob))
}

/// An open engine session; closed (with a dynamic session's objects) on
/// drop.
struct Session(HANDLE);

impl Session {
    /// Opens a session: `dynamic` objects live as long as it.
    fn open(dynamic: bool) -> Result<Session, String> {
        let mut name = wide(NAME);
        let mut s = FWPM_SESSION0 {
            flags: if dynamic {
                FWPM_SESSION_FLAG_DYNAMIC
            } else {
                0
            },
            ..Default::default()
        };
        s.displayData.name = name.as_mut_ptr();
        let mut engine: HANDLE = std::ptr::null_mut();
        // SAFETY: the session struct and its name outlive the call.
        check("FwpmEngineOpen0 (run dleg elevated)", unsafe {
            FwpmEngineOpen0(
                std::ptr::null(),
                RPC_C_AUTHN_WINNT,
                std::ptr::null(),
                &s,
                &mut engine,
            )
        })?;
        Ok(Session(engine))
    }

    /// Our filters: their ids and as [`Read`].
    fn ours(&self) -> Result<Vec<(u64, Read)>, String> {
        let mut handle: HANDLE = std::ptr::null_mut();
        // SAFETY: no template (every filter); an out parameter.
        check("FwpmFilterCreateEnumHandle0", unsafe {
            FwpmFilterCreateEnumHandle0(self.0, std::ptr::null(), &mut handle)
        })?;
        let mut out = Vec::new();
        let result = loop {
            let mut entries: *mut *mut FWPM_FILTER0 = std::ptr::null_mut();
            let mut n = 0u32;
            // SAFETY: the enum handle above; WFP allocates the entries.
            let rc = unsafe { FwpmFilterEnum0(self.0, handle, 256, &mut entries, &mut n) };
            if let Err(e) = check("FwpmFilterEnum0", rc) {
                break Err(e);
            }
            for i in 0..n as usize {
                // SAFETY: `n` filter pointers WFP returned.
                let f = unsafe { &**entries.add(i) };
                // SAFETY: a provider key pointer WFP returned, or null.
                let mine =
                    !f.providerKey.is_null() && same(unsafe { &*f.providerKey }, &PROVIDER_KEY);
                if mine {
                    out.push((
                        f.filterId,
                        Read {
                            // SAFETY: WFP's NUL-terminated description, or null.
                            description: unsafe { text(f.displayData.description) },
                            disabled: f.flags & FWPM_FILTER_FLAG_DISABLED != 0,
                            persistent: f.flags & FWPM_FILTER_FLAG_PERSISTENT != 0,
                        },
                    ));
                }
            }
            let mut p = entries.cast::<core::ffi::c_void>();
            // SAFETY: the entries WFP allocated, freed once.
            unsafe { FwpmFreeMemory0(&mut p) };
            if n < 256 {
                break Ok(());
            }
        };
        // SAFETY: the enum handle opened above, closed once.
        unsafe { FwpmFilterDestroyEnumHandle0(self.0, handle) };
        result.map(|()| out)
    }

    /// Deletes our filters, sublayer and provider (inside the caller's
    /// transaction); the filters' count.
    fn delete_ours(&self) -> Result<usize, String> {
        let ours = self.ours()?;
        for (id, r) in &ours {
            // SAFETY: an id WFP gave.
            check(&format!("deleting {}", r.description), unsafe {
                FwpmFilterDeleteById0(self.0, *id)
            })?;
        }
        // SAFETY: our keys; absent is fine.
        let rc = unsafe { FwpmSubLayerDeleteByKey0(self.0, &SUBLAYER_KEY) };
        if rc != FWP_E_SUBLAYER_NOT_FOUND as u32 {
            check("FwpmSubLayerDeleteByKey0", rc)?;
        }
        // SAFETY: as above.
        let rc = unsafe { FwpmProviderDeleteByKey0(self.0, &PROVIDER_KEY) };
        if rc != FWP_E_PROVIDER_NOT_FOUND as u32 {
            check("FwpmProviderDeleteByKey0", rc)?;
        }
        Ok(ours.len())
    }

    /// Runs `work` in a transaction: committed when it succeeds, aborted
    /// (nothing changed) when it fails.
    fn transaction<T>(&self, work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        // SAFETY: our engine handle.
        check("FwpmTransactionBegin0", unsafe {
            FwpmTransactionBegin0(self.0, 0)
        })?;
        match work() {
            Ok(v) => {
                // SAFETY: as above.
                let rc = unsafe { FwpmTransactionCommit0(self.0) };
                if let Err(e) = check("FwpmTransactionCommit0", rc) {
                    return Err(format!("{e}{}", self.abort()));
                }
                Ok(v)
            }
            Err(e) => Err(format!("{e}{}", self.abort())),
        }
    }

    /// Aborts the open transaction: empty when WFP took the abort, else the
    /// error to append (the changes may then outlive this session).
    fn abort(&self) -> String {
        // SAFETY: our engine handle, inside the transaction begun above.
        let rc = unsafe { FwpmTransactionAbort0(self.0) };
        match check("FwpmTransactionAbort0", rc) {
            Ok(()) => String::new(),
            Err(e) => format!("; and the abort failed: {e}"),
        }
    }

    /// Adds our provider and sublayer and the `plan`'s filters, `persistent`
    /// or not (inside the caller's transaction).
    fn add(&self, plan: &[Filter], persistent: bool) -> Result<(), String> {
        let mut name = wide(NAME);
        let mut key = PROVIDER_KEY;
        let mut provider = FWPM_PROVIDER0 {
            providerKey: PROVIDER_KEY,
            flags: if persistent {
                FWPM_PROVIDER_FLAG_PERSISTENT
            } else {
                0
            },
            ..Default::default()
        };
        provider.displayData.name = name.as_mut_ptr();
        // SAFETY: the struct and its name outlive the call; no descriptor.
        check("FwpmProviderAdd0", unsafe {
            FwpmProviderAdd0(self.0, &provider, std::ptr::null_mut())
        })?;
        let mut sub = FWPM_SUBLAYER0 {
            subLayerKey: SUBLAYER_KEY,
            providerKey: &mut key,
            weight: SUBLAYER_WEIGHT,
            flags: if persistent {
                FWPM_SUBLAYER_FLAG_PERSISTENT
            } else {
                0
            },
            ..Default::default()
        };
        sub.displayData.name = name.as_mut_ptr();
        // SAFETY: as above.
        check("FwpmSubLayerAdd0", unsafe {
            FwpmSubLayerAdd0(self.0, &sub, std::ptr::null_mut())
        })?;
        for f in plan {
            self.filter(f, persistent, &mut key)?;
        }
        Ok(())
    }

    /// Adds one filter.
    fn filter(&self, f: &Filter, persistent: bool, provider: &mut GUID) -> Result<(), String> {
        let ipv6 = v6(f.layer);
        let mut values: Vec<(GUID, Value)> = Vec::new();
        match &f.action {
            Action::Block(on) => {
                values.push((FWPM_CONDITION_IP_PROTOCOL, Value::U8(UDP)));
                values.push((FWPM_CONDITION_IP_PROTOCOL, Value::U8(TCP)));
                if matches!(on, On::Named(_)) {
                    values.push((
                        FWPM_CONDITION_FLAGS,
                        Value::NoFlag(FWP_CONDITION_FLAG_IS_WILDCARD_BIND),
                    ));
                }
                values.push(match on {
                    On::Address(a) | On::Named(a) if ipv6 => (
                        FWPM_CONDITION_IP_LOCAL_ADDRESS,
                        Value::Bytes16(Box::new(FWP_BYTE_ARRAY16 {
                            byteArray16: a.to_ipv6_mapped().octets(),
                        })),
                    ),
                    On::Address(a) | On::Named(a) => {
                        (FWPM_CONDITION_IP_LOCAL_ADDRESS, Value::U32(u32::from(*a)))
                    }
                    On::Interface(luid) => (
                        FWPM_CONDITION_IP_LOCAL_INTERFACE,
                        Value::U64(Box::new(*luid)),
                    ),
                });
            }
            Action::Permit(path) => values.push((FWPM_CONDITION_ALE_APP_ID, app_id(path)?)),
        }
        let mut conditions: Vec<FWPM_FILTER_CONDITION0> =
            values.iter().map(|(k, v)| condition(*k, v)).collect();
        let mut name = wide(NAME);
        let mut description = wide(&f.describe());
        let mut filter = FWPM_FILTER0 {
            flags: if persistent {
                FWPM_FILTER_FLAG_PERSISTENT
            } else {
                0
            },
            providerKey: provider,
            layerKey: layer_key(f.layer),
            subLayerKey: SUBLAYER_KEY,
            numFilterConditions: u32::try_from(conditions.len()).unwrap_or(0),
            filterCondition: conditions.as_mut_ptr(),
            ..Default::default()
        };
        filter.displayData.name = name.as_mut_ptr();
        filter.displayData.description = description.as_mut_ptr();
        filter.weight.r#type = FWP_UINT8;
        filter.weight.Anonymous.uint8 = f.weight();
        filter.action.r#type = match f.action {
            Action::Block(_) => FWP_ACTION_BLOCK,
            Action::Permit(_) => FWP_ACTION_PERMIT,
        };
        let mut id = 0u64;
        // SAFETY: every pointer in `filter` (names, conditions, their
        // values in `values`, the provider key) lives until this returns.
        check(&format!("adding {}", f.describe()), unsafe {
            FwpmFilterAdd0(self.0, &filter, std::ptr::null_mut(), &mut id)
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the engine handle opened in `open`, closed once.
        unsafe { FwpmEngineClose0(self.0) };
    }
}

/// The interface index of the adapter holding `ip`.
fn index_of(ip: Ipv4Addr) -> Result<u32, String> {
    crate::host::windows::win_nic::of_with_index(ip).map(|(_, _, _, index, _)| index)
}

/// The LUID of the interface holding `ip`.
fn luid_of(ip: Ipv4Addr) -> Result<u64, String> {
    luid_at(index_of(ip)?)
}

/// The LUID of the interface `index`.
pub fn luid_at(index: u32) -> Result<u64, String> {
    let mut luid = NET_LUID_LH { Value: 0 };
    // SAFETY: an out parameter.
    let rc = unsafe { ConvertInterfaceIndexToLuid(index, &mut luid) };
    check("ConvertInterfaceIndexToLuid", rc)?;
    // SAFETY: Value is the whole union.
    Ok(unsafe { luid.Value })
}

/// The file an install writes its leg to, beside the default list.
const RECORD: &str = "leg-allow.leg";

/// `%ProgramData%\\dstack\\<name>`.
fn in_data(name: &str) -> PathBuf {
    let data = std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into());
    PathBuf::from(data).join("dstack").join(name)
}

/// The leg the last persistent install wrote down ([`Os::recorded`]), read
/// without elevation.
pub fn recorded() -> Result<Option<String>, String> {
    let path = in_data(RECORD);
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// A process's executable's full path; `None` when it cannot be opened.
fn image_path(pid: u32) -> Option<String> {
    // SAFETY: a plain open by pid; null is a refusal.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    // SAFETY: `path` holds `len` writable u16s.
    let named = unsafe {
        QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut len)
    };
    // SAFETY: the handle opened above, closed once.
    unsafe { CloseHandle(handle) };
    (named != 0).then(|| String::from_utf16_lossy(&path[..len as usize]))
}

/// A Windows PC's side of `dleg`. A trial's session lives in it until
/// [`Os::end`] (or its drop).
#[derive(Default)]
pub struct Wfp {
    trial: Option<Session>,
}

impl Wfp {
    pub fn new() -> Wfp {
        Wfp::default()
    }

    /// The trial's session, or a new one for one call.
    fn with<T>(&self, work: impl FnOnce(&Session) -> Result<T, String>) -> Result<T, String> {
        match &self.trial {
            Some(s) => work(s),
            None => work(&Session::open(false)?),
        }
    }
}

impl Os for Wfp {
    fn read_list(&mut self, path: &Path) -> Result<String, String> {
        std::fs::read_to_string(path).map_err(|e| e.to_string())
    }

    fn default_list(&self) -> PathBuf {
        in_data("leg-allow.txt")
    }

    fn luid(&mut self, ip: Ipv4Addr) -> Result<u64, String> {
        luid_of(ip)
    }

    fn bound(&mut self, ip: Ipv4Addr) -> Result<Vec<Bound>, String> {
        let pids = crate::traffic::windows::owners_on(ip);
        Ok(pids
            .into_iter()
            .map(|pid| Bound {
                pid,
                path: image_path(pid),
            })
            .collect())
    }

    fn install(&mut self, plan: &[Filter], persistent: bool) -> Result<(), String> {
        let session = Session::open(!persistent)?;
        session.transaction(|| {
            session.delete_ours()?;
            session.add(plan, persistent)
        })?;
        if !persistent {
            self.trial = Some(session);
        }
        Ok(())
    }

    fn read(&mut self) -> Result<Vec<Read>, String> {
        self.with(|s| Ok(s.ours()?.into_iter().map(|(_, r)| r).collect()))
    }

    fn elsewhere(&mut self) -> Result<(), String> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .map_err(|e| format!("a listener on 127.0.0.1: {e}"))?;
        let to = listener.local_addr().map_err(|e| e.to_string())?;
        let limit = std::time::Duration::from_secs(2);
        TcpStream::connect_timeout(&to, limit).map_err(|e| format!("a connect to {to}: {e}"))?;

        let udp = |what: &str, e: std::io::Error| format!("UDP on 127.0.0.1, {what}: {e}");
        let heard = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| udp("a receiver", e))?;
        let to = heard.local_addr().map_err(|e| udp("its address", e))?;
        heard
            .set_read_timeout(Some(limit))
            .map_err(|e| udp("its wait", e))?;
        UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
            .and_then(|s| s.send_to(&[1], to))
            .map_err(|e| udp("a send", e))?;
        heard
            .recv(&mut [0; 4])
            .map(drop)
            .map_err(|e| udp("nothing arrived", e))
    }

    fn way_out(&mut self) -> Option<Ipv4Addr> {
        // A UDP connect sends nothing; it only picks the route.
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
        socket.connect((Ipv4Addr::new(1, 1, 1, 1), 9)).ok()?;
        match socket.local_addr().ok()?.ip() {
            std::net::IpAddr::V4(ip) => Some(ip),
            std::net::IpAddr::V6(_) => None,
        }
    }

    fn hold(&mut self, secs: u64) {
        std::thread::sleep(std::time::Duration::from_secs(secs));
    }

    fn end(&mut self) {
        self.trial = None;
    }

    fn remove(&mut self) -> Result<usize, String> {
        let session = Session::open(false)?;
        session.transaction(|| session.delete_ours())
    }

    fn record(&mut self, leg: Option<Leg>) -> Result<(), String> {
        let path = in_data(RECORD);
        let done = match leg {
            Some(leg) => path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| {
                    // Whole or not there: a device may read it any time.
                    let new = in_data("leg-allow.leg.new");
                    std::fs::write(&new, leg.to_string())?;
                    std::fs::rename(&new, &path)
                }),
            None => match std::fs::remove_file(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                r => r,
            },
        };
        done.map_err(|e| format!("{}: {e}", path.display()))
    }

    fn recorded(&mut self) -> Result<Option<String>, String> {
        recorded()
    }
}
