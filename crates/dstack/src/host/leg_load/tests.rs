// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use std::cell::Cell;
use std::path::Path;

use super::*;

const MINUTE: u64 = EVERY_NS;
/// Bytes in a minute that make `mbit` Mbit/s.
const fn bytes_min(mbit: u64) -> u64 {
    mbit * 1_000_000 / 8 * 60
}

fn c(in_bytes: u64, out_bytes: u64) -> Counters {
    Counters {
        in_bytes,
        out_bytes,
        ..Counters::default()
    }
}

fn vlan(leg: Counters, nic: Counters) -> Reading {
    Reading {
        mapping: Mapping {
            leg: "eth0.70".into(),
            nic: Some("eth0".into()),
        },
        leg,
        nic: Some(nic),
    }
}

fn bare(leg: Counters) -> Reading {
    Reading {
        mapping: Mapping {
            leg: "eth0".into(),
            nic: None,
        },
        leg,
        nic: None,
    }
}

#[test]
fn a_vlan_leg_on_a_busy_nic_is_heavy_with_the_other_traffic_apart() {
    // #425's shape: 6 Mbit/s of Dante, 216 on the NIC.
    let before = vlan(c(0, 0), c(0, 0));
    let mut leg = c(bytes_min(6), bytes_min(6));
    leg.in_packets = 60 * 3000;
    let mut nic = c(bytes_min(16), bytes_min(216));
    nic.in_packets = 60 * 20_000;
    nic.in_dropped = 7;
    nic.in_missed = Missed::Count(3);
    let load = judge(&before, &vlan(leg, nic), MINUTE).unwrap();
    assert_eq!(
        load,
        Load {
            dante: Rates {
                in_bits: 6_000_000,
                out_bits: 6_000_000
            },
            nic: Rates {
                in_bits: 16_000_000,
                out_bits: 216_000_000
            },
            other: Some(Rates {
                in_bits: 10_000_000,
                out_bits: 210_000_000
            }),
            nic_in_packets: 20_000,
            in_dropped: 7,
            in_missed: Missed::Count(3),
        }
    );
    assert!(load.heavy());
    assert_eq!(load.shown(), load.other.unwrap());
}

#[test]
fn heavy_either_way_only_above_the_bar() {
    let at = |inb: u64, outb: u64| {
        let load = judge(
            &vlan(c(0, 0), c(0, 0)),
            &vlan(c(0, 0), c(bytes_min(inb), bytes_min(outb))),
            MINUTE,
        )
        .unwrap();
        load.heavy()
    };
    assert!(!at(50, 50), "under the bar");
    assert!(!at(100, 100), "at the bar: not above it");
    assert!(at(101, 0), "in over the bar");
    assert!(at(0, 101), "out over the bar");
}

#[test]
fn a_leg_that_is_the_nic_has_no_other_traffic_and_shows_the_nic_s_rate() {
    let mut now = c(bytes_min(500), bytes_min(600));
    now.in_dropped = 4;
    now.in_missed = Missed::Count(2);
    now.in_packets = 60;
    let load = judge(&bare(c(0, 0)), &bare(now), MINUTE).unwrap();
    assert_eq!(load.other, None);
    assert!(!load.heavy(), "no other traffic to tell apart");
    let nic = Rates {
        in_bits: 500_000_000,
        out_bits: 600_000_000,
    };
    assert_eq!(load.nic, nic);
    assert_eq!(load.dante, nic);
    assert_eq!(load.shown(), nic);
    assert_eq!(
        (load.in_dropped, load.in_missed, load.nic_in_packets),
        (4, Missed::Count(2), 1)
    );
}

