// SPDX-License-Identifier: MIT OR Apache-2.0

//! The hub's line and action (dstack #612): what each read shows, when
//! the install is offered, the commands and texts, and one real status
//! read from a listener of the test's own.

use std::net::TcpListener;
use std::sync::mpsc;

use serde_json::json;

use super::*;

const OURS: &str = "0.6.306";

fn status(app: &str, version: &str, health: &str, line: &str) -> Result<String, String> {
    Ok(json!({"app": app, "version": version, "health": health, "line": line}).to_string())
}

fn seen(status: Result<String, String>, service: Option<Service>, installer: bool) -> Seen {
    Seen {
        status,
        service,
        installer: installer.then(|| PathBuf::from("/opt/dstack/dmdns")),
        refused: None,
    }
}

/// [`seen`] whose `dmdns` may not be run elevated (`why`).
fn refused(status: Result<String, String>, service: Option<Service>, why: &str) -> Seen {
    Seen {
        refused: Some(why.to_string()),
        ..seen(status, service, true)
    }
}

#[test]
fn a_dmdns_outside_program_files_is_never_offered_and_the_line_says_why() {
    let why = "installed only from a dtray under C:\\Program Files (this one runs from D:\\x, \
               a folder its user can write)";
    let none = shown(
        &refused(
            Err("connection refused".into()),
            Some(Service::NotInstalled),
            why,
        ),
        OURS,
    );
    assert!(!none.install);
    assert_eq!(
        none.line,
        format!("mDNS hub: not installed (each app runs its own mDNS); no install here: {why}")
    );
    assert_eq!(none.colour, Colour::Grey, "the colour stays the hub's");
    let old = shown(
        &refused(status("dmdns", "0.6.305", "ok", ""), None, why),
        OURS,
    );
    assert!(!old.install);
    assert!(
        old.line.ends_with(&format!("; no install here: {why}")),
        "{}",
        old.line
    );
    // Nothing to offer anyway: no reason added.
    let current = shown(&refused(status("dmdns", OURS, "ok", "x"), None, why), OURS);
    assert_eq!(current.line, "mDNS hub: running v0.6.306, x");
    let pending = shown(&refused(Err("x".into()), Some(Service::Pending), why), OURS);
    assert_eq!(pending.line, "mDNS hub: starting or stopping");
}

#[test]
fn only_a_dtray_and_dmdns_under_program_files_may_run_it_elevated() {
    let pf = Path::new("/pf");
    let at = |dir: &str| {
        (
            Path::new(dir).join("dtray.exe"),
            Path::new(dir).join("dmdns.exe"),
        )
    };
    let (d, m) = at("/pf/dasio");
    assert_eq!(elevation(&d, &m, Some(pf)), Ok(()));
    let (d, m) = at("/PF/Dasio");
    assert_eq!(
        elevation(&d, &m, Some(pf)),
        Ok(()),
        "case as Windows compares"
    );
    let (d, m) = at("/home/u/Downloads");
    assert_eq!(
        elevation(&d, &m, Some(pf)),
        Err(
            "installed only from a dtray under /pf (this one runs from /home/u/Downloads, a \
             folder its user can write)"
                .to_string()
        )
    );
    // dtray in Program Files, the dmdns it would run elsewhere: refused.
    let (d, _) = at("/pf/dasio");
    let (_, m) = at("/tmp/x");
    assert!(elevation(&d, &m, Some(pf)).unwrap_err().contains("/tmp/x"));
    // The reverse too.
    let (_, m) = at("/pf/dasio");
    let (d, _) = at("/tmp/y");
    assert!(elevation(&d, &m, Some(pf)).unwrap_err().contains("/tmp/y"));
    // Program Files itself is no folder under it; unknown refuses.
    assert!(elevation(Path::new("/pf"), Path::new("/pf"), Some(pf)).is_err());
    let (d, m) = at("/pf/dasio");
    assert_eq!(
        elevation(&d, &m, None),
        Err("the Program Files folder is not known".to_string())
    );
    assert_eq!(
        elevation(&d, &m, Some(Path::new(""))),
        Err("the Program Files folder is not known".to_string())
    );
}

