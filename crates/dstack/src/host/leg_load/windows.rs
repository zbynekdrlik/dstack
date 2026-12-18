// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The leg-load watch's Windows glue (dstack #425): the interface table
//! (`GetIfTable2`) as [`super::IfRow`]s and the interface stack
//! (`GetIfStackTable`); the leg's row is the adapter holding the device's
//! address (`GetAdaptersAddresses`' index), and the parent pick is
//! [`super::parent_row_stacked`] (tested on every OS). Windows-only,
//! so outside the mutation gate (`.cargo/mutants.toml`); CI builds it and
//! its Windows test reads the runner's table and loopback.

use std::net::Ipv4Addr;

use windows_sys::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetIfStackTable, GetIfTable2, MIB_IF_ROW2, MIB_IF_TABLE2, MIB_IFSTACK_ROW,
    MIB_IFSTACK_TABLE,
};

use super::{Counters, IfRow, Missed, Reading};

/// `InterfaceAndOperStatusFlags` bits (`MIB_IF_ROW2`).
const HARDWARE: u8 = 1 << 0;
const FILTER: u8 = 1 << 1;
const CONNECTOR: u8 = 1 << 2;

/// A table row as the parent pick reads it.
fn row_of(r: &MIB_IF_ROW2) -> IfRow {
    let flags = r.InterfaceAndOperStatusFlags._bitfield;
    let alias_len = r
        .Alias
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(r.Alias.len());
    let mac_len = (r.PhysicalAddressLength as usize).min(r.PhysicalAddress.len());
    IfRow {
        index: r.InterfaceIndex,
        name: String::from_utf16_lossy(&r.Alias[..alias_len]),
        mac: r.PhysicalAddress[..mac_len].to_vec(),
        hardware: flags & HARDWARE != 0,
        connector: flags & CONNECTOR != 0,
        filter: flags & FILTER != 0,
        counters: Counters {
            in_bytes: r.InOctets,
            out_bytes: r.OutOctets,
            in_packets: r.InUcastPkts.saturating_add(r.InNUcastPkts),
            in_dropped: r.InDiscards,
            in_missed: Missed::Count(r.InErrors),
        },
    }
}

/// Every row of the interface table; `None` when Windows refuses it.
pub fn rows() -> Option<Vec<IfRow>> {
    let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    // SAFETY: a valid out pointer; the call allocates the table.
    if unsafe { GetIfTable2(&mut table) } != 0 || table.is_null() {
        return None;
    }
    // SAFETY: the call returned a valid table of `NumEntries` rows, laid
    // out after its count (the 1-row array is a C flexible array member, so
    // the base pointer comes from the whole table, not the array, as in
    // media::bypass); it stays valid until FreeMibTable.
    let out = unsafe {
        let base = std::ptr::addr_of!((*table).Table).cast::<MIB_IF_ROW2>();
        std::slice::from_raw_parts(base, (*table).NumEntries as usize)
            .iter()
            .map(row_of)
            .collect()
    };
    // SAFETY: the table GetIfTable2 allocated, freed once; nothing of it
    // is kept (the rows were copied out).
    unsafe { FreeMibTable(table.cast()) };
    Some(out)
}

/// The interface stack's `(higher, lower)` index pairs; `None` when
/// Windows refuses it.
pub fn stack() -> Option<Vec<(u32, u32)>> {
    let mut table: *mut MIB_IFSTACK_TABLE = std::ptr::null_mut();
    // SAFETY: a valid out pointer; the call allocates the table.
    if unsafe { GetIfStackTable(&mut table) } != 0 || table.is_null() {
        return None;
    }
    // SAFETY: as in `rows`: `NumEntries` rows laid out after the count,
    // valid until FreeMibTable; the base pointer from the whole table.
    let out = unsafe {
        let base = std::ptr::addr_of!((*table).Table).cast::<MIB_IFSTACK_ROW>();
        std::slice::from_raw_parts(base, (*table).NumEntries as usize)
            .iter()
            .map(|r| (r.HigherLayerInterfaceIndex, r.LowerLayerInterfaceIndex))
            .collect()
    };
    // SAFETY: the table GetIfStackTable allocated, freed once; the pairs
    // were copied out.
    unsafe { FreeMibTable(table.cast()) };
    Some(out)
}

/// The reading of the leg holding `ip`; `None` when no adapter holds it or
/// Windows refuses the interface table. A refused stack leaves the MAC
/// pick ([`super::parent_row`]).
pub fn read(ip: Ipv4Addr) -> Option<Reading> {
    let (_, _, _, index, _) = crate::host::windows::win_nic::of_with_index(ip).ok()?;
    super::reading_stacked(&rows()?, &stack().unwrap_or_default(), index)
}
