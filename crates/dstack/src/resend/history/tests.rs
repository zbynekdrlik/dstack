// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

const FPP: u16 = 32;

fn dest(port: u16) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::new(10, 1, 2, 3), port)
}

/// A packet of `len` bytes whose every byte tells its stamp and place.
fn packet(stamp: u64, len: usize) -> Vec<u8> {
    (0..len).map(|i| (stamp as usize * 31 + i) as u8).collect()
}

fn leased() -> History {
    let h = History::new();
    h.lease(0, true);
    h
}

#[test]
fn a_kept_packet_is_found_byte_for_byte() {
    let h = leased();
    let kept = h.keeping(0).expect("leased");
    let mut out = [0u8; MAX_RESENT_PACKET];
    // Lengths around a word's edge, and the largest.
    for (k, len) in [9usize, 15, 16, 17, 201, MAX_RESENT_PACKET]
        .into_iter()
        .enumerate()
    {
        let stamp = 96_000 + k as u64 * u64::from(FPP);
        let p = packet(stamp, len);
        assert!(kept.keep(stamp, FPP, dest(1), &p));
        assert_eq!(kept.find(stamp, FPP, dest(1), &mut out), Found::Kept(len));
        assert_eq!(&out[..len], &p[..], "length {len}");
    }
}

#[test]
fn a_packet_sent_elsewhere_or_another_stamp_is_missing() {
    let h = leased();
    let kept = h.kept(0).unwrap();
    let mut out = [0u8; MAX_RESENT_PACKET];
    kept.keep(3200, FPP, dest(1), &packet(3200, 100));
    assert_eq!(kept.find(3200, FPP, dest(2), &mut out), Found::Missing);
    let other_ip = SocketAddrV4::new(Ipv4Addr::new(10, 1, 2, 4), 1);
    assert_eq!(kept.find(3200, FPP, other_ip, &mut out), Found::Missing);
    // The stamp a whole ring later picks the same entry but is not it.
    let later = 3200 + HISTORY as u64 * u64::from(FPP);
    assert_eq!(kept.find(later, FPP, dest(1), &mut out), Found::Missing);
    // An entry never written is missing too.
    assert_eq!(kept.find(0, FPP, dest(1), &mut out), Found::Missing);
    assert_eq!(kept.find(3200, FPP, dest(1), &mut out), Found::Kept(100));
}

#[test]
fn the_ring_keeps_the_last_256_packets() {
    let h = leased();
    let kept = h.kept(0).unwrap();
    let mut out = [0u8; MAX_RESENT_PACKET];
    let n = HISTORY as u64 + 10;
    for i in 0..n {
        kept.keep(i * u64::from(FPP), FPP, dest(1), &packet(i, 64));
    }
    for i in 0..10 {
        let s = i * u64::from(FPP);
        assert_eq!(
            kept.find(s, FPP, dest(1), &mut out),
            Found::Missing,
            "{i} overwritten"
        );
    }
    for i in 10..n {
        let s = i * u64::from(FPP);
        assert_eq!(
            kept.find(s, FPP, dest(1), &mut out),
            Found::Kept(64),
            "{i} kept"
        );
        assert_eq!(&out[..64], &packet(i, 64)[..]);
    }
}

#[test]
fn a_packet_too_large_for_a_resend_or_no_fpp_is_not_kept() {
    let h = leased();
    let kept = h.kept(0).unwrap();
    let mut out = [0u8; MAX_RESENT_PACKET];
    assert!(!kept.keep(0, FPP, dest(1), &packet(0, MAX_RESENT_PACKET + 1)));
    assert_eq!(kept.find(0, FPP, dest(1), &mut out), Found::Missing);
    assert!(!kept.keep(0, 0, dest(1), &packet(0, 10)));
    assert_eq!(kept.find(0, 0, dest(1), &mut out), Found::Missing);
}

#[test]
fn packets_are_kept_only_while_the_slot_is_leased() {
    let h = History::new();
    assert!(h.keeping(3).is_none(), "no lease, no ring");
    assert!(h.kept(3).is_none(), "nothing allocated before a lease");
    assert!(!h.leased(3));
    h.lease(3, true);
    assert!(h.leased(3));
    assert!(h.keeping(3).is_some());
    assert!(h.keeping(2).is_none(), "another slot stays off");
    h.lease(3, false);
    assert!(!h.leased(3));
    assert!(h.keeping(3).is_none(), "an ended lease keeps nothing");
    assert!(h.kept(3).is_some(), "the ring stays for the server's reads");
    // A slot past the flows is ignored, never a panic.
    h.lease(MAX_FLOWS, true);
    assert!(h.keeping(MAX_FLOWS).is_none());
    assert!(h.kept(MAX_FLOWS).is_none());
    assert!(!h.leased(MAX_FLOWS));
}

