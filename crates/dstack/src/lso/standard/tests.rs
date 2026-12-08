use std::cmp::Ordering;

use super::*;

/// The embedded copy is the standard itself: a change to
/// `docs/nic-standard.json` without the copy fails here (dstack #466).
#[test]
fn the_embedded_copy_equals_the_standard_in_docs() {
    assert_eq!(FILE, include_str!("../../../../../docs/nic-standard.json"));
}

/// The embedded file parses, with the Windows entries the start line uses.
#[test]
fn the_embedded_standard_parses() {
    let std = embedded().expect("the embedded standard parses");
    assert!(std.version >= 1);
    let ids: Vec<&str> = std.adapters.iter().map(|e| e.id.as_str()).collect();
    for id in [
        "rtl8156b-windows",
        "rtl8125-rtl8168-windows",
        "realtek-vlan-windows",
    ] {
        assert!(ids.contains(&id), "{id} missing from {ids:?}");
    }
}

/// The hardware ids read on resolume-pp (20.11.2026, the class key's
/// `MatchingDeviceId`) and FOH's RTL8125 find their entries, in any case;
/// a Linux entry or another chip finds none.
#[test]
fn an_adapter_finds_its_windows_entry_by_hardware_id_prefix() {
    let std = embedded().unwrap();
    let id = |h: &str| std.windows_entry(h).map(|e| e.id.as_str());
    assert_eq!(
        id(r"PCI\VEN_10EC&DEV_8168&SUBSYS_393917AA&REV_15"),
        Some("rtl8125-rtl8168-windows")
    );
    assert_eq!(
        id(r"pci\ven_10ec&dev_8125&subsys_88671043&rev_05"),
        Some("rtl8125-rtl8168-windows")
    );
    assert_eq!(
        id(r" USB\VID_0BDA&PID_8156&REV_31F4 "),
        Some("rtl8156b-windows")
    );
    assert_eq!(id("RTK_VLANMP"), Some("realtek-vlan-windows"));
    assert_eq!(id("rtk_vlanmp"), Some("realtek-vlan-windows"));
    assert_eq!(id(r"PCI\VEN_10EC&DEV_8161"), None);
    assert_eq!(
        id(r"USB\VID_0BDA&PID_8153&REV_3100"),
        Some("rtl8153-windows")
    );
    assert_eq!(id(r"USB\VID_0BDA&PID_8152"), None);
    assert_eq!(id(r"PCI\VEN_8086&DEV_15F3"), None);
    // Prefix, not substring: the id must start with the entry's prefix.
    assert_eq!(id(r"X\PCI\VEN_10EC&DEV_8168"), None);
    assert_eq!(id(""), None);
}

/// Only Windows entries answer a Windows lookup: a Linux entry with a
/// Windows-looking id is skipped.
#[test]
fn a_linux_entry_never_answers_a_windows_lookup() {
    let mut std = embedded().unwrap().clone();
    for e in &mut std.adapters {
        if e.os == "windows" {
            e.os = "linux".into();
        }
    }
    assert_eq!(std.windows_entry(r"PCI\VEN_10EC&DEV_8168"), None);
}

/// The Linux entries matched by kernel driver (version 14, #465: the rig's
/// 10G NICs) parse with the rest of the real file, and a Windows lookup
/// never finds them: they carry no hardware id.
#[test]
fn the_driver_matched_linux_entries_parse_and_stay_linux_only() {
    let std = embedded().expect("the embedded standard parses");
    assert!(std.version >= 14, "version {}", std.version);
    for id in ["atlantic-linux", "ixgbe-linux"] {
        let e = std
            .adapters
            .iter()
            .find(|e| e.id == id)
            .unwrap_or_else(|| panic!("{id} missing"));
        assert_eq!(e.os, "linux", "{id}");
        assert!(e.matches.hardware_id.is_empty(), "{id}");
        assert_eq!(e.driver.status, "settled", "{id}");
    }
    let v: serde_json::Value = serde_json::from_str(FILE).unwrap();
    let drivers: Vec<&str> = v["adapters"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["match"]["driver"].as_array())
        .flatten()
        .filter_map(|d| d.as_str())
        .collect();
    assert_eq!(drivers, ["atlantic", "ixgbe"]);
    for h in [
        r"PCI\VEN_8086&DEV_10FB",
        r"PCI\VEN_1D6A&DEV_04C0",
        "atlantic",
        "ixgbe",
    ] {
        assert_eq!(std.windows_entry(h), None, "{h}");
    }
}

