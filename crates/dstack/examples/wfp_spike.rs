// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A trial of per-program filters under Windows Firewall (dstack #629):
//! whether WFP refuses a program that is not approved a bind, a send and a
//! receive on one local address, and lets an approved one through. It
//! touches nothing else: the filters live in a DYNAMIC session (WFP
//! removes them when this process exits, a crash included) and match one
//! UDP port only (`--port`, pick an unused one), so every other program
//! and port on the PC is untouched.
//!
//! - `wfp_spike guard <ip> <ifindex> <port> <allowed exe> <secs> <by>`
//!   (elevated): for `<secs>`, at each of ALE_RESOURCE_ASSIGNMENT_V4
//!   (bind), ALE_AUTH_CONNECT_V4 (send) and ALE_AUTH_RECV_ACCEPT_V4
//!   (receive), a Block at weight 0 and a Permit at weight 15 for
//!   `<allowed exe>` (ALE_APP_ID), in a sublayer of its own; `<by>` is
//!   `addr` (IP_LOCAL_ADDRESS = `<ip>`) or `iface` (IP_LOCAL_INTERFACE =
//!   the LUID of `<ifindex>`; the bind layer always by address).
//! - `wfp_spike bind <ip> <port>`: binds UDP `<ip>:<port>`.
//! - `wfp_spike send <ip> <dest ip> <port>`: from `<ip>:0` to the dest.
//! - `wfp_spike send-if <ip> <group> <port>`: from `0.0.0.0:0` with
//!   IP_MULTICAST_IF `<ip>` (a socket that never bound the address).
//! - `wfp_spike recv <ip> <group> <port> <secs>`: joins `<group>` on `<ip>`
//!   on a `0.0.0.0:<port>` socket and counts what arrives.
//! - `wfp_spike blast <ip> <group> <port> <secs>`: sends to the group from
//!   `<ip>` with the loop on, 20 a second (the receive trial's source).
//!
//! Each probe prints `ok ...` or `refused ... (<os error>)`; copy the binary
//! to two names (an approved and a foreign one) and run each probe as both.

#[cfg(not(windows))]
fn main() {
    eprintln!("wfp_spike runs on Windows only");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match win::run(&args) {
        Ok(()) => 0,
        Err(e) => {
            println!("refused {e}");
            1
        }
    };
    std::process::exit(code);
}

#[cfg(windows)]
mod win {
    use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
    use std::os::windows::ffi::OsStrExt;
    use std::time::{Duration, Instant};

    use socket2::{Domain, Protocol, Socket, Type};
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::NetworkManagement::IpHelper::ConvertInterfaceIndexToLuid;
    use windows_sys::Win32::NetworkManagement::Ndis::NET_LUID_LH;
    use windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::*;
    use windows_sys::core::GUID;

    const SUBLAYER: GUID = GUID::from_u128(0x6d2f_0c3a_629a_4e1b_9c6d_5a1e_0f62_9001);
    const RPC_C_AUTHN_WINNT: u32 = 10;

