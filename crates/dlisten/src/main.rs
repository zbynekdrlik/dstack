// SPDX-License-Identifier: MIT OR Apache-2.0
#![cfg_attr(windows, windows_subsystem = "windows")]

//! `dlisten`: plays Dante audio on a local output (dstack #139), see the
//! library. It has no window and no tray of its own: dtray shows it, and
//! its Output menu sends `app output <n>` (the owner's ROZHODNUTÉ of
//! 6.11.2026). The binary is glue: the command line ([`dlisten::cli`]), the
//! session (`session`: the dlink device and the output), the log (stderr
//! and `<state file>.log`), Ctrl+C, and `--autostart`. On Windows it is a
//! GUI-subsystem program: its output goes to the console it was started
//! from, if any. Exit codes: 0 done, 1 a failure (the
//! device or the output did not start; with `--api` it stays up instead,
//! says so in its status and tries again, dstack #713), 2 a usage error.

use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use dlisten::cli::{self, Command, Options};
use dlisten::contract::{Failed, Phase};
use dlisten::outputs;
use dstack_endpoint::host::{self, init_log};

use session::{Event, Session};

mod api;
mod audio;
#[cfg(not(windows))]
mod os_linux;
mod session;
#[cfg(windows)]
mod win;

#[cfg(not(windows))]
use os_linux as os;
#[cfg(windows)]
use win as os;

/// The main thread's tick (dtray's choices come at once): the RX pull's
/// look (dstack #307: an idle drain keeps the flow alive within its 2 s,
/// so a tick is kept on time whatever event came between).
const TICK: Duration = Duration::from_millis(250);
/// Every how many ticks the status is logged (10 s).
const LOG_EVERY: u32 = 40;
/// Every how many ticks the contract API's view is refreshed (1 s).
const API_EVERY: u32 = 4;
/// Every how many ticks the output devices are read again (5 s; every tick
/// for a while after trouble, [`dlisten::follow::look_due`], dstack #598).
const OUTPUTS_EVERY: u32 = 20;
/// Every how many ticks a failed start is tried again (5 s; a run with the
/// contract API, dstack #713).
const START_EVERY: u32 = 20;