/// The checkers' version order: number by number, zero-padded.
#[test]
fn versions_compare_number_by_number_padded_with_zeros() {
    assert_eq!(
        compare_versions("10.79.20.1003", "10.79.20.1003"),
        Ordering::Equal
    );
    assert_eq!(compare_versions("10.79.20", "10.79.20.0"), Ordering::Equal);
    assert_eq!(
        compare_versions("10.79.50.1003", "10.79.20.1003"),
        Ordering::Greater
    );
    assert_eq!(
        compare_versions("10.79.20.1002", "10.79.20.1003"),
        Ordering::Less
    );
    // Numbers, not text: 10.9 is under 10.79, 1156.22 over 11.19.
    assert_eq!(compare_versions("10.9", "10.79"), Ordering::Less);
    assert_eq!(
        compare_versions("1156.22.113.2026", "11.19.602.2025"),
        Ordering::Greater
    );
    assert_eq!(
        compare_versions("10.79.20.1", "10.79.20"),
        Ordering::Greater
    );
    assert_eq!(compare_versions("", "10.79"), Ordering::Less);
}

/// The driver file at the end of a service's `ImagePath`, as read on
/// resolume-pp (20.11.2026).
#[test]
fn the_driver_file_is_the_image_path_s_last_part() {
    assert_eq!(
        file_name(r"\SystemRoot\System32\drivers\rt640x64.sys"),
        "rt640x64.sys"
    );
    assert_eq!(
        file_name(
            r"\SystemRoot\System32\DriverStore\FileRepository\rtucx22x64.inf_amd64_01a5900d61d5555f\rtucx22x64.sys"
        ),
        "rtucx22x64.sys"
    );
    assert_eq!(file_name(r#" "C:\x\RtVlan640.sys" "#), "RtVlan640.sys");
    assert_eq!(file_name("system32/drivers/netvsc.sys"), "netvsc.sys");
    assert_eq!(file_name("rt640x64.sys"), "rt640x64.sys");
}

/// A service's driver file: its `ImagePath`'s file, else the file Windows
/// loads without one (`<service>.sys`; resolume-pp's VLAN service `VLAN`
/// has `RtVlan640.sys`, so the path wins).
#[test]
fn a_service_s_driver_file_is_its_image_path_s_or_its_name_s() {
    assert_eq!(
        driver_file("VLAN", Some(r"\SystemRoot\System32\drivers\RtVlan640.sys")),
        "RtVlan640.sys"
    );
    assert_eq!(driver_file("rt640x64", None), "rt640x64.sys");
    assert_eq!(driver_file(" rt640x64 ", Some("")), "rt640x64.sys");
}

/// The RTL8156B entry allows two files, each at its own minimum (#465:
/// mbc's newer package beside resolume's 11.19); a file without a minimum
/// is named alone.
#[test]
fn each_allowed_file_carries_its_own_minimum() {
    let std = embedded().unwrap();
    let e = std
        .windows_entry(r"USB\VID_0BDA&PID_8156&REV_31F4")
        .unwrap();
    let wanted: Vec<String> = e.driver.allowed.iter().map(Allowed::wanted).collect();
    assert_eq!(
        wanted,
        [
            "rtucx22x64.sys 11.19.602.2025 or newer",
            "rtu56cx22x64.sys 1156.22.113.2026 or newer"
        ]
    );
    let bare = Allowed {
        file: "t.sys".into(),
        min_version: None,
    };
    assert_eq!(bare.wanted(), "t.sys");
}

/// The two rules every wired NIC is checked by, whatever its vendor, read
/// from the file (songplayer#346, decided 6.12.2026 on dstack #465): an
/// application reads them here instead of keeping its own list.
#[test]
fn the_every_wired_nic_rules_are_read_from_the_file() {
    let std = embedded().expect("the embedded standard parses");
    assert!(std.version >= 10, "version {}", std.version);
    assert_eq!(
        std.every_nic.windows.keywords,
        [
            "*FlowControl",
            "EnableExtraPowerSaving",
            "GigaLite",
            "*SelectiveSuspend"
        ]
    );
    assert_eq!(std.every_nic.windows.off, ["0"]);
    assert_eq!(std.every_nic.linux.keys, ["pause:rx", "pause:tx"]);
    assert_eq!(std.every_nic.linux.off, ["off", "not supported"]);
    assert!(std.every_nic.evidence.contains("songplayer#285"));
    assert!(std.eee.windows.keywords.iter().any(|k| k == "*EEE"));
    assert_eq!(std.eee.windows.off, ["0"]);
    assert!(std.eee.linux.keys.is_empty());
    assert_eq!(std.eee.linux.off, ["disabled", "not supported"]);
}

/// Every Windows keyword the two rules hold at an off value, once each:
/// what songplayer's `ALWAYS` list held (minus the vendor names the rules
/// match by display name), now from the file.
#[test]
fn the_wired_keywords_are_both_rules_in_order() {
    let std = embedded().unwrap();
    let all: Vec<&str> = std.wired_windows_keywords().collect();
    for k in [
        "*FlowControl",
        "*EEE",
        "EEE",
        "EnableGreenEthernet",
        "AdvancedEEE",
        "EnableExtraPowerSaving",
        "GigaLite",
        "*SelectiveSuspend",
    ] {
        assert!(all.contains(&k), "{k} missing from {all:?}");
    }
    assert_eq!(
        all.len(),
        std.eee.windows.keywords.len() + std.every_nic.windows.keywords.len()
    );
    assert_eq!(
        all.first().copied(),
        std.eee.windows.keywords.first().map(String::as_str)
    );
    assert_eq!(all.last().copied(), Some("*SelectiveSuspend"));
}

/// A file with a top key the start line does not know still parses (the
/// checkers refuse unknown keys; the start line reads what it needs), and a
/// file without the every-NIC rules does not.
#[test]
fn the_reader_needs_both_rules_and_ignores_other_keys() {
    let mut v: serde_json::Value = serde_json::from_str(FILE).unwrap();
    v["future_rule"] = serde_json::json!({"x": 1});
    assert!(Standard::parse(&v.to_string()).is_ok());
    // A rule's name is optional, as in the checkers.
    let mut n: serde_json::Value = serde_json::from_str(FILE).unwrap();
    n["every_nic"].as_object_mut().unwrap().remove("name");
    assert_eq!(Standard::parse(&n.to_string()).unwrap().every_nic.name, "");
    for key in ["every_nic", "eee"] {
        let mut w: serde_json::Value = serde_json::from_str(FILE).unwrap();
        w.as_object_mut().unwrap().remove(key);
        assert!(Standard::parse(&w.to_string()).is_err(), "{key}");
    }
}

/// The file itself says how an entry and the every-NIC rules meet on a
/// keyword both name (dstack #551), as the checkers do: `every_nic` leaves
/// the keyword to the entry (no row of its own), `eee` judges it beside the
/// entry and either FAIL fails the NIC, and in both the entry's `absent`
/// decides an absent keyword. A consumer that reads only the JSON
/// (songplayer's gate) must get the checkers' verdict.
#[test]
fn the_file_states_how_an_entry_meets_the_every_nic_rules() {
    let v: serde_json::Value = serde_json::from_str(FILE).unwrap();
    let text = |at: &str, t: &serde_json::Value| -> String {
        t.as_str()
            .unwrap_or_else(|| panic!("{at} is no text"))
            .to_string()
    };
    let decides = "the entry's absent decides";
    let leaves = "leaves a keyword an adapter entry judges on that NIC to the entry";
    let both = "judged by the rule and the entry, and either FAIL fails the NIC";
    for (at, t, rule) in [
        ("fields.every_nic", &v["fields"]["every_nic"], leaves),
        ("every_nic.scope", &v["every_nic"]["scope"], leaves),
        ("fields.eee", &v["fields"]["eee"], both),
        ("eee.scope", &v["eee"]["scope"], both),
    ] {
        let t = text(at, t);
        assert!(t.contains(rule), "{at} does not say {rule:?}: {t}");
        assert!(t.contains(decides), "{at} does not say {decides:?}: {t}");
    }
    let absent = text("fields.absent", &v["fields"]["absent"]);
    assert!(absent.contains(decides), "fields.absent: {absent}");
    let evidence = text("every_nic.evidence", &v["every_nic"]["evidence"]);
    assert!(
        evidence.contains("Version 12 (dstack #551") && evidence.contains(decides),
        "every_nic.evidence must record version 12: {evidence}"
    );
    assert!(v["version"].as_u64().unwrap() >= 12);
}

/// The file defines "absent" as the checkers read it (dstack #551, 7.12.2026:
/// a consumer read "not declared in the driver's Ndi\Params" as absent and
/// failed the 11.19 RTL8156B driver, which hides its keywords but whose
/// written values the checker reads and judges).
#[test]
fn the_file_defines_absent_as_no_value_written() {
    let v: serde_json::Value = serde_json::from_str(FILE).unwrap();
    let absent = v["fields"]["absent"].as_str().unwrap();
    for needle in [
        "absent means no value written",
        "a hidden keyword",
        "Get-NetAdapterAdvancedProperty -AllProperties",
    ] {
        assert!(
            absent.contains(needle),
            "fields.absent lacks {needle:?}: {absent}"
        );
    }
    assert!(v["version"].as_u64().unwrap() >= 13);
}