#[test]
fn a_counter_that_went_back_starts_the_window_again() {
    let full = Counters {
        in_bytes: 10,
        out_bytes: 10,
        in_packets: 10,
        in_dropped: 10,
        in_missed: Missed::Count(10),
    };
    let fields: [fn(&mut Counters); 5] = [
        |c| c.in_bytes = 9,
        |c| c.out_bytes = 9,
        |c| c.in_packets = 9,
        |c| c.in_dropped = 9,
        |c| c.in_missed = Missed::Count(9),
    ];
    for (i, back) in fields.iter().enumerate() {
        let mut lower = full;
        back(&mut lower);
        assert_eq!(lower.since(&full), None, "field {i}");
        assert_eq!(
            judge(&vlan(full, full), &vlan(lower, full), MINUTE),
            None,
            "leg {i}"
        );
        assert_eq!(
            judge(&vlan(full, full), &vlan(full, lower), MINUTE),
            None,
            "nic {i}"
        );
        assert_eq!(judge(&bare(full), &bare(lower), MINUTE), None, "bare {i}");
    }
    // A 32-bit counter's wrap reads the same.
    assert_eq!(
        judge(
            &vlan(c(0, 0), c(u64::from(u32::MAX), 0)),
            &vlan(c(0, 0), c(5, 0)),
            MINUTE
        ),
        None
    );
    assert_eq!(
        full.since(&c(1, 2)),
        Some(Counters {
            in_bytes: 9,
            out_bytes: 8,
            ..full
        })
    );
}

#[test]
fn no_time_or_another_mapping_judges_nothing() {
    let a = vlan(c(0, 0), c(0, 0));
    let b = vlan(c(1, 1), c(2, 2));
    assert_eq!(judge(&a, &b, 0), None, "zero elapsed time");
    assert!(judge(&a, &b, 1).is_some());
    let mut moved = b.clone();
    moved.mapping.nic = Some("eth1".into());
    assert_eq!(judge(&a, &moved, MINUTE), None, "another NIC");
    let mut gone = b.clone();
    gone.nic = None;
    assert_eq!(judge(&a, &gone, MINUTE), None, "the NIC's counters gone");
    let mut came = bare(c(0, 0));
    came.mapping = a.mapping.clone();
    assert_eq!(judge(&came, &b, MINUTE), None, "the NIC's counters came");
}

#[test]
fn rates_follow_the_elapsed_time_and_saturate() {
    let before = vlan(c(0, 0), c(0, 0));
    let now = vlan(c(0, 0), c(bytes_min(200), 0));
    let two = judge(&before, &now, 2 * MINUTE).unwrap();
    assert_eq!(two.nic.in_bits, 100_000_000);
    assert!(!two.heavy());
    let huge = vlan(c(0, 0), c(u64::MAX, 0));
    assert_eq!(judge(&before, &huge, 1).unwrap().nic.in_bits, u64::MAX);
    // The leg's count past the NIC's (a VLAN header's bytes) is no other
    // traffic, never a wrap.
    let odd = vlan(c(100, 100), c(90, 90));
    assert_eq!(
        judge(&before, &odd, 1_000_000_000).unwrap().other,
        Some(Rates::default())
    );
}

#[test]
fn mbit_keeps_one_decimal() {
    assert_eq!(mbit(209_500_000), 209.5);
    assert_eq!(mbit(5_999_999), 5.9);
    assert_eq!(mbit(99_999), 0.0);
    assert_eq!(mbit(100_000), 0.1);
}

/// An interface folder under `root` with its counters.
fn iface(root: &Path, name: &str, n: [u64; 5]) {
    let s = root.join(name).join("statistics");
    std::fs::create_dir_all(&s).unwrap();
    let files = [
        "rx_bytes",
        "tx_bytes",
        "rx_packets",
        "rx_dropped",
        "rx_missed_errors",
    ];
    for (f, v) in files.iter().zip(n) {
        std::fs::write(s.join(f), format!("{v}\n")).unwrap();
    }
}

fn lower(root: &Path, leg: &str, nic: &str) {
    std::fs::create_dir_all(root.join(leg).join(format!("lower_{nic}"))).unwrap();
}

