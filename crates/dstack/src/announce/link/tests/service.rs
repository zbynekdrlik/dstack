// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! `dmdns` as a Windows service (dstack #612): its command line, its
//! config, the status the SCM is told, the answers to its controls, and a
//! run of the service on loopback (a real hub, no records: no mDNS daemon
//! is opened) from its start to its stop.

use std::ffi::OsString;
use std::io::{self, Read};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use super::super::PORT;
use super::super::cli::{self, Mode, Options};
use super::super::hub::Hub;
use super::super::service::*;

fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

/// The service's API: every address, port 8712 (dstack #612).
fn api() -> Option<SocketAddr> {
    Some("0.0.0.0:8712".parse().unwrap())
}

/// Options of `port`, the API at `api`, no machine name.
fn opts(port: u16, api: Option<SocketAddr>) -> Options {
    Options {
        port,
        api,
        machine: None,
    }
}

/// The options `dmdns service install <a>` runs the service with, the
/// installed service's command line being `held`.
fn install(a: &[&str], held: Option<&str>) -> Result<Options, String> {
    match parse(&args(&[&["install"], a].concat())) {
        Ok(Command::Install(asked)) => install_options(&asked, held),
        other => panic!("{other:?}"),
    }
}

/// An installed service's command line, as the SCM gives it back.
const HELD: &str = r#""C:\Program Files\dstack\dmdns.exe" service run --port 4000 --api 127.0.0.1:9000 --machine "pc 1""#;