#[test]
fn a_second_lease_keeps_the_ring_and_what_it_holds() {
    let h = leased();
    let mut out = [0u8; MAX_RESENT_PACKET];
    h.keeping(0).unwrap().keep(64, FPP, dest(1), &packet(2, 50));
    h.lease(0, false);
    h.lease(0, true);
    assert_eq!(
        h.keeping(0).unwrap().find(64, FPP, dest(1), &mut out),
        Found::Kept(50)
    );
}

#[test]
fn destination_words_differ_by_address_and_port_and_are_never_0() {
    let a = dest_word(dest(1));
    assert_ne!(a, 0);
    assert_ne!(dest_word(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)), 0);
    assert_ne!(a, dest_word(dest(2)));
    assert_ne!(
        a,
        dest_word(SocketAddrV4::new(Ipv4Addr::new(10, 1, 2, 4), 1))
    );
    assert_eq!(a, (1 << 48) + (0x0a01_0203 << 16) + 1);
}

/// A writer rewrites the same entries while a reader reads them: every
/// read is either the whole packet of the stamp asked for, missing, or
/// torn; never a mix of two writes. The reader starts once the writer has
/// written (a thread can start late) and reads until it has 200 whole
/// reads or 10 s passed.
#[test]
fn a_read_never_mixes_two_writes() {
    use std::sync::atomic::AtomicU64;
    let h = Arc::new(leased());
    let stop = Arc::new(AtomicBool::new(false));
    let writes = Arc::new(AtomicU64::new(0));
    let writer = {
        let (h, stop, writes) = (Arc::clone(&h), Arc::clone(&stop), Arc::clone(&writes));
        std::thread::spawn(move || {
            let kept = h.kept(0).unwrap();
            let mut i = 0u64;
            while !stop.load(Ordering::Relaxed) {
                // Two stamps a ring apart share an entry.
                let s = (i % 2) * HISTORY as u64 * u64::from(FPP);
                kept.keep(s, FPP, dest(1), &vec![(i % 2) as u8 + 1; 800]);
                i += 1;
                writes.fetch_add(1, Ordering::Relaxed);
            }
        })
    };
    let start = std::time::Instant::now();
    let deadline = std::time::Duration::from_secs(10);
    while writes.load(Ordering::Relaxed) == 0 {
        assert!(start.elapsed() < deadline, "the writer never wrote");
        std::thread::yield_now();
    }
    let kept = h.kept(0).unwrap();
    let mut out = [0u8; MAX_RESENT_PACKET];
    let mut whole = 0;
    let mut k = 0u64;
    while whole < 200 && start.elapsed() < deadline {
        let s = (k % 2) * HISTORY as u64 * u64::from(FPP);
        if let Found::Kept(len) = kept.find(s, FPP, dest(1), &mut out) {
            assert_eq!(len, 800);
            let want = (k % 2) as u8 + 1;
            assert!(out[..len].iter().all(|&b| b == want), "a mixed read");
            whole += 1;
        }
        k += 1;
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();
    assert!(whole > 0, "no whole read in 10 s");
}

#[test]
fn a_write_shorter_than_a_dante_header_is_not_kept() {
    let h = leased();
    let kept = h.kept(0).unwrap();
    let mut out = [0u8; MAX_RESENT_PACKET];
    assert!(!kept.keep(0, FPP, dest(1), &[]), "a failed write (0 bytes)");
    assert!(!kept.keep(0, FPP, dest(1), &packet(0, MEDIA_HEADER - 1)));
    assert_eq!(kept.find(0, FPP, dest(1), &mut out), Found::Missing);
    assert!(kept.keep(0, FPP, dest(1), &packet(0, MEDIA_HEADER)));
    assert_eq!(
        kept.find(0, FPP, dest(1), &mut out),
        Found::Kept(MEDIA_HEADER)
    );
}

#[test]
fn the_newest_stamp_is_the_last_kept() {
    let h = leased();
    let kept = h.kept(0).unwrap();
    assert_eq!(kept.newest(), 0);
    kept.keep(6400, FPP, dest(1), &packet(1, 20));
    assert_eq!(kept.newest(), 6400);
    kept.keep(6432, FPP, dest(1), &packet(2, 20));
    assert_eq!(kept.newest(), 6432);
    // A packet not kept moves nothing.
    kept.keep(9999, FPP, dest(1), &packet(3, 2));
    assert_eq!(kept.newest(), 6432);
}