#[test]
fn the_sys_reader_maps_a_vlan_to_its_one_lower_nic() {
    let root = tempfile::tempdir().unwrap();
    let r = root.path();
    iface(r, "eth0", [1, 2, 3, 4, 5]);
    iface(r, "eth0.70", [6, 7, 8, 9, 10]);
    lower(r, "eth0.70", "eth0");
    let got = read_sys(r, "eth0.70").unwrap();
    assert_eq!(
        got,
        Reading {
            mapping: Mapping {
                leg: "eth0.70".into(),
                nic: Some("eth0".into())
            },
            leg: Counters {
                in_bytes: 6,
                out_bytes: 7,
                in_packets: 8,
                in_dropped: 9,
                in_missed: Missed::Count(10)
            },
            nic: Some(Counters {
                in_bytes: 1,
                out_bytes: 2,
                in_packets: 3,
                in_dropped: 4,
                in_missed: Missed::Count(5)
            }),
        }
    );
    // The NIC itself has no lower device.
    let nic = read_sys(r, "eth0").unwrap();
    assert_eq!(nic.mapping.nic, None);
    assert_eq!(nic.nic, None);
    assert_eq!(nic.leg.in_missed, Missed::Count(5));
}

#[test]
fn the_sys_reader_takes_no_parent_of_a_bridge_or_several_lowers() {
    let root = tempfile::tempdir().unwrap();
    let r = root.path();
    iface(r, "veth0", [0; 5]);
    iface(r, "veth1", [0; 5]);
    iface(r, "br0", [1; 5]);
    lower(r, "br0", "veth0");
    std::fs::create_dir_all(r.join("br0").join("bridge")).unwrap();
    assert_eq!(
        read_sys(r, "br0").unwrap().mapping.nic,
        None,
        "a bridge's lower is a port"
    );
    iface(r, "bond0", [1; 5]);
    lower(r, "bond0", "veth0");
    lower(r, "bond0", "veth1");
    assert_eq!(
        read_sys(r, "bond0").unwrap().mapping.nic,
        None,
        "two lowers"
    );
}

#[test]
fn the_sys_reader_reads_nothing_without_counters() {
    let root = tempfile::tempdir().unwrap();
    let r = root.path();
    assert_eq!(read_sys(r, "eth9"), None, "no such leg");
    iface(r, "eth0.70", [1; 5]);
    lower(r, "eth0.70", "eth0");
    assert_eq!(read_sys(r, "eth0.70"), None, "its NIC's counters missing");
    iface(r, "eth1", [1; 5]);
    std::fs::write(r.join("eth1/statistics/rx_missed_errors"), "x").unwrap();
    assert_eq!(read_sys(r, "eth1"), None, "a counter that is no number");
}

/// The interface `name`'s driver, as sysfs links it: `device/driver`, a
/// symlink whose last component is the driver's name.
#[cfg(unix)]
fn driver(root: &Path, name: &str, drv: &str) {
    let target = root.join("bus").join("drivers").join(drv);
    std::fs::create_dir_all(&target).unwrap();
    let device = root.join(name).join("device");
    std::fs::create_dir_all(&device).unwrap();
    std::os::unix::fs::symlink(&target, device.join("driver")).unwrap();
}