    fn arg<'a>(a: &'a [String], i: usize, what: &str) -> Result<&'a str, String> {
        a.get(i)
            .map(String::as_str)
            .ok_or_else(|| format!("missing {what}"))
    }
    fn ip(s: &str) -> Result<Ipv4Addr, String> {
        s.parse().map_err(|e| format!("{s}: {e}"))
    }
    fn num<T: std::str::FromStr>(s: &str) -> Result<T, String> {
        s.parse().map_err(|_| format!("{s}: not a number"))
    }

    pub fn run(a: &[String]) -> Result<(), String> {
        match arg(a, 0, "mode")? {
            "guard" => guard(
                ip(arg(a, 1, "ip")?)?,
                num(arg(a, 2, "ifindex")?)?,
                num(arg(a, 3, "port")?)?,
                arg(a, 4, "allowed exe")?,
                num(arg(a, 5, "secs")?)?,
                arg(a, 6, "by (addr|iface)")?,
            ),
            "bind" => {
                let at = SocketAddrV4::new(ip(arg(a, 1, "ip")?)?, num(arg(a, 2, "port")?)?);
                UdpSocket::bind(at).map_err(|e| format!("bind {at} ({e})"))?;
                println!("ok bind {at}");
                Ok(())
            }
            "send" => {
                let from = ip(arg(a, 1, "ip")?)?;
                let to = SocketAddrV4::new(ip(arg(a, 2, "dest")?)?, num(arg(a, 3, "port")?)?);
                let s = UdpSocket::bind(SocketAddrV4::new(from, 0))
                    .map_err(|e| format!("bind {from}:0 ({e})"))?;
                s.send_to(b"wfp_spike", to)
                    .map_err(|e| format!("send {from} -> {to} ({e})"))?;
                println!("ok send {from} -> {to}");
                Ok(())
            }
            "send-if" => {
                let via = ip(arg(a, 1, "ip")?)?;
                let to = SocketAddrV4::new(ip(arg(a, 2, "group")?)?, num(arg(a, 3, "port")?)?);
                let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
                    .map_err(|e| format!("socket ({e})"))?;
                s.set_multicast_if_v4(&via)
                    .map_err(|e| format!("IP_MULTICAST_IF {via} ({e})"))?;
                s.send_to(b"wfp_spike", &SocketAddr::V4(to).into())
                    .map_err(|e| format!("send-if {via} -> {to} ({e})"))?;
                println!("ok send-if 0.0.0.0 via {via} -> {to}");
                Ok(())
            }
            "recv" => {
                let on = ip(arg(a, 1, "ip")?)?;
                let group = ip(arg(a, 2, "group")?)?;
                let port: u16 = num(arg(a, 3, "port")?)?;
                let secs: u64 = num(arg(a, 4, "secs")?)?;
                let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
                    .map_err(|e| format!("socket ({e})"))?;
                s.set_reuse_address(true)
                    .map_err(|e| format!("reuse ({e})"))?;
                s.bind(&SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)).into())
                    .map_err(|e| format!("bind 0.0.0.0:{port} ({e})"))?;
                s.join_multicast_v4(&group, &on)
                    .map_err(|e| format!("join {group} on {on} ({e})"))?;
                let u: UdpSocket = s.into();
                u.set_read_timeout(Some(Duration::from_millis(200)))
                    .map_err(|e| format!("timeout ({e})"))?;
                let end = Instant::now() + Duration::from_secs(secs);
                let (mut got, mut buf) = (0u32, [0u8; 64]);
                while Instant::now() < end {
                    if u.recv_from(&mut buf).is_ok() {
                        got += 1;
                    }
                }
                println!("ok recv {group}:{port} on {on}: {got} datagrams in {secs} s");
                Ok(())
            }
            "blast" => {
                let from = ip(arg(a, 1, "ip")?)?;
                let to = SocketAddrV4::new(ip(arg(a, 2, "group")?)?, num(arg(a, 3, "port")?)?);
                let secs: u64 = num(arg(a, 4, "secs")?)?;
                let s = UdpSocket::bind(SocketAddrV4::new(from, 0))
                    .map_err(|e| format!("bind {from}:0 ({e})"))?;
                s.set_multicast_loop_v4(true)
                    .map_err(|e| format!("loop ({e})"))?;
                let (end, mut sent, mut failed) =
                    (Instant::now() + Duration::from_secs(secs), 0u32, 0u32);
                while Instant::now() < end {
                    match s.send_to(b"wfp_spike", to) {
                        Ok(_) => sent += 1,
                        Err(_) => failed += 1,
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                println!("ok blast {from} -> {to}: {sent} sent, {failed} refused");
                Ok(())
            }
            m => Err(format!("unknown mode {m}")),
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn check(what: &str, rc: u32) -> Result<(), String> {
        if rc == 0 {
            Ok(())
        } else {
            Err(format!("{what} failed (0x{rc:08x})"))
        }
    }

    /// One condition's value kept alive while the filter is added.
    enum Val {
        U16(u16),
        U32(u32),
        U64(Box<u64>),
        Blob(*mut FWP_BYTE_BLOB),
    }

    fn cond(field: GUID, v: &Val) -> FWPM_FILTER_CONDITION0 {
        let mut c = FWPM_FILTER_CONDITION0 {
            fieldKey: field,
            matchType: FWP_MATCH_EQUAL,
            ..Default::default()
        };
        match v {
            Val::U16(x) => {
                c.conditionValue.r#type = FWP_UINT16;
                c.conditionValue.Anonymous.uint16 = *x;
            }
            Val::U32(x) => {
                c.conditionValue.r#type = FWP_UINT32;
                c.conditionValue.Anonymous.uint32 = *x;
            }
            Val::U64(x) => {
                c.conditionValue.r#type = FWP_UINT64;
                c.conditionValue.Anonymous.uint64 = (&**x as *const u64).cast_mut();
            }
            Val::Blob(b) => {
                c.conditionValue.r#type = FWP_BYTE_BLOB_TYPE;
                c.conditionValue.Anonymous.byteBlob = *b;
            }
        }
        c
    }

    #[allow(clippy::too_many_arguments)]
    fn add(
        engine: HANDLE,
        name: &str,
        layer: GUID,
        permit: bool,
        conds: &[(GUID, &Val)],
    ) -> Result<(), String> {
        let mut c: Vec<FWPM_FILTER_CONDITION0> = conds.iter().map(|(f, v)| cond(*f, v)).collect();
        let mut wname = wide(name);
        let mut f = FWPM_FILTER0 {
            layerKey: layer,
            subLayerKey: SUBLAYER,
            numFilterConditions: u32::try_from(c.len()).unwrap_or(0),
            filterCondition: c.as_mut_ptr(),
            ..Default::default()
        };
        f.displayData.name = wname.as_mut_ptr();
        f.weight.r#type = FWP_UINT8;
        f.weight.Anonymous.uint8 = if permit { 15 } else { 0 };
        f.action.r#type = if permit {
            FWP_ACTION_PERMIT
        } else {
            FWP_ACTION_BLOCK
        };
        let mut id = 0u64;
        // SAFETY: every pointer in `f` (name, conditions and their values)
        // lives until this call returns.
        check(name, unsafe {
            FwpmFilterAdd0(engine, &f, std::ptr::null_mut(), &mut id)
        })?;
        println!("filter {name}: id {id}");
        Ok(())
    }

    fn guard(
        leg: Ipv4Addr,
        ifindex: u32,
        port: u16,
        allowed: &str,
        secs: u64,
        by: &str,
    ) -> Result<(), String> {
        let mut session = FWPM_SESSION0 {
            flags: FWPM_SESSION_FLAG_DYNAMIC,
            ..Default::default()
        };
        let mut sname = wide("dstack wfp_spike (#629)");
        session.displayData.name = sname.as_mut_ptr();
        let mut engine: HANDLE = std::ptr::null_mut();
        // SAFETY: the session struct and its name outlive the call.
        check("FwpmEngineOpen0", unsafe {
            FwpmEngineOpen0(
                std::ptr::null(),
                RPC_C_AUTHN_WINNT,
                std::ptr::null(),
                &session,
                &mut engine,
            )
        })?;
        let mut appid: *mut FWP_BYTE_BLOB = std::ptr::null_mut();
        let wexe = wide(allowed);
        // SAFETY: a NUL-terminated path; WFP allocates the blob.
        check("FwpmGetAppIdFromFileName0", unsafe {
            FwpmGetAppIdFromFileName0(wexe.as_ptr(), &mut appid)
        })?;
        let mut luid = NET_LUID_LH { Value: 0 };
        // SAFETY: an out parameter.
        let rc = unsafe { ConvertInterfaceIndexToLuid(ifindex, &mut luid) };
        check("ConvertInterfaceIndexToLuid", rc)?;
        // SAFETY: Value is the whole union.
        let luid = unsafe { luid.Value };
        let mut lname = wide("dstack wfp_spike sublayer");
        let mut sub = FWPM_SUBLAYER0 {
            subLayerKey: SUBLAYER,
            weight: u16::MAX,
            ..Default::default()
        };
        sub.displayData.name = lname.as_mut_ptr();
        // SAFETY: as above.
        check("FwpmTransactionBegin0", unsafe {
            FwpmTransactionBegin0(engine, 0)
        })?;
        check("FwpmSubLayerAdd0", unsafe {
            FwpmSubLayerAdd0(engine, &sub, std::ptr::null_mut())
        })?;
        let addr = Val::U32(u32::from(leg));
        let iface = Val::U64(Box::new(luid));
        let p = Val::U16(port);
        let app = Val::Blob(appid);
        let at = if by == "iface" {
            (FWPM_CONDITION_IP_LOCAL_INTERFACE, &iface)
        } else {
            (FWPM_CONDITION_IP_LOCAL_ADDRESS, &addr)
        };
        let bind_at = (FWPM_CONDITION_IP_LOCAL_ADDRESS, &addr);
        let layers = [
            (
                "bind",
                FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V4,
                bind_at,
                FWPM_CONDITION_IP_LOCAL_PORT,
            ),
            (
                "send",
                FWPM_LAYER_ALE_AUTH_CONNECT_V4,
                at,
                FWPM_CONDITION_IP_REMOTE_PORT,
            ),
            (
                "recv",
                FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V4,
                at,
                FWPM_CONDITION_IP_LOCAL_PORT,
            ),
        ];
        for (what, layer, on, port_field) in layers {
            add(
                engine,
                &format!("spike block {what}"),
                layer,
                false,
                &[on, (port_field, &p)],
            )?;
            add(
                engine,
                &format!("spike permit {what}"),
                layer,
                true,
                &[on, (port_field, &p), (FWPM_CONDITION_ALE_APP_ID, &app)],
            )?;
        }
        check("FwpmTransactionCommit0", unsafe {
            FwpmTransactionCommit0(engine)
        })?;
        println!("ok guard {leg} (by {by}, luid {luid}) port {port}: allowed {allowed}, {secs} s");
        std::thread::sleep(Duration::from_secs(secs));
        let mut blob = appid.cast::<core::ffi::c_void>();
        // SAFETY: the blob WFP allocated; the engine handle we opened. Closing
        // the dynamic session removes every filter and the sublayer.
        unsafe {
            FwpmFreeMemory0(&mut blob);
            FwpmEngineClose0(engine);
        }
        println!("ok guard ended: the session's filters are gone");
        Ok(())
    }
}
