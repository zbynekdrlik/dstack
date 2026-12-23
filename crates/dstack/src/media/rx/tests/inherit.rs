//! dstack #664: a program the app starts holds none of the device's flow
//! ports. SNV, 23.12.2026: a download SongPlayer had started outlived it and
//! kept all 32, so the device could not open for an hour.

use std::process::{Child, Command, Stdio};

use super::*;

/// A program that runs until it is stopped, or 60 s.
struct Program(Child);

impl Program {
    fn start() -> Program {
        #[cfg(windows)]
        let mut c = Command::new("ping");
        #[cfg(windows)]
        c.args(["-n", "60", "127.0.0.1"]);
        #[cfg(not(windows))]
        let mut c = Command::new("sleep");
        #[cfg(not(windows))]
        c.arg("60");
        Program(
            c.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_program_the_app_started_does_not_hold_the_flow_ports() {
    // Below every OS's range of chosen ports, so no other test's socket
    // takes a freed one before the check.
    let (s, base) = (27_200u16..27_900)
        .step_by(MAX_FLOWS)
        .find_map(|b| {
            let rings: Arc<[Ring]> = vec![Ring::new()].into();
            Some((RxShared::new_at(RATE, LOOPBACK, rings, Some(b)).ok()?, b))
        })
        .expect("32 free ports in a row on loopback");
    let rx = Receiver::new(Arc::new(s)).unwrap();
    let mut program = Program::start();
    drop(rx);
    // The first one held ends the check: each waits 5 s.
    let held = (base..)
        .take(MAX_FLOWS)
        .find(|port| !crate::winsock::comes_free((LOOPBACK, *port).into()));
    assert!(
        program.0.try_wait().unwrap().is_none(),
        "the program ran during the check"
    );
    assert_eq!(held, None, "a port the program holds");
}