/// stream-pp, 18.12.2026 (dstack #408): the card lost audio at 09:05:43,
/// and the line at 09:05:48 said `in_missed=0`. The Dante VLAN rides a USB
/// NIC (r8152), whose driver never fills sysfs `rx_missed_errors` (it stays
/// 0 while `ethtool -S`'s `rx_missed` counts). On such a NIC the count is
/// unknown, and the line says so with the driver, never 0.
#[cfg(unix)]
#[test]
fn an_r8152_nic_s_missed_count_is_unknown_never_0() {
    let root = tempfile::tempdir().unwrap();
    let r = root.path();
    iface(r, "eth0", [0; 5]);
    driver(r, "eth0", "r8152");
    iface(r, "eth0.70", [0; 5]);
    lower(r, "eth0.70", "eth0");
    let first = read_sys(r, "eth0.70").unwrap();
    assert_eq!(first.nic.unwrap().in_missed.to_string(), "unknown");
    assert_eq!(
        first.leg.in_missed.to_string(),
        "0",
        "the VLAN (no driver of its own) keeps its count"
    );
    assert_eq!(
        read_sys(r, "eth0").unwrap().leg.in_missed.to_string(),
        "unknown",
        "the r8152 NIC as the leg itself"
    );
    // A minute of program video beside Dante, the sysfs counter still 0.
    iface(
        r,
        "eth0",
        [bytes_min(216), bytes_min(16), 60 * 20_000, 7, 0],
    );
    iface(r, "eth0.70", [bytes_min(6), bytes_min(6), 60 * 3000, 0, 0]);
    let mut w = LegWatch::new();
    let shown = Shown::default();
    let logs = crate::test_log::capture_warnings(|| {
        w.watch(0, || Some(first.clone()), &shown);
        w.watch(MINUTE, || read_sys(r, "eth0.70"), &shown);
    });
    assert_eq!(logs.matches(HEAVY).count(), 1, "{logs}");
    assert!(logs.contains("in_missed=unknown"), "{logs}");
    assert!(logs.contains("nic_driver=\"r8152\""), "{logs}");
    assert!(logs.contains("in_dropped=7"), "{logs}");
    assert!(!logs.contains("in_missed=0"), "{logs}");
    // Another driver's count is read as it is, and its line names no
    // driver.
    iface(r, "eth1", [0, 0, 0, 0, 4]);
    driver(r, "eth1", "igc");
    iface(r, "eth1.70", [0; 5]);
    lower(r, "eth1.70", "eth1");
    let before = read_sys(r, "eth1.70").unwrap();
    assert_eq!(before.nic.unwrap().in_missed.to_string(), "4");
    iface(r, "eth1", [bytes_min(216), 0, 0, 0, 9]);
    let mut w = LegWatch::new();
    let logs = crate::test_log::capture_warnings(|| {
        w.watch(0, || Some(before.clone()), &shown);
        w.watch(MINUTE, || read_sys(r, "eth1.70"), &shown);
    });
    assert!(logs.contains("in_missed=5"), "{logs}");
    assert!(!logs.contains("nic_driver"), "{logs}");
}

#[cfg(target_os = "linux")]
#[test]
fn the_linux_read_finds_the_leg_holding_the_address() {
    use std::net::Ipv4Addr;
    let got = read(Ipv4Addr::LOCALHOST).expect("lo's counters");
    assert_eq!(
        got.mapping,
        Mapping {
            leg: "lo".into(),
            nic: None
        }
    );
    assert_eq!(
        read(Ipv4Addr::new(192, 0, 2, 1)),
        None,
        "no interface holds it"
    );
}

fn row(index: u32, mac: &[u8], hardware: bool, connector: bool, filter: bool) -> IfRow {
    IfRow {
        index,
        name: format!("if{index}"),
        mac: mac.to_vec(),
        hardware,
        connector,
        filter,
        counters: c(u64::from(index), 0),
    }
}

const M: &[u8] = &[2, 0, 0, 0, 0, 1];
const N: &[u8] = &[2, 0, 0, 0, 0, 2];

/// A Realtek NIC with two VLAN adapters (Dante, LAN), its filter rows,
/// another NIC and the physical NIC's row at 5.
fn table() -> Vec<IfRow> {
    vec![
        row(12, M, true, false, false), // the Dante VLAN adapter
        row(13, M, true, false, false), // the LAN VLAN adapter
        row(6, M, true, true, true),    // a filter on the NIC
        row(4, M, false, true, false),  // not hardware
        row(7, N, true, true, false),   // another NIC
        row(5, M, true, true, false),   // the NIC
    ]
}

#[test]
fn the_windows_parent_is_the_physical_row_with_the_leg_s_mac() {
    let rows = table();
    assert_eq!(parent_row(&rows, 12).map(|r| r.index), Some(5));
    assert_eq!(parent_row(&rows, 13).map(|r| r.index), Some(5));
    assert_eq!(parent_row(&rows, 5), None, "the leg is the NIC");
    assert_eq!(parent_row(&rows, 99), None, "no such leg");
    // Of two physical rows with the MAC, the lowest index.
    let mut two = table();
    two.push(row(3, M, true, true, false));
    two.push(row(9, M, true, true, false));
    assert_eq!(parent_row(&two, 12).map(|r| r.index), Some(3));
    // A physical leg is the NIC even with another physical row on its MAC.
    assert_eq!(parent_row(&two, 9), None);
    // No MAC: no match, even against another row without one.
    let empty = vec![
        row(1, &[], true, false, false),
        row(2, &[], true, true, false),
    ];
    assert_eq!(parent_row(&empty, 1), None);
    // Without the NIC's own row: none of the rest is physical.
    let rest: Vec<_> = table().into_iter().filter(|r| r.index != 5).collect();
    assert_eq!(parent_row(&rest, 12), None);
}