#[test]
fn a_running_hub_shows_its_version_links_and_health() {
    let s = shown(
        &seen(
            status("dmdns", OURS, "ok", "2 device links (obs, songplayer)"),
            Some(Service::Running),
            true,
        ),
        OURS,
    );
    assert_eq!(
        s,
        Shown {
            line: "mDNS hub: running v0.6.306, 2 device links (obs, songplayer)".into(),
            colour: Colour::Green,
            install: false,
        }
    );
    let warn = shown(&seen(status("dmdns", OURS, "warn", ""), None, true), OURS);
    assert_eq!(
        (warn.line.as_str(), warn.colour),
        ("mDNS hub: running v0.6.306", Colour::Orange)
    );
    for health in ["bad", "?"] {
        let bad = shown(&seen(status("dmdns", OURS, health, "x"), None, true), OURS);
        assert_eq!(bad.colour, Colour::Red, "{health}");
    }
}

#[test]
fn an_older_hub_is_offered_an_update_never_a_newer_one_a_downgrade() {
    let at = |v: &str, installer: bool| {
        shown(&seen(status("dmdns", v, "ok", ""), None, installer), OURS).install
    };
    assert!(at("0.6.305", true));
    assert!(at("0.5.999", true));
    assert!(!at("0.6.306", true));
    assert!(!at("0.6.307", true));
    assert!(!at("0.6.305", false), "no dmdns next to dtray: no action");
    assert!(older("x", OURS));
    assert!(older("0.6.306", "y"));
    assert!(!older("0.6.306", "0.6.306"));
    assert!(older("0.6.9", "0.6.10"), "numbers, not text");
}

#[test]
fn without_a_status_the_service_s_state_names_the_hub() {
    let why = Err("connection refused".to_string());
    let line = |service| shown(&seen(why.clone(), service, true), OURS);
    let running = line(Some(Service::Running));
    assert_eq!(
        running.line,
        "mDNS hub: running, no status on 127.0.0.1:8712 (connection refused): older than \
         v0.6.306?"
    );
    assert_eq!((running.colour, running.install), (Colour::Orange, true));
    let stopped = line(Some(Service::Stopped));
    assert_eq!(
        stopped.line,
        "mDNS hub: installed, stopped: the devices linked to it are off the network"
    );
    assert_eq!((stopped.colour, stopped.install), (Colour::Red, true));
    let none = line(Some(Service::NotInstalled));
    assert_eq!(
        none.line,
        "mDNS hub: not installed (each app runs its own mDNS)"
    );
    assert_eq!((none.colour, none.install), (Colour::Grey, true));
    let pending = line(Some(Service::Pending));
    assert_eq!(pending.line, "mDNS hub: starting or stopping");
    assert_eq!((pending.colour, pending.install), (Colour::Orange, false));
    let unread = line(Some(Service::Unread(
        "OpenSCManagerW failed (error 5)".into(),
    )));
    assert_eq!(
        unread.line,
        "mDNS hub: no status (connection refused), its service not read (OpenSCManagerW \
         failed (error 5))"
    );
    assert_eq!((unread.colour, unread.install), (Colour::Orange, true));
    // Linux: no service read.
    let linux = line(None);
    assert_eq!(
        linux.line,
        "mDNS hub: not running (no status on 127.0.0.1:8712)"
    );
    assert_eq!((linux.colour, linux.install), (Colour::Grey, true));
    assert!(!shown(&seen(why.clone(), None, false), OURS).install);
}

