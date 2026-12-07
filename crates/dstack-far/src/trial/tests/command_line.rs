// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::trial::cli::{Command, MAX_SECONDS, Rx, Tx, ms_to_ns, parse};

fn words(s: &str) -> Vec<&str> {
    s.split_whitespace().collect()
}

fn refused(s: &str) -> String {
    parse(words(s)).expect_err(s)
}

#[test]
fn tx_takes_its_options_and_defaults() {
    assert_eq!(
        parse(words("tx --to 10.0.0.2:5004 --seconds 60")),
        Ok(Command::Tx(Tx {
            to: "10.0.0.2:5004".parse().unwrap(),
            bind: None,
            drop_every: 0,
            seconds: 60,
        }))
    );
    assert_eq!(
        parse(words(
            "tx --bind 10.0.0.1 --drop-every 2 --seconds 1 --to 10.0.0.2:5004"
        )),
        Ok(Command::Tx(Tx {
            to: "10.0.0.2:5004".parse().unwrap(),
            bind: Some("10.0.0.1".parse().unwrap()),
            drop_every: 2,
            seconds: 1,
        }))
    );
}

#[test]
fn rx_takes_its_options_and_defaults() {
    assert_eq!(
        parse(words(
            "rx --listen 10.0.0.2:5004 --from 10.0.0.1 --buffer-ms 5 --seconds 30"
        )),
        Ok(Command::Rx(Rx {
            listen: "10.0.0.2:5004".parse().unwrap(),
            from: "10.0.0.1".parse().unwrap(),
            buffer_ns: 5_000_000,
            grace_ns: None,
            retry_ns: None,
            seconds: 30,
        }))
    );
    assert_eq!(
        parse(words(
            "rx --listen 10.0.0.2:5004 --from 10.0.0.1 --buffer-ms 2.5 \
             --nack-grace-ms 0.3 --nack-retry-ms 0.75 --seconds 1"
        )),
        Ok(Command::Rx(Rx {
            listen: "10.0.0.2:5004".parse().unwrap(),
            from: "10.0.0.1".parse().unwrap(),
            buffer_ns: 2_500_000,
            grace_ns: Some(300_000),
            retry_ns: Some(750_000),
            seconds: 1,
        }))
    );
}

#[test]
fn help_and_version() {
    assert_eq!(parse(words("--help")), Ok(Command::Help));
    assert_eq!(parse(words("-h")), Ok(Command::Help));
    assert_eq!(parse(words("--version")), Ok(Command::Version));
    assert_eq!(parse(words("-V")), Ok(Command::Version));
}

#[test]
fn a_duration_is_over_0_and_at_most_1_s() {
    assert_eq!(ms_to_ns("0.5", "--x"), Ok(500_000));
    assert_eq!(ms_to_ns("1000", "--x"), Ok(1_000_000_000));
    assert!(ms_to_ns("1000.001", "--x").is_err());
    assert!(ms_to_ns("0", "--x").is_err());
    assert!(ms_to_ns("-1", "--x").is_err());
    assert!(ms_to_ns("NaN", "--x").is_err());
    assert!(ms_to_ns("five", "--x").is_err());
}

#[test]
fn a_bad_command_line_is_refused_with_its_reason() {
    assert_eq!(refused(""), "no command");
    assert_eq!(refused("send"), "unknown command send");
    assert_eq!(refused("tx --seconds 1"), "tx needs --to");
    assert_eq!(refused("tx --to 10.0.0.2:1"), "tx needs --seconds");
    assert_eq!(refused("tx --to"), "--to needs a value");
    assert_eq!(
        refused("tx --to 10.0.0.2 --seconds 1"),
        "--to: not a number: 10.0.0.2"
    );
    assert_eq!(
        refused("tx --to 10.0.0.2:1 --drop-every 1 --seconds 1"),
        "--drop-every: 1 is under 2"
    );
    assert_eq!(
        refused("tx --to 10.0.0.2:1 --loss 1"),
        "tx: unknown option --loss"
    );
    assert_eq!(
        refused("tx --to 10.0.0.2:1 --seconds 0"),
        "--seconds: 0 is not in 1..=86400"
    );
    assert!(
        parse(words(&format!(
            "tx --to 10.0.0.2:1 --seconds {MAX_SECONDS}"
        )))
        .is_ok()
    );
    assert!(
        parse(words(&format!(
            "tx --to 10.0.0.2:1 --seconds {}",
            MAX_SECONDS + 1
        )))
        .is_err()
    );
    let rx = "rx --listen 10.0.0.2:1 --from 10.0.0.1 --buffer-ms 5 --seconds 1";
    assert!(parse(words(rx)).is_ok());
    for (missing, reason) in [
        ("--listen 10.0.0.2:1", "rx needs --listen"),
        ("--from 10.0.0.1", "rx needs --from"),
        ("--buffer-ms 5", "rx needs --buffer-ms"),
        ("--seconds 1", "rx needs --seconds"),
    ] {
        assert_eq!(refused(&rx.replace(missing, "")), reason);
    }
    assert_eq!(
        refused(&format!("{rx} --drop-every 2")),
        "rx: unknown option --drop-every"
    );
    assert!(refused(&rx.replace("--buffer-ms 5", "--buffer-ms 0")).contains("not in (0"));
    // The grace under the deadline, the retry at least 0.1 ms.
    let five = "rx --listen 10.0.0.2:1 --from 10.0.0.1 --buffer-ms 5 --seconds 1";
    assert!(parse(words(&format!("{five} --nack-grace-ms 4.999"))).is_ok());
    assert!(refused(&format!("{five} --nack-grace-ms 5")).contains("under --buffer-ms"));
    assert!(parse(words(&format!("{five} --nack-retry-ms 0.1"))).is_ok());
    assert!(refused(&format!("{five} --nack-retry-ms 0.099")).contains("at least 0.1"));
}