fn main() -> ExitCode {
    #[cfg(windows)]
    let (attached, has_stderr) = win::attach_console();
    #[cfg(not(windows))]
    let (attached, has_stderr) = (true, true);
    let boxed = dlisten::alert::shows_box(attached, has_stderr);
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match cli::parse(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("dlisten: {e}\n\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };
    let done = match command {
        Command::Help => {
            println!("{}", cli::USAGE);
            Ok(())
        }
        Command::Version => {
            println!("dlisten {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::ListOutputs => list(),
        Command::Autostart { on, args } => autostart(on, &args),
        Command::Run(o) => run(&o),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("dlisten: {e}");
            fail(&e, boxed);
            ExitCode::FAILURE
        }
    }
}

/// A failure the user must see: stderr, and a message box when nothing
/// reads stderr (`boxed`: a Windows start from Explorer or the Run value,
/// [`dlisten::alert::shows_box`]).
fn fail(text: &str, boxed: bool) {
    eprintln!("dlisten: {text}");
    #[cfg(windows)]
    if boxed {
        win::message(&format!("dlisten: {text}"));
    }
    #[cfg(not(windows))]
    let _ = boxed;
}

/// `--list-outputs`.
fn list() -> Result<(), String> {
    init_log(None);
    let (_, described) = audio::outputs()?;
    println!("{}", outputs::list_text(&described)?);
    Ok(())
}

/// `--autostart on|off`: the logon start runs with `args`.
fn autostart(on: bool, args: &[String]) -> Result<(), String> {
    init_log(None);
    os::set_autostart(on, args)?;
    if os::autostart_on() != on {
        return Err("the start at logon did not change".into());
    }
    println!("dlisten: start at logon {}", if on { "on" } else { "off" });
    Ok(())
}

fn run(o: &Options) -> Result<(), String> {
    let name = session::name_of(o);
    let state = session::state_of(o, &name);
    let log = state.with_extension("log");
    host::start_log("dlisten", &log);
    // Before any socket (dstack #629).
    #[cfg(target_os = "linux")]
    if let Err(e) = host::leg_slice::join("dlisten") {
        tracing::warn!("dlisten: {e}");
    }
    let settings_file = dlisten::settings::path_for(&state);
    let (events, inbox) = mpsc::channel();
    // Off through the contract API (dstack #602) survives a restart.
    let loaded = dlisten::settings::load(&settings_file);
    let (off, mut problem) = dlisten::contract::start_off(&loaded, o.api.is_some());
    if let Err(e) = &loaded {
        tracing::warn!("dlisten: {e}");
    }
    // The output an off dlisten would play: read here and after each
    // switch, never each second (a reader holding the file would refuse
    // the save's rename on Windows).
    let mut off_output = off_output_of(&loaded, o);
    // The API first (a bind failure ends the start before any device),
    // with a status from its first answer.
    let view = api::Shared::default();
    show(&view, None, None, off_output.as_deref(), problem.as_deref());
    if !off {
        let mut v = view
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        v.fields = dlisten::contract::fields_starting();
        v.phase = Phase::On;
    }
    if let Some(addr) = o.api {
        api::start(
            addr,
            o.machine.as_deref(),
            o.api_token_file.as_deref(),
            view.clone(),
            events.clone(),
        )?;
    }
    // A start that failed, tried again below.
    let mut failed: Option<Failed> = None;
    let mut session = if off {
        tracing::info!(
            settings = %settings_file.display(),
            problem = problem.as_deref().unwrap_or("none"),
            "dlisten: off: no output, no Dante device"
        );
        if o.api.is_none() {
            tracing::warn!(
                "dlisten: off and no --api to switch it on: remove the state=off line from the settings file"
            );
        }
        None
    } else {
        match Session::start(o, events.clone()) {
            Ok(s) => Some(s),
            // With the contract API dlisten stays up, says why and tries
            // again: its failure box stands on a desktop nobody sees (a
            // start at logon), and the status then said "starting" for as
            // long (dstack #713).
            Err(e) if o.api.is_some() => {
                tracing::error!("dlisten: {e}: tried again every 5 s");
                failed = Some(Failed::new(e));
                None
            }
            Err(e) => return Err(e),
        }
    };
    show(
        &view,
        session.as_mut(),
        failed.as_ref(),
        off_output.as_deref(),
        problem.as_deref(),
    );

    let stopper = events.clone();
    host::on_ctrl_c("dlisten", move || {
        let _ = stopper.send(Event::Stop);
    })?;

    let mut ticks: u32 = 0;
    let mut next_tick = Instant::now() + TICK;
    let result = loop {
        let event = inbox.recv_timeout(next_tick.saturating_duration_since(Instant::now()));
        if Instant::now() >= next_tick {
            next_tick = (next_tick + TICK).max(Instant::now());
            ticks = ticks.wrapping_add(1);
            if let Some(s) = session.as_mut() {
                s.keep_pulled();
                if dlisten::follow::look_due(ticks, OUTPUTS_EVERY, s.trouble_ms()) {
                    s.refresh_outputs();
                }
                if ticks.is_multiple_of(LOG_EVERY) {
                    tracing::info!("dlisten: {}", s.line());
                }
                if let Some(why) = s.ended() {
                    let e = format!("the Dante device ended: {why}");
                    if o.api.is_none() {
                        break Err(e);
                    }
                    // As a failed start: said in the status, tried again.
                    tracing::error!("dlisten: {e}: started again within 5 s");
                    if let Some(s) = session.take() {
                        s.stop();
                    }
                    failed = Some(Failed::new(e));
                }
            }
            if let Some(f) = failed.as_mut()
                && ticks.is_multiple_of(START_EVERY)
            {
                match Session::start(o, events.clone()) {
                    Ok(s) => {
                        tracing::info!("dlisten: started after failed tries");
                        session = Some(s);
                        failed = None;
                    }
                    Err(e) => {
                        if f.again(e) {
                            tracing::error!("dlisten: {}: tried again every 5 s", f.why());
                        }
                    }
                }
            }
            if ticks.is_multiple_of(API_EVERY) {
                show(
                    &view,
                    session.as_mut(),
                    failed.as_ref(),
                    off_output.as_deref(),
                    problem.as_deref(),
                );
            }
        }
        match event {
            Ok(Event::Stop) => {
                tracing::info!("dlisten: Ctrl+C, stopping");
                break Ok(());
            }
            Ok(Event::Output(n)) => match session.as_mut() {
                Some(s) => {
                    if let Err(e) = s.choose_output(n) {
                        tracing::warn!("dlisten: the output {n}: {e}");
                    }
                }
                None => tracing::warn!("dlisten: the output {n}: dlisten has no device"),
            },
            Ok(Event::Config {
                output,
                caller,
                ticket,
                reply,
            }) => {
                if !ticket.take() {
                    tracing::warn!(
                        caller,
                        output,
                        "dlisten: an output choice the API gave up on: not applied"
                    );
                    continue;
                }
                let done =
                    match session.as_mut() {
                        Some(s) => s.choose_output_named(&output),
                        None => Err(dlisten::contract::refusal(&phase_of(failed.as_ref()))
                            .unwrap_or_default()),
                    };
                match &done {
                    Ok(()) => tracing::info!(
                        caller,
                        output,
                        "dlisten: the contract API's output choice applied"
                    ),
                    Err(e) => tracing::warn!(
                        caller,
                        output,
                        "dlisten: the contract API's output choice refused: {e}"
                    ),
                }
                show(
                    &view,
                    session.as_mut(),
                    failed.as_ref(),
                    off_output.as_deref(),
                    problem.as_deref(),
                );
                let _ = reply.send(done);
            }
            Ok(Event::State {
                on,
                caller,
                ticket,
                reply,
            }) => {
                let before = phase_word(session.is_some(), failed.is_some());
                let asked = if on { "on" } else { "off" };
                if !ticket.take() {
                    tracing::warn!(
                        caller,
                        before,
                        asked,
                        "dlisten: a switch the API gave up on: not applied"
                    );
                    continue;
                }
                let done = dlisten::contract::switch(
                    on,
                    &mut session,
                    &mut failed,
                    &settings_file,
                    || Session::start(o, events.clone()),
                    Session::stop,
                );
                let after = phase_word(session.is_some(), failed.is_some());
                off_output = off_output_of(&dlisten::settings::load(&settings_file), o);
                match &done {
                    Ok(()) => {
                        // A switch that saved the file reads it again.
                        problem = None;
                        tracing::info!(
                            caller,
                            before,
                            asked,
                            after,
                            "dlisten: switched through the contract API"
                        );
                    }
                    Err(e) => tracing::warn!(
                        caller,
                        before,
                        asked,
                        after,
                        "dlisten: the switch refused: {e}"
                    ),
                }
                show(
                    &view,
                    session.as_mut(),
                    failed.as_ref(),
                    off_output.as_deref(),
                    problem.as_deref(),
                );
                let _ = reply.send(done);
            }
            // The tick above ran when it was due.
            Err(RecvTimeoutError::Timeout) => {}
            // `events` stays here: never while running.
            Err(RecvTimeoutError::Disconnected) => break Ok(()),
        }
    };
    if let Some(s) = session {
        s.stop();
    }
    result
}

/// The output an off dlisten would play: the settings' choice, else
/// `--output`.
fn off_output_of(
    loaded: &Result<dlisten::settings::Settings, String>,
    o: &Options,
) -> Option<String> {
    loaded
        .as_ref()
        .ok()
        .and_then(|s| s.output.clone())
        .or_else(|| o.output.clone())
}

/// The switch's log word for a dlisten with a session, a failed start or
/// neither.
fn phase_word(session: bool, failed: bool) -> &'static str {
    match (session, failed) {
        (true, _) => "on",
        (false, true) => "on, not started",
        (false, false) => "off",
    }
}

/// The phase of a dlisten with no session: its start failed, or it is off.
fn phase_of(failed: Option<&Failed>) -> Phase {
    failed.map_or(Phase::Off, |f| Phase::Failed(f.why().to_string()))
}

/// Refreshes the contract API's view from the session, or with none from
/// the failed start (`failed`), else the off state; both with the output it
/// would play, `off_output`. `problem` makes an off dlisten bad.
fn show(
    view: &api::Shared,
    session: Option<&mut Session>,
    failed: Option<&Failed>,
    off_output: Option<&str>,
    problem: Option<&str>,
) {
    let next = match session {
        Some(s) => api::View {
            fields: dlisten::contract::fields_on(&s.app_json()),
            output: s.output_name(),
            outputs: s.output_names(),
            phase: Phase::On,
        },
        None => api::View {
            fields: match failed {
                Some(f) => dlisten::contract::fields_failed(off_output, f.why()),
                None => dlisten::contract::fields_off(off_output, problem),
            },
            output: off_output.map(str::to_string),
            outputs: Vec::new(),
            phase: phase_of(failed),
        },
    };
    *view
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
}