#[test]
fn an_install_keeps_what_the_installed_service_has_and_the_call_does_not_name() {
    let held = Options {
        port: 4000,
        api: Some("127.0.0.1:9000".parse().unwrap()),
        machine: Some("pc 1".into()),
    };
    assert_eq!(install(&[], Some(HELD)), Ok(held.clone()));
    assert_eq!(
        install(&["--machine", "other"], Some(HELD)),
        Ok(Options {
            machine: Some("other".into()),
            ..held.clone()
        })
    );
    assert_eq!(
        install(&["--port", "18699"], Some(HELD)),
        Ok(Options {
            port: PORT,
            ..held.clone()
        })
    );
    assert_eq!(
        install(&["--api", "off"], Some(HELD)),
        Ok(Options { api: None, ..held })
    );
    // No API chosen stays so; an older install's command names none.
    let exe = r#""C:\Program Files\dstack\dmdns.exe""#;
    assert_eq!(
        install(&[], Some(&format!("{exe} service run --api off"))),
        Ok(opts(PORT, None))
    );
    assert_eq!(
        install(&[], Some(&format!("{exe} service run --port 4001"))),
        Ok(opts(4001, api()))
    );
    // An unquoted path, and a quote in a name.
    assert_eq!(
        install(
            &[],
            Some(r#"C:\d\dmdns.exe  service run --machine "a \"b\"" "#)
        ),
        Ok(Options {
            machine: Some(r#"a "b""#.into()),
            ..opts(PORT, api())
        })
    );
}

#[test]
fn an_installed_command_that_cannot_be_read_stops_the_install() {
    for bad in [
        "",
        "dmdns.exe",
        "dmdns.exe run --port 1",
        "dmdns.exe service status",
        "dmdns.exe service run --new 1",
        "dmdns.exe service run --port 0",
        r#""dmdns.exe service run"#,
    ] {
        let e = install(&[], Some(bad)).unwrap_err();
        assert!(e.contains("dmdns service uninstall"), "{bad:?}: {e}");
    }
}

#[test]
fn the_service_commands_are_read_with_their_port() {
    assert_eq!(install(&[], None), Ok(opts(PORT, api())));
    assert_eq!(install(&["--port", "4000"], None), Ok(opts(4000, api())));
    assert_eq!(parse(&args(&["run"])), Ok(Command::Run(opts(PORT, None))));
    assert_eq!(
        parse(&args(&["run", "--port", "4001"])),
        Ok(Command::Run(opts(4001, None)))
    );
    assert_eq!(parse(&args(&["uninstall"])), Ok(Command::Uninstall));
    assert_eq!(parse(&args(&["status"])), Ok(Command::Status));
    for bad in [
        &[][..],
        &["start"],
        &["install", "--port"],
        &["install", "--port", "0"],
        &["install", "--bind", "1"],
        &["install", "--port", "4000", "x"],
        &["install", "--port", "4000", "--port", "4001"],
        &["install", "--api", "8712"],
        &["install", "--machine", " "],
        &["install", "--machine"],
        &["uninstall", "now"],
        &["status", "--port", "4000"],
    ] {
        assert!(parse(&args(bad)).is_err(), "{bad:?}");
    }
    let e = parse(&args(&["status", "x"])).unwrap_err();
    assert!(e.contains("service status takes no argument"), "{e}");
    let e = parse(&args(&["install", "--api", "8712"])).unwrap_err();
    assert_eq!(e, "--api is <ip:port> or off, not \"8712\"");
    let e = parse(&args(&["run", "--api", "off", "--api", "off"])).unwrap_err();
    assert_eq!(e, "--api given twice");
}

#[test]
fn install_serves_the_status_api_on_8712_unless_told_otherwise() {
    assert_eq!(
        install(&["--api", "127.0.0.1:9000"], None),
        Ok(opts(PORT, Some("127.0.0.1:9000".parse().unwrap())))
    );
    assert_eq!(install(&["--api", "off"], None), Ok(opts(PORT, None)));
    assert_eq!(
        install(&["--machine", " mbc-snv "], None),
        Ok(Options {
            machine: Some("mbc-snv".into()),
            ..opts(PORT, api())
        })
    );
    assert_eq!(super::super::API_PORT, 8712);
    assert_eq!(super::super::API.to_string(), "0.0.0.0:8712");
}

#[test]
fn the_foreground_hub_serves_no_api_unless_asked() {
    assert_eq!(cli::parse(&args(&[])), Ok(Mode::Serve(opts(PORT, None))));
    assert_eq!(
        cli::parse(&args(&["--api", "0.0.0.0:8712", "--port", "4000"])),
        Ok(Mode::Serve(opts(4000, api())))
    );
    assert_eq!(
        cli::parse(&args(&["--machine", "x", "--api", "127.0.0.1:1"])),
        Ok(Mode::Serve(Options {
            machine: Some("x".into()),
            ..opts(PORT, Some("127.0.0.1:1".parse().unwrap()))
        }))
    );
    assert_eq!(
        cli::parse(&args(&["--port", "1", "--version"])),
        Ok(Mode::Version)
    );
    assert_eq!(cli::parse(&args(&["-h"])), Ok(Mode::Help));
    assert!(cli::parse(&args(&["--api"])).is_err());
    assert_eq!(cli::api_of("off"), Ok(None));
    let o = opts(PORT, api());
    let a = o.api().unwrap();
    assert_eq!((a.addr, a.machine), (api().unwrap(), None));
    assert_eq!(opts(PORT, None).api(), None);
}

#[test]
fn dmdns_s_command_line_hands_service_on_and_only_as_its_first_word() {
    assert_eq!(
        cli::parse(&args(&["service", "install", "--port", "4000"])),
        Ok(Mode::Service(Command::Install(cli::Asked {
            port: Some(4000),
            ..cli::Asked::default()
        })))
    );
    assert_eq!(
        cli::parse(&args(&["service", "status"])),
        Ok(Mode::Service(Command::Status))
    );
    assert!(cli::parse(&args(&["service"])).is_err());
    assert!(cli::parse(&args(&["--port", "4000", "service", "status"])).is_err());
    assert_eq!(cli::port_of("65535"), Ok(65535));
    assert!(cli::port_of("0").is_err());
    assert!(cli::port_of("x").is_err());
}

#[test]
fn off_windows_the_service_is_refused_with_exit_2() {
    assert_eq!(refuse(Command::Status), 2);
    let text = refusal(&Command::Uninstall);
    assert!(text.contains("tools/linux/dmdns.service"), "{text}");
    #[cfg(not(windows))]
    assert_eq!(
        cli::main(&args(&["service", "status"]), no_api),
        std::process::ExitCode::from(2)
    );
}

/// A starter that serves nothing (the command line's test off Windows).
#[cfg(not(windows))]
fn no_api(_: &cli::Api, _: super::super::hub::Watch) -> Result<SocketAddr, String> {
    Err("no API in this test".into())
}

#[test]
fn the_scm_starts_service_run_with_the_api_and_names_only_another_port() {
    assert_eq!(
        launch_args(&opts(PORT, None)),
        ["service", "run", "--api", "off"]
    );
    assert_eq!(
        launch_args(&opts(4000, None)),
        ["service", "run", "--port", "4000", "--api", "off"]
    );
    // The install's command line carries the API (dstack #612).
    let installed = install(&[], None).unwrap();
    assert_eq!(
        launch_args(&installed),
        ["service", "run", "--api", "0.0.0.0:8712"]
    );
    let named = Options {
        machine: Some("pc 1".into()),
        ..opts(4000, api())
    };
    assert_eq!(
        launch_args(&named),
        [
            "service",
            "run",
            "--port",
            "4000",
            "--api",
            "0.0.0.0:8712",
            "--machine",
            "pc 1"
        ]
    );
    // What the SCM starts reads back as the options installed.
    assert_eq!(parse(&launch_args(&named)[1..]), Ok(Command::Run(named)));
    assert_eq!(
        parse(&launch_args(&installed)[1..]),
        Ok(Command::Run(installed))
    );
}

#[test]
fn the_service_runs_as_local_service_at_boot_and_restarts_after_1_10_and_60_s() {
    let o = opts(4000, api());
    let c = config(&o);
    assert_eq!(c.name, "dmdns");
    assert_eq!(c.display_name, "dstack mDNS hub (dmdns)");
    assert!(c.description.contains("dstack #612"), "{}", c.description);
    assert_eq!(c.account, r"NT AUTHORITY\LocalService");
    assert!(c.auto_start);
    assert_eq!(c.launch, launch_args(&o));
    assert_eq!(
        c.restarts,
        [
            Duration::from_secs(1),
            Duration::from_secs(10),
            Duration::from_secs(60)
        ]
    );
    assert_eq!(c.reset_after, Duration::from_secs(86_400));
    assert!(c.on_error_exit);
    assert!(c.unrestricted_sid);
    assert_eq!(
        config(&opts(PORT, api())).launch,
        ["service", "run", "--api", "0.0.0.0:8712"]
    );
}

#[test]
fn the_log_is_under_program_data_s_dstack_folder() {
    let base = |s: &str| Path::new(s).join("dstack").join("dmdns");
    assert_eq!(log_dir(Some(OsString::from(r"D:\PD"))), base(r"D:\PD"));
    assert_eq!(log_dir(None), base(r"C:\ProgramData"));
    assert_eq!(log_dir(Some(OsString::new())), base(r"C:\ProgramData"));
    assert_eq!(LOG_NAME, "dmdns.log");
    let dir = PathBuf::from(r"C:\ProgramData\dstack\dmdns");
    assert_eq!(
        grant_args(&dir),
        [
            OsString::from(r"C:\ProgramData\dstack\dmdns"),
            "/grant:r".into(),
            r"NT SERVICE\dmdns:(OI)(CI)M".into(),
            "/T".into(),
            "/Q".into(),
        ]
    );
}

#[test]
fn the_install_lets_udp_in_for_the_installed_program_only() {
    assert_eq!(
        allow_args(Path::new(r"C:\Program Files\dstack\dmdns.exe")),
        [
            "advfirewall",
            "firewall",
            "add",
            "rule",
            "name=dstack mDNS hub (dmdns) UDP in",
            "dir=in",
            "action=allow",
            r"program=C:\Program Files\dstack\dmdns.exe",
            "protocol=UDP",
            "profile=any",
            "enable=yes",
        ]
        .map(OsString::from)
    );
}

#[test]
fn the_uninstall_removes_the_rule_by_its_name() {
    assert_eq!(
        disallow_args(),
        [
            "advfirewall",
            "firewall",
            "delete",
            "rule",
            "name=dstack mDNS hub (dmdns) UDP in",
        ]
        .map(OsString::from)
    );
}

#[test]
fn a_failure_s_exit_is_its_win32_error_or_a_service_specific_one() {
    assert_eq!(
        exit_of(&io::Error::from_raw_os_error(10048)),
        Exit::Win32(10048)
    );
    assert_eq!(exit_of(&io::Error::from_raw_os_error(1)), Exit::Win32(1));
    assert_eq!(exit_of(&io::Error::from_raw_os_error(0)), Exit::Specific(1));
    assert_eq!(exit_of(&io::Error::other("no")), Exit::Specific(1));
}

#[test]
fn only_a_running_service_takes_a_stop_and_only_pending_states_wait() {
    let r = report(State::Starting);
    assert_eq!(
        (r.accepts_stop, r.checkpoint, r.wait_hint),
        (false, 1, Duration::from_secs(5))
    );
    let r = report(State::Running);
    assert_eq!(
        (r.accepts_stop, r.checkpoint, r.wait_hint),
        (true, 0, Duration::ZERO)
    );
    let r = report(State::Stopping);
    assert_eq!(
        (r.accepts_stop, r.checkpoint, r.wait_hint),
        (false, 1, Duration::from_secs(10))
    );
    for exit in [Exit::Done, Exit::Win32(5), Exit::Specific(1)] {
        let r = report(State::Stopped(exit));
        assert_eq!(r.state, State::Stopped(exit));
        assert_eq!(
            (r.accepts_stop, r.checkpoint, r.wait_hint),
            (false, 0, Duration::ZERO)
        );
    }
}

#[test]
fn stop_and_shutdown_stop_the_hub_interrogate_is_answered_the_rest_refused() {
    assert_eq!(answer(Control::Stop), Answer::Stop);
    assert_eq!(answer(Control::Shutdown), Answer::Stop);
    assert_eq!(answer(Control::Interrogate), Answer::Done);
    assert_eq!(answer(Control::Other), Answer::NotImplemented);
}

#[test]
fn the_errors_say_what_to_do() {
    let m = Act::Manage;
    let e = explain(m, "the service", Some(5), "Access is denied. (os error 5)");
    assert_eq!(
        e,
        "the service: Access is denied. (os error 5); run it from an elevated prompt (Run as \
         administrator)"
    );
    assert!(explain(m, "x", Some(1060), "t").ends_with("not installed (dmdns service install)"));
    assert!(explain(m, "x", Some(1063), "t").contains("run `dmdns` for the hub in this console"));
    assert!(explain(m, "x", Some(1072), "t").contains("marked for deletion"));
    assert_eq!(explain(m, "x", Some(2), "t"), "x: t");
    assert_eq!(explain(m, "x", None, "t"), "x: t");
}

#[test]
fn a_refused_start_is_the_service_s_account_never_a_missing_elevation() {
    let s = Act::Start;
    let e = explain(s, "the service's start", Some(5), "Access is denied.");
    assert!(
        e.contains("the service's account (LocalService) was refused"),
        "{e}"
    );
    assert!(!e.contains("elevated"), "{e}");
    assert_eq!(explain(s, "x", Some(1060), "t"), "x: t");
    assert_eq!(explain(s, "x", Some(1063), "t"), "x: t");
    assert_eq!(explain(s, "x", None, "t"), "x: t");
}

#[test]
fn the_service_s_binary_goes_to_program_files_dstack() {
    let at = |s: &str| Path::new(s).join("dstack").join("dmdns.exe");
    assert_eq!(
        install_path(Some(OsString::from(r"D:\Apps"))),
        at(r"D:\Apps")
    );
    assert_eq!(install_path(None), at(r"C:\Program Files"));
    assert_eq!(install_path(Some(OsString::new())), at(r"C:\Program Files"));
}

#[test]
fn install_copies_unless_it_runs_the_installed_binary_or_its_bytes_are_there() {
    let target = Path::new(r"C:\Program Files\dstack\dmdns.exe");
    let installed = Path::new(r"c:\program files\DSTACK\dmdns.EXE");
    let elsewhere = Path::new(r"C:\Users\a\Downloads\dmdns.exe");
    assert_eq!(place(installed, target, false), Place::Installed);
    assert_eq!(place(target, target, true), Place::Installed);
    assert_eq!(place(elsewhere, target, true), Place::Current);
    assert_eq!(place(elsewhere, target, false), Place::Copy);
}

#[test]
fn the_copy_replaces_the_installed_binary_only_whole() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("dmdns.exe");
    let dst = dir.path().join("pf").join("dstack").join("dmdns.exe");
    std::fs::write(&src, b"new binary").unwrap();
    assert!(!files_equal(&src, &dst).unwrap(), "missing: not equal");
    let new = with_suffix(&dst, ".new");
    assert_eq!(new, dst.with_file_name("dmdns.exe.new"));
    stage(&src, &new).unwrap();
    replace(&new, &dst, Duration::ZERO).unwrap();
    assert_eq!(std::fs::read(&dst).unwrap(), b"new binary");
    assert!(files_equal(&src, &dst).unwrap());
    assert!(
        !dst.with_file_name("dmdns.exe.new").exists(),
        "no copy left"
    );
    std::fs::write(&src, b"newer binary").unwrap();
    assert!(!files_equal(&src, &dst).unwrap());
    stage(&src, &new).unwrap();
    replace(&new, &dst, Duration::ZERO).unwrap();
    assert_eq!(std::fs::read(&dst).unwrap(), b"newer binary");
    // A source that cannot be read leaves the installed binary as it was.
    assert!(stage(&dir.path().join("gone.exe"), &new).is_err());
    assert!(!new.exists(), "no cut copy left");
    assert_eq!(std::fs::read(&dst).unwrap(), b"newer binary");
    // A target that cannot be read is an error, not "different".
    let folder = dir.path().join("folder.exe");
    std::fs::create_dir(&folder).unwrap();
    assert!(files_equal(&src, &folder).is_err());
}

/// resolume-snv, 22.12.2026: the SCM said "stopped" while the old process
/// was still ending, and the rename was refused with os error 5.
#[test]
fn a_replace_waits_for_the_old_process_to_let_its_file_go() {
    for code in [5, 32] {
        let dir = tempfile::tempdir().unwrap();
        let new = dir.path().join("dmdns.exe.new");
        std::fs::write(&new, b"new").unwrap();
        let mut tries = 0;
        replace_with(&new, Duration::from_secs(5), || {
            tries += 1;
            if tries < 3 {
                return Err(io::Error::from_raw_os_error(code));
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(tries, 3, "os error {code}");
    }
}

#[test]
fn a_replace_gives_up_after_its_wait_and_at_once_on_another_error() {
    let dir = tempfile::tempdir().unwrap();
    let new = dir.path().join("dmdns.exe.new");
    std::fs::write(&new, b"new").unwrap();
    let started = std::time::Instant::now();
    let mut tries = 0;
    let e = replace_with(&new, Duration::from_millis(250), || {
        tries += 1;
        Err(io::Error::from_raw_os_error(5))
    })
    .unwrap_err();
    assert_eq!(e.raw_os_error(), Some(5));
    assert!(tries > 1, "{tries}");
    assert!(started.elapsed() >= Duration::from_millis(250));
    assert!(!new.exists(), "no copy left");

    std::fs::write(&new, b"new").unwrap();
    let mut tries = 0;
    let e = replace_with(&new, Duration::from_secs(60), || {
        tries += 1;
        Err(io::Error::from_raw_os_error(2))
    })
    .unwrap_err();
    assert_eq!((e.raw_os_error(), tries), (Some(2), 1));
    assert!(!new.exists(), "no copy left");
}

/// The same with Windows' own refusal: a file held open without the right
/// to delete it, as a running program's is.
#[cfg(windows)]
#[test]
fn a_replace_waits_for_a_file_windows_holds() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (src, dst) = (dir.path().join("src.exe"), dir.path().join("dmdns.exe"));
    std::fs::write(&src, b"new").unwrap();
    std::fs::write(&dst, b"old").unwrap();
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&dst)
        .unwrap();
    let new = with_suffix(&dst, ".new");
    stage(&src, &new).unwrap();
    assert!(std::fs::rename(&new, &dst).is_err(), "the hold refuses it");
    let ends = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        drop(held);
    });
    replace(&new, &dst, Duration::from_secs(10)).unwrap();
    ends.join().unwrap();
    assert_eq!(std::fs::read(&dst).unwrap(), b"new");
}

