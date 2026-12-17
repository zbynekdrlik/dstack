// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use super::*;

/// A store read holding one rule string `tag`.
fn store_of(tag: &str) -> Read {
    Read {
        rules: vec![tag.to_string()],
        profiles: Vec::new(),
    }
}

/// A fake registry: the stamps each call reads, in order (the last one
/// repeats), and the reads' results, in order.
struct Fake {
    stamps: RefCell<VecDeque<Stamps>>,
    last_stamps: RefCell<Stamps>,
    reads: RefCell<VecDeque<Result<Read, ReadError>>>,
    made: Cell<usize>,
}

impl Fake {
    fn new(stamps: &[u64], reads: Vec<Result<Read, ReadError>>) -> Self {
        Fake {
            stamps: RefCell::new(stamps.iter().map(|&s| vec![Some(s), None]).collect()),
            last_stamps: RefCell::new(Vec::new()),
            reads: RefCell::new(reads.into()),
            made: Cell::new(0),
        }
    }

    fn stamps(&self) -> Result<Stamps, String> {
        if let Some(s) = self.stamps.borrow_mut().pop_front() {
            *self.last_stamps.borrow_mut() = s;
        }
        Ok(self.last_stamps.borrow().clone())
    }

    fn read(&self) -> Result<Read, ReadError> {
        self.made.set(self.made.get() + 1);
        self.reads
            .borrow_mut()
            .pop_front()
            .expect("read more often than the test allows")
    }

    fn on(&self, store: &mut Store) -> Result<Read, String> {
        store.read(|| self.stamps(), || self.read())
    }
}

#[test]
fn an_unchanged_store_is_not_read_again() {
    let mut store = Store::new();
    let fake = Fake::new(&[7, 7, 7, 7, 7], vec![Ok(store_of("a"))]);
    assert_eq!(fake.on(&mut store), Ok(store_of("a")));
    assert_eq!(fake.made.get(), 1);
    // The same stamps: the last read, no new read.
    assert_eq!(fake.on(&mut store), Ok(store_of("a")));
    assert_eq!(fake.on(&mut store), Ok(store_of("a")));
    assert_eq!(fake.made.get(), 1);
}

#[test]
fn a_changed_store_is_read_again() {
    let mut store = Store::new();
    let fake = Fake::new(&[7, 7, 8, 8], vec![Ok(store_of("a")), Ok(store_of("b"))]);
    assert_eq!(fake.on(&mut store), Ok(store_of("a")));
    assert_eq!(fake.on(&mut store), Ok(store_of("b")));
    assert_eq!(fake.made.get(), 2);
    // An absent key that appears is a change too.
    let fake = Fake::new(&[], vec![Ok(store_of("c"))]);
    *fake.stamps.borrow_mut() = vec![vec![Some(8), Some(1)], vec![Some(8), Some(1)]].into();
    assert_eq!(fake.on(&mut store), Ok(store_of("c")));
}

#[test]
fn a_read_the_store_changed_under_is_made_again() {
    let mut store = Store::new();
    // Before 7, after 8 (a reinstall's new rules beside the old ones):
    // not kept; the second read's stamps hold.
    let fake = Fake::new(
        &[7, 8, 8],
        vec![Ok(store_of("torn")), Ok(store_of("whole"))],
    );
    assert_eq!(fake.on(&mut store), Ok(store_of("whole")));
    assert_eq!(fake.made.get(), 2);
    // The torn read was never kept: the next look at stamp 8 is the whole.
    let again = Fake::new(&[8], Vec::new());
    assert_eq!(again.on(&mut store), Ok(store_of("whole")));
    // A key that grew during the read (ERROR_MORE_DATA) is read again.
    let mut store = Store::new();
    let grew = Fake::new(
        &[1, 2, 2],
        vec![Err(ReadError::Changed), Ok(store_of("after"))],
    );
    assert_eq!(grew.on(&mut store), Ok(store_of("after")));
    assert_eq!(grew.made.get(), 2);
}

#[test]
fn a_store_that_keeps_changing_is_no_read() {
    let mut store = Store::new();
    let fake = Fake::new(
        &[1, 2, 3, 4],
        (0..TRIES).map(|_| Ok(store_of("x"))).collect(),
    );
    assert_eq!(
        fake.on(&mut store),
        Err("the firewall's store changed during each of 3 reads".to_string())
    );
    assert_eq!(fake.made.get(), TRIES);
    // Nothing kept: a quiet store afterwards is read.
    let quiet = Fake::new(&[4, 4], vec![Ok(store_of("y"))]);
    assert_eq!(quiet.on(&mut store), Ok(store_of("y")));
    assert_eq!(quiet.made.get(), 1);
}

