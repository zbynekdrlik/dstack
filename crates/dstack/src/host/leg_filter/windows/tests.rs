// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use std::process::Command;

use super::*;

/// The runner's store reads: every profile's state, the eight keys'
/// stamps, and no rule of the group (it is not installed on a runner).
#[test]
fn the_store_reads_on_this_pc() {
    let read = read(&mut Buffers::new(), GROUP).unwrap();
    assert!(read.rules.is_empty(), "{:?}", read.rules);
    assert_eq!(read.profiles.len(), 3);
    for p in &read.profiles {
        assert!(p.enabled.is_some(), "{p:?}");
    }
    let s = stamps().unwrap();
    assert_eq!(s.len(), keys().len());
    // The rules' key and the local profile keys exist on every PC.
    assert!(s[..4].iter().all(Option::is_some), "{s:?}");
}

/// The check of loopback's adapter: the group is not on a runner, so the
/// verdict is open and names the missing group, to be confirmed.
#[test]
fn the_check_on_a_runner_reads_the_group_missing() {
    let look = check(Ipv4Addr::LOCALHOST);
    assert_eq!(look.verdict, Verdict::Open, "{look:?}");
    assert!(
        look.why
            .starts_with("the group 'dstack Dante leg' is missing (no rule)"),
        "{look:?}"
    );
    assert!(look.confirm);
}

/// The test's group and cap, removed when the test ends (also on a
/// failure).
struct Installed {
    group: String,
    cap: String,
}

impl Installed {
    fn remove(&self) -> std::process::Output {
        powershell(&format!(
            "Get-NetFirewallRule -Group '{g}' -ErrorAction SilentlyContinue | Remove-NetFirewallRule; \
             if (@(Get-NetQosPolicy -Name '{c}' -ErrorAction SilentlyContinue).Count -gt 0) \
             {{ Remove-NetQosPolicy -Name '{c}' -Confirm:$false }}",
            g = self.group,
            c = self.cap
        ))
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

/// `script` run from a file of its own by Windows PowerShell 5.1 (as
/// `dante-leg.Tests.ps1` runs: `$script:` is that file's scope, which the
/// dot-sourced tool's functions read).
fn powershell(script: &str) -> std::process::Output {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let file =
        std::env::temp_dir().join(format!("dstack-leg-check-{}-{n}.ps1", std::process::id()));
    std::fs::write(&file, script).expect("the script file is written");
    let out = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&file)
        .output()
        .expect("powershell.exe runs");
    let _ = std::fs::remove_file(&file);
    out
}

/// dante-leg.ps1 installs the group (under a test name, DISABLED, so the
/// runner is not cut off) on the runner's connected adapter, as
/// `tools/windows/tests/dante-leg.Tests.ps1` does; the store read of that
/// build then shows exactly the script's 12 rules, each only disabled:
/// the real store's format, the rules' shapes, and that a rule's `IF=` is
/// the adapter's `GetAdaptersAddresses` name (the GUID the check matches).
/// The keys' stamps move with the install (the read's cache sees it).
#[test]
fn the_group_dante_leg_ps1_installs_reads_as_the_script_s_rules() {
    let pid = std::process::id();
    let installed = Installed {
        group: format!("dstack-test-leg-check-{pid}"),
        cap: format!("dstack-test-leg-check-cap-{pid}"),
    };
    let ps1 = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tools")
        .join("windows")
        .join("dante-leg.ps1");
    let before = stamps().unwrap();
    let out = powershell(&format!(
        "$ErrorActionPreference = 'Stop'; \
         . '{ps1}'; \
         $script:Group = '{g}'; $script:MdnsCap = '{c}'; \
         $up = @(Get-NetAdapter | Where-Object {{ $_.Status -eq 'Up' }} | ForEach-Object {{ $_.Name }}); \
         $found = @(Get-NetIPInterface -AddressFamily IPv4 -ConnectionState Connected | \
             Where-Object {{ $_.InterfaceAlias -notlike 'Loopback*' -and $up -contains $_.InterfaceAlias }}); \
         if ($found.Count -eq 0) {{ throw 'no connected IPv4 interface on the runner' }}; \
         $alias = $found[0].InterfaceAlias; \
         $ip = @(Get-NetIPAddress -InterfaceAlias $alias -AddressFamily IPv4)[0].IPAddress; \
         @(Install-DanteLeg -Interface $alias -Enabled 'False') | ForEach-Object {{ 'LINE ' + $_ }}; \
         ('ALIAS ' + $alias); ('IP ' + $ip)",
        ps1 = ps1.display(),
        g = installed.group,
        c = installed.cap
    ));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "install: {text}\n{err}");
    let field = |key: &str| {
        text.lines()
            .find_map(|l| l.trim().strip_prefix(key))
            .unwrap_or_else(|| panic!("no {key} in: {text}\n{err}"))
            .trim()
            .to_string()
    };
    let ip: Ipv4Addr = field("IP ").parse().unwrap();
    let (_, _, adapter, _, _) = crate::host::windows::win_nic::of_with_index(ip).unwrap();
    let after = stamps().unwrap();
    assert_ne!(before[0], after[0], "the rules' key's stamp moved");

    let read = read(&mut Buffers::new(), &installed.group).unwrap();
    assert_eq!(read.rules.len(), 12, "{:#?}\n{text}", read.rules);
    let problems = group::rule_problems(&read, &adapter, &installed.group);
    let want: Vec<String> = group::expected_in(&installed.group)
        .iter()
        .map(|r| format!("'{}' is disabled", r.name))
        .collect();
    assert_eq!(
        problems,
        want,
        "adapter {adapter} ({}), rules {:#?}",
        field("ALIAS "),
        read.rules
    );

    let removed = installed.remove();
    assert!(
        removed.status.success(),
        "{}",
        String::from_utf8_lossy(&removed.stderr)
    );
    let gone = super::read(&mut Buffers::new(), &installed.group).unwrap();
    assert!(gone.rules.is_empty(), "{:?}", gone.rules);
}