#[test]
fn a_stop_or_start_waits_out_a_pending_state_only() {
    assert!(steady(Seen::Stopped));
    assert!(steady(Seen::Running));
    assert!(steady(Seen::Paused));
    assert!(!steady(Seen::Pending));
}

#[test]
fn status_exits_0_running_3_stopped_4_not_installed() {
    assert_eq!(status_exit(true, true), 0);
    assert_eq!(status_exit(true, false), 3);
    assert_eq!(status_exit(false, false), 4);
    assert_eq!(status_exit(false, true), 4);
}

/// The hub on a loopback port of the OS's, its address noted in `at`.
fn start_on(at: &mpsc::Sender<SocketAddr>) -> io::Result<Hub> {
    let hub = Hub::start(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?)?;
    at.send(hub.addr()).unwrap();
    Ok(hub)
}

#[test]
fn a_service_run_serves_until_its_stop_then_closes_its_links_and_port() {
    let (told_tx, told) = mpsc::channel::<Report>();
    let (at_tx, at) = mpsc::channel();
    let (stop, stopped) = mpsc::channel::<()>();
    let run = std::thread::spawn(move || {
        let mut tell = |r: Report| told_tx.send(r).unwrap();
        serve(|| start_on(&at_tx), &stopped, &mut tell)
    });
    let wait = Duration::from_secs(10);
    assert_eq!(told.recv_timeout(wait).unwrap(), report(State::Starting));
    assert_eq!(told.recv_timeout(wait).unwrap(), report(State::Running));
    let addr = at.recv_timeout(wait).unwrap();
    let mut device = TcpStream::connect(addr).expect("a link while it runs");
    device.set_read_timeout(Some(wait)).unwrap();
    // Running: nothing more is told until the stop.
    assert!(told.recv_timeout(Duration::from_millis(300)).is_err());
    stop.send(()).unwrap();
    assert_eq!(told.recv_timeout(wait).unwrap(), report(State::Stopping));
    assert_eq!(
        told.recv_timeout(wait).unwrap(),
        report(State::Stopped(Exit::Done))
    );
    assert_eq!(run.join().unwrap(), Exit::Done);
    // The link was closed by the hub's stop (its end read, no timeout).
    let read = device.read(&mut [0u8; 64]);
    assert!(
        matches!(read, Ok(0))
            || read.as_ref().is_err_and(|e| {
                !matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                )
            }),
        "{read:?}"
    );
    // And the port is no longer served.
    assert!(TcpStream::connect_timeout(&addr, Duration::from_secs(1)).is_err());
}