#[test]
fn a_failed_read_or_stamp_is_the_reason_and_nothing_is_kept() {
    let mut store = Store::new();
    let fake = Fake::new(
        &[5, 5],
        vec![Err(ReadError::Failed("denied (5)".to_string()))],
    );
    assert_eq!(fake.on(&mut store), Err("denied (5)".to_string()));
    let ok = Fake::new(&[5, 5], vec![Ok(store_of("z"))]);
    assert_eq!(ok.on(&mut store), Ok(store_of("z")));
    assert_eq!(ok.made.get(), 1, "the failure was not kept as a read");
    let mut reads = 0;
    assert_eq!(
        store.read(
            || Err("GPO key (5)".to_string()),
            || {
                reads += 1;
                Ok(store_of("never"))
            }
        ),
        Err("GPO key (5)".to_string())
    );
    assert_eq!(reads, 0);
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
}

#[test]
fn value_data_decodes() {
    let mut sz = utf16("v2.33|Action=Block|");
    sz.extend([0, 0]);
    assert_eq!(text(&sz), "v2.33|Action=Block|");
    // No terminator, and an odd byte left over.
    let mut bare = utf16("ab");
    assert_eq!(text(&bare), "ab");
    bare.push(0x41);
    assert_eq!(text(&bare), "ab");
    let mut m = utf16("{A}");
    m.extend([0, 0]);
    m.extend(utf16("{B}"));
    m.extend([0, 0, 0, 0]);
    assert_eq!(multi(&m), ["{A}", "{B}"]);
    assert_eq!(dword(&[1, 0, 0, 0]), Some(1));
    assert_eq!(dword(&[0, 1, 0, 0]), Some(256));
    assert_eq!(dword(&[1, 0, 0]), None);
    assert_eq!(dword(&[1, 0, 0, 0, 0]), None);
}

#[test]
fn a_profile_reads_from_its_keys_values() {
    let local: Vec<Value> = vec![
        (
            "DisableNotifications".to_string(),
            REG_DWORD,
            vec![0, 0, 0, 0],
        ),
        ("enablefirewall".to_string(), REG_DWORD, vec![1, 0, 0, 0]),
        ("DisabledInterfaces".to_string(), REG_MULTI_SZ, {
            let mut m = utf16("{A}");
            m.extend([0, 0, 0, 0]);
            m
        }),
    ];
    let p = profile("Public", &local, None);
    assert_eq!(p.name, "Public");
    assert_eq!(p.enabled, Some(1));
    assert_eq!(p.disabled_interfaces, ["{A}"]);
    assert_eq!((p.policy_enabled, p.policy_merge), (None, None));
    // A group policy's values; a DWORD of another type is not one.
    let policy: Vec<Value> = vec![
        ("EnableFirewall".to_string(), REG_DWORD, vec![0, 0, 0, 0]),
        (
            "AllowLocalPolicyMerge".to_string(),
            REG_DWORD,
            vec![0, 0, 0, 0],
        ),
    ];
    let p = profile("Domain", &[], Some(&policy));
    assert_eq!(p.enabled, None);
    assert_eq!((p.policy_enabled, p.policy_merge), (Some(0), Some(0)));
    let odd: Vec<Value> = vec![("EnableFirewall".to_string(), REG_SZ, utf16("1"))];
    assert_eq!(profile("Domain", &odd, None).enabled, None);
    // DisabledInterfaces as one string, and of another type.
    for (kind, want) in [
        (REG_SZ, vec!["{A},{B}".to_string()]),
        (REG_EXPAND_SZ, vec!["{A},{B}".to_string()]),
        (REG_DWORD, Vec::new()),
    ] {
        let one: Vec<Value> = vec![("DisabledInterfaces".to_string(), kind, utf16("{A},{B}"))];
        assert_eq!(profile("Private", &one, None).disabled_interfaces, want);
    }
}

#[test]
fn only_a_key_not_found_is_an_absent_key() {
    assert_eq!(optional::<u8>(Ok(3)), Ok(Some(3)));
    assert_eq!(optional::<u8>(Err(NOT_FOUND)), Ok(None));
    // Access denied, a bad handle: an error, never "no policy".
    assert_eq!(optional::<u8>(Err(5)), Err(5));
    assert_eq!(optional::<u8>(Err(6)), Err(6));
}