#[test]
fn the_windows_reading_carries_both_rows_counters() {
    let rows = table();
    let got = reading_of(&rows, 12).unwrap();
    assert_eq!(
        got,
        Reading {
            mapping: Mapping {
                leg: "if12".into(),
                nic: Some("if5".into())
            },
            leg: c(12, 0),
            nic: Some(c(5, 0)),
        }
    );
    let nic = reading_of(&rows, 5).unwrap();
    assert_eq!((nic.mapping.nic, nic.nic), (None, None));
    assert_eq!(reading_of(&rows, 99), None);
}

#[test]
fn shown_figures_need_a_window_and_keep_tenths_of_a_mbit() {
    let s = Shown::default();
    assert_eq!(s.get(), None);
    s.set(Rates {
        in_bits: 209_550_000,
        out_bits: 5_999_999,
    });
    assert_eq!(
        s.get(),
        Some(Rates {
            in_bits: 209_500_000,
            out_bits: 5_900_000
        }),
        "both ways, each cut to a tenth"
    );
    s.clear();
    assert_eq!(s.get(), None);
    s.set(Rates::default());
    assert_eq!(s.get(), Some(Rates::default()), "zero is a window");
    // A rate past what a half holds is capped, never read as none.
    s.set(Rates {
        in_bits: u64::MAX,
        out_bits: u64::MAX,
    });
    let capped = u64::from(u32::MAX - 1) * 100_000;
    assert_eq!(
        s.get(),
        Some(Rates {
            in_bits: capped,
            out_bits: capped
        })
    );
    s.set(Rates {
        in_bits: 100_000,
        out_bits: 300_000,
    });
    assert_eq!(
        s.get(),
        Some(Rates {
            in_bits: 100_000,
            out_bits: 300_000
        }),
        "in and out kept apart"
    );
}

#[test]
fn the_watch_looks_once_a_minute() {
    let mut w = LegWatch::new();
    let shown = Shown::default();
    assert!(w.due(0));
    let reads = Cell::new(0);
    let read = |r: Reading| {
        reads.set(reads.get() + 1);
        Some(r)
    };
    let quiet = vlan(c(0, 0), c(0, 0));
    assert_eq!(
        w.watch(1_000, || read(quiet.clone()), &shown),
        None,
        "the first look"
    );
    assert_eq!(shown.get(), None);
    assert!(!w.due(1_000 + MINUTE - 1));
    assert_eq!(
        w.watch(1_000 + MINUTE - 1, || read(quiet.clone()), &shown),
        None
    );
    assert_eq!(reads.get(), 1, "not read between looks");
    assert!(w.due(1_000 + MINUTE));
    let busy = vlan(c(0, 0), c(bytes_min(300), 0));
    // Two minutes on (a late look): the rate over the real time.
    let load = w
        .watch(1_000 + 2 * MINUTE, || read(busy.clone()), &shown)
        .unwrap();
    assert_eq!(reads.get(), 2);
    assert_eq!(load.nic.in_bits, 150_000_000);
    assert_eq!(
        shown.get(),
        Some(Rates {
            in_bits: 150_000_000,
            out_bits: 0
        })
    );
}