#[test]
fn another_app_or_an_unreadable_status_on_the_port_is_said() {
    let other = shown(&seen(status("dlisten", "1", "ok", ""), None, true), OURS);
    assert_eq!(
        other.line,
        "mDNS hub: 127.0.0.1:8712 answers as dlisten, not dmdns"
    );
    assert_eq!((other.colour, other.install), (Colour::Orange, true));
    let junk = shown(&seen(Ok("<html>".into()), None, false), OURS);
    assert!(
        junk.line
            .starts_with("mDNS hub: its status not read (the status is not JSON"),
        "{}",
        junk.line
    );
    assert_eq!((junk.colour, junk.install), (Colour::Orange, false));
    assert_eq!(status_of("{}"), Err("the status names no app".to_string()));
    assert_eq!(
        status_of(r#"{"app": "dmdns"}"#),
        Ok(Status {
            app: "dmdns".into(),
            version: "?".into(),
            health: "bad".into(),
            line: String::new(),
            addresses: Vec::new(),
        })
    );
}

#[test]
fn the_scm_s_states_read_as_the_hub_s() {
    assert_eq!(service_of(Ok(None)), Service::NotInstalled);
    assert_eq!(service_of(Ok(Some(1))), Service::Stopped);
    assert_eq!(service_of(Ok(Some(4))), Service::Running);
    for pending in [2, 3, 5, 6, 7] {
        assert_eq!(service_of(Ok(Some(pending))), Service::Pending);
    }
    assert_eq!(
        service_of(Err("x".into())),
        Service::Unread("x".to_string())
    );
    assert_eq!(Shown::default().line, "mDNS hub: not read yet");
    assert!(!Shown::default().install);
}

#[test]
fn the_hub_is_read_at_once_then_every_five_ticks() {
    assert!(due(None, 0));
    assert!(!due(Some(10), 14));
    assert!(due(Some(10), 15));
    assert!(due(Some(u32::MAX), 4), "across the wrap");
    assert!(!due(Some(u32::MAX), 3));
}

#[test]
fn the_installer_is_the_dmdns_next_to_dtray_only() {
    let dir = tempfile::tempdir().unwrap();
    let dtray = dir.path().join("dtray.exe");
    assert_eq!(installer_next_to(&dtray), None);
    let dmdns = dir.path().join(binary_name());
    std::fs::write(&dmdns, b"x").unwrap();
    assert_eq!(installer_next_to(&dtray), Some(dmdns));
    // A folder of that name is no binary.
    let other = tempfile::tempdir().unwrap();
    std::fs::create_dir(other.path().join(binary_name())).unwrap();
    assert_eq!(installer_next_to(&other.path().join("dtray")), None);
    assert_eq!(
        binary_name(),
        if cfg!(windows) { "dmdns.exe" } else { "dmdns" }
    );
}

#[test]
fn a_windows_install_s_result_is_told_with_what_to_do() {
    let ok = install_result(&Ok(0));
    assert!(ok.contains("installed and running"), "{ok}");
    assert!(ok.contains("Restart this PC's dstack apps"), "{ok}");
    let failed = install_result(&Ok(1));
    assert!(failed.contains("failed (exit 1)"), "{failed}");
    assert!(failed.contains("dmdns.log"), "{failed}");
    assert_eq!(
        install_result(&Err("administrator rights were not given".into())),
        "dtray: the mDNS hub was not installed: administrator rights were not given"
    );
    assert_eq!(INSTALL_ARGS, "service install");
    assert_eq!(SERVICE, dstack::announce::link::service::NAME);
}

#[test]
fn the_linux_commands_install_the_binary_and_unit_and_restart_it() {
    let beside = linux_commands(Path::new("/home/u/it's/dmdns"), true, OURS);
    assert_eq!(
        beside,
        "sudo install -m 0755 '/home/u/it'\\''s/dmdns' /usr/local/bin/dmdns\n\
         sudo install -m 0644 '/home/u/it'\\''s/dmdns.service' /etc/systemd/system/dmdns.service\n\
         sudo systemctl daemon-reload\n\
         sudo systemctl enable dmdns\n\
         sudo systemctl restart dmdns\n"
    );
    let fetched = linux_commands(Path::new("/opt/dmdns"), false, OURS);
    let lines: Vec<&str> = fetched.lines().collect();
    assert_eq!(
        lines[0],
        "curl -fsSL -o /tmp/dmdns.service \
         https://github.com/zbynekdrlik/dstack/releases/download/v0.6.306/dmdns.service"
    );
    assert_eq!(
        lines[2],
        "sudo install -m 0644 /tmp/dmdns.service /etc/systemd/system/dmdns.service"
    );
    assert_eq!(lines.len(), 6);
}

#[test]
fn only_a_200_answer_gives_its_body() {
    assert_eq!(
        body_of("HTTP/1.1 200 OK\r\ncontent-type: x\r\n\r\n{}"),
        Ok("{}")
    );
    assert_eq!(body_of("HTTP/1.0 200 OK\r\n\r\nb"), Ok("b"));
    assert_eq!(
        body_of("HTTP/1.1 404 Not Found\r\n\r\n{}"),
        Err("answered \"HTTP/1.1 404 Not Found\"".to_string())
    );
    assert!(body_of("SSH-2.0 200\r\n\r\nx").is_err());
    assert_eq!(body_of("HTTP/1.1 200"), Err("no HTTP response".to_string()));
}

#[test]
fn the_status_is_read_over_loopback_and_a_closed_port_says_why() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let (asked_tx, asked) = mpsc::channel();
    std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut req = [0u8; 512];
        let n = s.read(&mut req).unwrap();
        asked_tx
            .send(String::from_utf8_lossy(&req[..n]).to_string())
            .unwrap();
        s.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 15\r\n\r\n{\"app\":\"dmdns\"}")
            .unwrap();
    });
    assert_eq!(
        read_status(at, Duration::from_secs(5)),
        Ok("{\"app\":\"dmdns\"}".to_string())
    );
    let req = asked.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(req.starts_with("GET /api/status HTTP/1.1\r\n"), "{req}");
    // Nothing listens there now.
    let closed = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    assert!(read_status(closed, Duration::from_millis(500)).is_err());
    assert_eq!(STATUS_AT.to_string(), "127.0.0.1:8712");
}