#[test]
fn the_service_and_the_foreground_bind_the_hub_on_loopback() {
    let hub = cli::bind(0).expect("a hub on a port of the OS's");
    let addr = hub.addr();
    assert!(addr.ip().is_loopback(), "{addr}");
    assert_ne!(addr.port(), 0);
    TcpStream::connect_timeout(&addr, Duration::from_secs(1)).expect("served");
}

#[test]
fn a_service_whose_control_handler_is_gone_stops_too() {
    let (stop, stopped) = mpsc::channel::<()>();
    drop(stop);
    let (at_tx, _at) = mpsc::channel();
    let mut told = Vec::new();
    let exit = serve(|| start_on(&at_tx), &stopped, &mut |r| told.push(r.state));
    assert_eq!(exit, Exit::Done);
    assert_eq!(
        told,
        [
            State::Starting,
            State::Running,
            State::Stopping,
            State::Stopped(Exit::Done)
        ]
    );
}

#[test]
fn a_hub_that_cannot_serve_stops_the_service_with_its_error_for_a_restart() {
    let (_stop, stopped) = mpsc::channel::<()>();
    let mut told = Vec::new();
    let exit = serve(
        || Err(io::Error::from_raw_os_error(10048)),
        &stopped,
        &mut |r| told.push(r),
    );
    assert_eq!(exit, Exit::Win32(10048));
    assert_eq!(
        told,
        [
            report(State::Starting),
            report(State::Stopped(Exit::Win32(10048)))
        ]
    );
}