#[test]
fn the_watch_warns_while_heavy_with_the_numbers() {
    let mut w = LegWatch::new();
    let shown = Shown::default();
    let mut nic = c(bytes_min(216), bytes_min(16));
    nic.in_dropped = 7;
    nic.in_missed = Missed::Count(3);
    nic.in_packets = 60 * 20_000;
    let logs = crate::test_log::capture_warnings(|| {
        w.watch(0, || Some(vlan(c(0, 0), c(0, 0))), &shown);
        w.watch(
            MINUTE,
            || Some(vlan(c(bytes_min(6), bytes_min(6)), nic)),
            &shown,
        );
    });
    assert_eq!(logs.matches(HEAVY).count(), 1, "{logs}");
    for field in [
        "nic=\"eth0\"",
        "other_in_mbit=210.0",
        "other_out_mbit=10.0",
        "dante_in_mbit=6.0",
        "dante_out_mbit=6.0",
        "nic_in_packets_per_s=20000",
        "in_dropped=7",
        "in_missed=3",
    ] {
        assert!(logs.contains(field), "{field} in {logs}");
    }
    // Under the bar a minute later: no line.
    let mut calm = nic;
    calm.in_bytes += bytes_min(50);
    let logs = crate::test_log::capture_warnings(|| {
        w.watch(
            2 * MINUTE,
            || Some(vlan(c(bytes_min(6), bytes_min(6)), calm)),
            &shown,
        );
    });
    assert_eq!(logs, "");
    assert_eq!(
        shown.get(),
        Some(Rates {
            in_bits: 50_000_000,
            out_bits: 0
        })
    );
}

#[test]
fn the_watch_tells_its_mapping_once_and_again_at_a_change() {
    let mut w = LegWatch::new();
    let shown = Shown::default();
    let mut t = 0;
    let mut look = |w: &mut LegWatch, r: Option<Reading>| {
        let logs = crate::test_log::capture_at(tracing::Level::INFO, || {
            w.watch(t, || r, &shown);
        });
        t += MINUTE;
        logs
    };
    let first = look(&mut w, Some(vlan(c(0, 0), c(0, 0))));
    assert!(first.contains("the Dante leg rides a NIC"), "{first}");
    assert!(
        first.contains("leg=\"eth0.70\"") && first.contains("nic=\"eth0\""),
        "{first}"
    );
    assert_eq!(look(&mut w, Some(vlan(c(0, 0), c(0, 0)))), "", "told once");
    assert_eq!(shown.get(), Some(Rates::default()));
    let gone = look(&mut w, None);
    assert!(gone.contains("cannot be read"), "{gone}");
    assert_eq!(shown.get(), None, "cleared while unread");
    assert_eq!(look(&mut w, None), "");
    // Back on the same mapping: told again, and its first look after an
    // unread one closes no window (the old reading was dropped).
    let back = look(&mut w, Some(vlan(c(bytes_min(9), 0), c(bytes_min(9), 0))));
    assert!(back.contains("the Dante leg rides a NIC"), "{back}");
    assert_eq!(shown.get(), None);
    let bare_line = look(&mut w, Some(bare(c(0, 0))));
    assert!(
        bare_line.contains("the Dante leg is the NIC itself"),
        "{bare_line}"
    );
    // The first look after an unread one closes no window.
    assert_eq!(shown.get(), None);
    look(&mut w, Some(bare(c(bytes_min(1), 0))));
    assert_eq!(
        shown.get(),
        Some(Rates {
            in_bits: 1_000_000,
            out_bits: 0
        })
    );
}

/// The Windows read on the runner: the interface table reads, and the
/// loopback leg (no MAC, no physical row) is "the leg is the NIC".
#[cfg(windows)]
#[test]
fn the_windows_read_reads_the_table_and_maps_loopback_to_itself() {
    use std::net::Ipv4Addr;
    let rows = super::windows::rows().expect("GetIfTable2");
    assert!(!rows.is_empty());
    // The stack's pairs name rows of the table (a physical NIC has its
    // filters above it on every Windows; a bare runner may have none).
    let stack = super::windows::stack().expect("GetIfStackTable");
    for &(higher, lower) in &stack {
        assert!(higher != lower, "{stack:?}");
    }
    let got = read(Ipv4Addr::LOCALHOST).expect("loopback's row");
    assert_eq!(got.mapping.nic, None, "{got:?}");
    assert_eq!(got.nic, None);
    assert_eq!(
        read(Ipv4Addr::new(192, 0, 2, 1)),
        None,
        "no adapter holds it"
    );
}