/// The hub's status as v0.6.308 serves it, with the linked addresses.
fn with_addresses(app: &str, health: &str, addresses: Value) -> Result<String, String> {
    Ok(
        json!({"app": app, "version": "0.6.308", "health": health, "line": "",
        "addresses": addresses})
        .to_string(),
    )
}

/// Discovery goes through the hub on the addresses its status names
/// (`dmdns`, whatever its health), each a real IPv4 address; another
/// program on the port, a hub that names none (before v0.6.308), a text
/// that is no status or no answer at all name none.
#[test]
fn only_the_hub_s_linked_addresses_take_dtray_s_discovery() {
    let a = Ipv4Addr::new(192, 0, 2, 10);
    let b = Ipv4Addr::new(198, 51, 100, 7);
    let both = json!(["192.0.2.10", "198.51.100.7"]);
    assert_eq!(linked(&with_addresses("dmdns", "ok", both.clone())), [a, b]);
    assert_eq!(
        linked(&with_addresses("dmdns", "bad", json!(["192.0.2.10"]))),
        [a]
    );
    let odd = json!(["192.0.2.10", "fe80::1", 7, "198.51.100.7"]);
    assert_eq!(linked(&with_addresses("dmdns", "ok", odd)), [a, b]);
    assert!(linked(&with_addresses("dmdns", "ok", json!("192.0.2.10"))).is_empty());
    assert!(linked(&with_addresses("dlisten", "ok", both)).is_empty());
    assert!(linked(&status("dmdns", "0.6.306", "ok", "")).is_empty());
    assert!(linked(&Ok("not json".to_string())).is_empty());
    assert!(linked(&Err("connection refused".to_string())).is_empty());
}
