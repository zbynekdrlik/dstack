// SPDX-License-Identifier: MIT OR Apache-2.0

use std::path::Path;

use super::{Mode, USAGE, mode_of, run_value, tray_log_for, version_line, wants_console};

fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

#[test]
fn no_argument_is_the_tray_and_print_prints() {
    assert_eq!(mode_of(args(&[])), Ok(Mode::Tray));
    assert_eq!(mode_of(args(&["--print"])), Ok(Mode::Print));
    assert_eq!(mode_of(args(&["--version"])), Ok(Mode::Version));
    assert_eq!(mode_of(args(&["--settings"])), Ok(Mode::Settings));
    assert!(USAGE.contains("--settings"));
}

#[test]
fn autostart_takes_on_or_off() {
    assert_eq!(
        mode_of(args(&["--autostart", "on"])),
        Ok(Mode::Autostart(true))
    );
    assert_eq!(
        mode_of(args(&["--autostart", "off"])),
        Ok(Mode::Autostart(false))
    );
}

#[test]
fn set_latency_takes_a_device_and_a_value() {
    assert_eq!(
        mode_of(args(&["--set-latency", "Test Dev", "0.5"])),
        Ok(Mode::SetLatency {
            device: "Test Dev".to_string(),
            ms: "0.5".to_string()
        })
    );
    // The value is checked against the device's offer, not here.
    assert_eq!(
        mode_of(args(&["--set-latency", "x", "3"])),
        Ok(Mode::SetLatency {
            device: "x".to_string(),
            ms: "3".to_string()
        })
    );
    assert!(USAGE.contains("--set-latency <device> <ms>"));
}

#[test]
fn dasio_apply_takes_an_instance_and_a_file() {
    assert_eq!(
        mode_of(args(&["--dasio-apply", "2", "C:/t/new.toml"])),
        Ok(Mode::DasioApply {
            instance: "2".to_string(),
            file: "C:/t/new.toml".to_string()
        })
    );
    assert!(USAGE.contains("--dasio-apply <instance> <file>"));
    assert_eq!(mode_of(args(&["--dasio-apply", "2"])), Err(USAGE));
}

#[test]
fn anything_else_is_the_usage() {
    for a in [
        &["--prin"][..],
        &["print"],
        &["--print", "--print"],
        &["-h"],
        &["--autostart"],
        &["--autostart", "yes"],
        &["--autostart", "ON"],
        &["--autostart", "on", "off"],
        &["on"],
        &["--set-latency"],
        &["--set-latency", "x"],
        &["--set-latency", "x", "1", "2"],
        &["--print", "--set-latency", "x", "1"],
        &["--switch"],
        &["--switch", "Solo"],
        &["--switch", "Solo", "band", "master"],
        &["--print", "--switch", "Solo", "band"],
    ] {
        assert_eq!(mode_of(args(a)), Err(USAGE), "{a:?}");
    }
}

#[test]
fn switch_takes_a_label_and_a_source() {
    assert_eq!(
        mode_of(args(&["--switch", "Solo", "master"])),
        Ok(Mode::Switch {
            label: "Solo".to_string(),
            source: "master".to_string()
        })
    );
    assert!(USAGE.contains("--switch <label> <source>"));
}

#[test]
fn the_run_value_is_the_exe_path_quoted() {
    assert_eq!(
        run_value(Path::new(r"C:\Program Files\dstack\dtray.exe")).as_deref(),
        Some(r#""C:\Program Files\dstack\dtray.exe""#)
    );
    assert_eq!(run_value(Path::new("dtray")).as_deref(), Some("\"dtray\""));
}

#[cfg(unix)]
#[test]
fn a_path_that_is_no_unicode_has_no_run_value() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    assert_eq!(
        run_value(Path::new(OsStr::from_bytes(b"/opt/\xff/dtray"))),
        None
    );
}

/// The owner (9.11.2026): every PC's dtray can be checked for its version.
#[test]
fn the_version_line_names_the_dstack_release() {
    assert_eq!(
        version_line(),
        format!("dtray {}", env!("CARGO_PKG_VERSION"))
    );
    assert!(USAGE.contains("--version"));
}

/// dstack #321: the client name a program states in its status requests
/// is the one it set first (dtray-cli's); a later set changes nothing.
/// The only test that sets it: the process's name is set once.
#[test]
fn the_client_name_is_the_one_set_first() {
    super::set_client("dtray-test");
    assert_eq!(super::client(), "dtray-test");
    super::set_client("another");
    assert_eq!(super::client(), "dtray-test");
}

#[test]
fn every_command_line_mode_takes_the_shell_s_console_the_tray_none() {
    // dstack #213: on Windows dtray.exe is a GUI-subsystem program; its
    // command-line modes attach to the console of the shell that started
    // them, so their lines reach it. The tray opens no console.
    let wants = |a: &[&str]| wants_console(mode_of(args(a)).as_ref().ok());
    assert!(!wants(&[]));
    assert!(wants(&["--print"]));
    assert!(wants(&["--version"]));
    assert!(wants(&["--autostart", "on"]));
    assert!(wants(&["--autostart", "off"]));
    assert!(wants(&["--set-latency", "dev", "0.333"]));
    assert!(wants(&["--switch", "Solo", "band"]));
    // A usage error is printed too.
    assert!(wants(&["--bogus"]));
    assert!(!wants_console(Some(&Mode::Tray)));
    assert!(!wants_console(Some(&Mode::Settings)));
    assert!(!wants(&["--settings"]));
    assert!(wants_console(None));
}

#[test]
fn the_tray_s_log_is_in_the_user_s_local_app_data() {
    let local = std::path::PathBuf::from("C:/Users/a/AppData/Local");
    let temp = std::path::PathBuf::from("C:/Temp");
    assert_eq!(
        tray_log_for(Some(local.clone().into_os_string()), temp),
        local.join("dstack").join("dtray").join("dtray.log")
    );
}

#[test]
fn without_local_app_data_the_tray_s_log_is_in_the_temp_folder() {
    let temp = std::path::PathBuf::from("C:/Temp");
    let in_temp = temp.join("dstack").join("dtray").join("dtray.log");
    assert_eq!(tray_log_for(None, temp.clone()), in_temp);
    assert_eq!(tray_log_for(Some("".into()), temp), in_temp);
}

#[test]
fn usage_reads_the_record_as_a_table_or_json() {
    assert_eq!(mode_of(args(&["--usage"])), Ok(Mode::Usage { json: false }));
    assert_eq!(
        mode_of(args(&["--usage", "--json"])),
        Ok(Mode::Usage { json: true })
    );
    assert_eq!(mode_of(args(&["--usage", "--table"])), Err(USAGE));
    assert!(USAGE.contains("--usage [--json]"));
    assert!(crate::cli::CLI_USAGE.contains("--usage | --usage --json"));
    assert!(wants_console(Some(&Mode::Usage { json: false })));
}