/// resolume-snv, 10.12.2026 (dstack #425's field check): the Dante leg
/// "Dante70" is a Realtek Virtual Adapter (index 11, HardwareInterface
/// false) with a MAC of its own (06-0A-F7-C5-DF-69), on the USB NIC
/// "Ethernet 4" (index 14, 6C-1F-F7-C5-DF-69). No physical row has the
/// leg's MAC, so the MAC pick logged "the Dante leg is the NIC itself".
/// Windows' interface stack (`GetIfStackTable`, higher -> lower) names the
/// chain: 11 -> 26 -> 25 -> 24 -> 23 -> 14 (the four between are filter
/// rows), plus 27 -> 11 and 28 -> 6 above other rows.
const LEG_MAC: &[u8] = &[0x06, 0x0a, 0xf7, 0xc5, 0xdf, 0x69];
const USB_MAC: &[u8] = &[0x6c, 0x1f, 0xf7, 0xc5, 0xdf, 0x69];
const INTEL_MAC: &[u8] = &[0x3c, 0x7c, 0x3f, 0x20, 0x22, 0x51];

fn resolume_snv() -> (Vec<IfRow>, Vec<(u32, u32)>) {
    let rows = vec![
        row(11, LEG_MAC, false, false, false), // Dante70, the VLAN adapter
        row(26, LEG_MAC, false, false, true),  // filters between
        row(25, USB_MAC, true, true, true),
        row(24, USB_MAC, true, true, true),
        row(23, USB_MAC, true, true, true),
        row(14, USB_MAC, true, true, false), // Ethernet 4, the USB NIC
        row(12, INTEL_MAC, true, true, false), // Ethernet, the board's NIC
        row(27, LEG_MAC, false, false, true),
    ];
    let stack = vec![
        (11, 26),
        (23, 14),
        (24, 23),
        (25, 24),
        (26, 25),
        (27, 11),
        (28, 6),
    ];
    (rows, stack)
}

#[test]
fn the_windows_parent_is_found_down_the_interface_stack() {
    let (rows, stack) = resolume_snv();
    assert_eq!(parent_row(&rows, 11), None, "the MAC pick alone misses it");
    assert_eq!(
        parent_row_stacked(&rows, &stack, 11).map(|r| r.index),
        Some(14)
    );
    let got = reading_stacked(&rows, &stack, 11).unwrap();
    assert_eq!(
        (got.mapping.nic.as_deref(), got.nic),
        (Some("if14"), Some(c(14, 0)))
    );
    // The NIC itself has no parent; a row above the leg walks through it.
    assert_eq!(parent_row_stacked(&rows, &stack, 14), None);
    assert_eq!(
        parent_row_stacked(&rows, &stack, 27).map(|r| r.index),
        Some(14)
    );
    assert_eq!(parent_row_stacked(&rows, &stack, 99), None, "no such leg");
}

#[test]
fn the_stack_walk_falls_back_to_the_mac_and_never_loops() {
    // No stack (Windows refused it): the MAC pick as before.
    let rows = table();
    assert_eq!(parent_row_stacked(&rows, &[], 12).map(|r| r.index), Some(5));
    // A chain that ends on no physical row, then the MAC: the MAC's row.
    assert_eq!(
        parent_row_stacked(&rows, &[(12, 6)], 12).map(|r| r.index),
        Some(5)
    );
    // A cycle in a bad table ends, with the MAC pick's answer: back at
    // the leg, or a loop below it (ended by the walk's bound).
    let (rows, _) = resolume_snv();
    assert_eq!(parent_row_stacked(&rows, &[(11, 26), (26, 11)], 11), None);
    assert_eq!(
        parent_row_stacked(&rows, &[(11, 26), (26, 25), (25, 26)], 11),
        None
    );
    let rows = table();
    assert_eq!(
        parent_row_stacked(&rows, &[(12, 6), (6, 4), (4, 6)], 12).map(|r| r.index),
        Some(5)
    );
    // Two lowers below one row: ambiguous, not walked.
    let (rows, mut stack) = resolume_snv();
    stack.push((26, 12));
    assert_eq!(parent_row_stacked(&rows, &stack, 11), None);
}
