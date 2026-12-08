// SPDX-License-Identifier: MIT OR Apache-2.0

use std::sync::Mutex;

use super::*;

/// An output's volume as a test sets it (the WASAPI glue's stand-in).
struct Fake {
    hw: Hardware,
    level: Mutex<Result<Level, String>>,
}

impl Fake {
    fn new(hw: Hardware, scalar: f32, db: f32, muted: bool) -> Fake {
        Fake {
            hw,
            level: Mutex::new(Ok(Level { scalar, db, muted })),
        }
    }

    fn set(&self, scalar: f32, db: f32, muted: bool) {
        *self.level.lock().unwrap() = Ok(Level { scalar, db, muted });
    }

    fn fail(&self, why: &str) {
        *self.level.lock().unwrap() = Err(why.to_string());
    }
}

impl EndpointVolume for Fake {
    fn hardware(&self) -> Result<Hardware, String> {
        Ok(self.hw)
    }

    fn level(&self) -> Result<Level, String> {
        self.level.lock().unwrap().clone()
    }
}

const BOTH: Hardware = Hardware {
    volume: true,
    mute: true,
};
const NONE: Hardware = Hardware {
    volume: false,
    mute: false,
};

fn level(scalar: f32, db: f32, muted: bool) -> Level {
    Level { scalar, db, muted }
}

/// -10 dB as an amplitude, 10^(-10/20).
const MINUS_10_DB: f32 = 0.316_227_77;

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-6
}

#[test]
fn dsend_applies_only_what_is_the_hardware_s() {
    // dsend-audio: both are the hardware's. The level in dB is applied
    // as Windows plays a speaker (owner's coordinator, 8.12.2026: Windows'
    // own curve, never the slider's position): -10 dB is 0.3162, -6.02 dB
    // about a half, 0 dB the samples as they are.
    assert!(near(gain(level(0.5, -10.0, false), BOTH), MINUS_10_DB));
    assert!(near(gain(level(0.75, -6.0206, false), BOTH), 0.5));
    assert_eq!(gain(level(1.0, 0.0, false), BOTH), 1.0);
    assert_eq!(gain(level(0.5, -10.0, true), BOTH), 0.0);
    assert!(gain(level(0.0, -96.0, false), BOTH) < 2e-5);
    // A plain speaker: Windows applied both to the loopback already.
    assert_eq!(gain(level(0.3, -20.0, false), NONE), 1.0);
    assert_eq!(gain(level(0.3, -20.0, true), NONE), 1.0);
    // One of the two only.
    let volume = Hardware {
        volume: true,
        mute: false,
    };
    assert!(near(gain(level(0.5, -10.0, true), volume), MINUS_10_DB));
    let mute = Hardware {
        volume: false,
        mute: true,
    };
    assert_eq!(gain(level(0.5, -10.0, false), mute), 1.0);
    assert_eq!(gain(level(0.5, -10.0, true), mute), 0.0);
    // A level over 0 dB (a driver's boost) is held at the samples' own;
    // minus infinity is silence; a level that is no number is full level.
    assert_eq!(gain(level(1.0, 6.0, false), BOTH), 1.0);
    assert_eq!(gain(level(0.0, f32::NEG_INFINITY, false), BOTH), 0.0);
    assert_eq!(gain(level(0.5, f32::NAN, false), BOTH), 1.0);
}

#[test]
fn the_gain_is_shared_and_starts_at_full_level() {
    let g = Gain::default();
    assert_eq!(g.get(), 1.0);
    g.set(0.25);
    assert_eq!(g.get(), 0.25);
    g.set(0.0);
    assert_eq!(g.get(), 0.0);
}

fn all(fifo: &Fifo) -> Vec<f64> {
    let n = fifo.len();
    let mut out = vec![0.0; n * fifo.channels()];
    assert!(fifo.pop_planar(&mut out, n));
    out
}

/// L = 0.8 every frame, R = -0.4, interleaved.
fn packet(frames: usize) -> Vec<f32> {
    (0..frames).flat_map(|_| [0.8f32, -0.4]).collect()
}

#[test]
fn a_new_gain_ramps_over_one_packet_then_holds() {
    let fifo = Fifo::new(2, 64);
    let mut ramp = Ramp::default();
    // At full level: the samples as they came.
    assert_eq!(
        push_scaled(&fifo, &packet(4), 2, f64::from, 1.0, &mut ramp),
        4
    );
    let full = all(&fifo);
    assert_eq!(
        full,
        [0.8f32, 0.8, 0.8, 0.8, -0.4, -0.4, -0.4, -0.4].map(f64::from)
    );
    // 1 -> 0.5 over 4 frames: 0.875, 0.75, 0.625, 0.5.
    push_scaled(&fifo, &packet(4), 2, f64::from, 0.5, &mut ramp);
    let ramped = all(&fifo);
    let l = f64::from(0.8f32);
    let want = [0.875, 0.75, 0.625, 0.5];
    // The FIFO keeps f32: compare at its precision.
    for (k, g) in want.iter().enumerate() {
        assert!((ramped[k] - l * g).abs() < 1e-6, "{k}: {ramped:?}");
    }
    // Then held: exactly half.
    push_scaled(&fifo, &packet(4), 2, f64::from, 0.5, &mut ramp);
    let half = all(&fifo);
    assert_eq!(&half[..4], [l * 0.5; 4]);
    assert_eq!(&half[4..], [f64::from(-0.4f32) * 0.5; 4]);
    // A channel the packet lacks stays silent; no frame keeps the ramp.
    let wide = Fifo::new(2, 8);
    push_scaled(&wide, &[0.5f32, 0.25], 1, f64::from, 0.5, &mut ramp);
    assert_eq!(all(&wide), [0.25, 0.125, 0.0, 0.0]);
    assert_eq!(
        push_scaled(&wide, &[1.0f32; 4], 0, f64::from, 0.0, &mut ramp),
        0
    );
    push_scaled(&wide, &[1.0f32], 1, f64::from, 0.5, &mut ramp);
    assert_eq!(
        all(&wide),
        [0.5, 0.0],
        "an empty packet left the gain at 0.5"
    );
}

/// dstack #543 (marek-nb, 8.12.2026): on dsend-audio's endpoint the
/// slider never reached the loopback. Followed while the capture runs:
/// 0.5 halves the samples, mute is silence, unmute comes back.
#[test]
fn the_output_s_volume_and_mute_reach_the_captured_samples_while_running() {
    let ep = Fake::new(BOTH, 1.0, 0.0, false);
    let (mut follow, g) = (Follow::new(BOTH), Gain::default());
    let fifo = Fifo::new(2, 256);
    let mut ramp = Ramp::default();
    let mut capture = |follow: &mut Follow| {
        follow.look(&ep, &g);
        // Two packets: the ramp, then the held gain.
        push_scaled(&fifo, &packet(8), 2, f64::from, g.get(), &mut ramp);
        push_scaled(&fifo, &packet(8), 2, f64::from, g.get(), &mut ramp);
        let got = all(&fifo);
        got[8..16].to_vec()
    };
    let l = f64::from(0.8f32);
    let at = |got: Vec<f64>, want: f64| got.iter().all(|x| (x - want).abs() < 1e-6);
    assert_eq!(capture(&mut follow), [l; 8]);
    // The slider at -10 dB: the samples at 0.3162 of their level.
    ep.set(0.5, -10.0, false);
    let quiet = capture(&mut follow);
    assert!(at(quiet.clone(), l * f64::from(MINUS_10_DB)), "{quiet:?}");
    ep.set(0.5, -10.0, true);
    assert_eq!(capture(&mut follow), [0.0; 8]);
    ep.set(0.5, -10.0, false);
    let back = capture(&mut follow);
    assert!(at(back.clone(), l * f64::from(MINUS_10_DB)), "{back:?}");
    // A plain speaker's: Windows applied it, the samples stay.
    let speaker = Fake::new(NONE, 0.2, -30.0, true);
    let mut plain = Follow::new(NONE);
    plain.look(&speaker, &g);
    assert_eq!(g.get(), 1.0);
}

#[test]
fn the_log_says_what_dsend_applies_and_each_change() {
    let ep = Fake::new(BOTH, 0.5, -10.0, false);
    let (mut follow, g) = (Follow::new(BOTH), Gain::default());
    let info = |text: &str| {
        Some(Note {
            warn: false,
            text: text.to_string(),
        })
    };
    assert_eq!(
        follow.look(&ep, &g),
        info(
            "the captured output's volume: 50 % (-10.0 dB); dsend applies its volume and mute \
             (both are the output's hardware's: Windows never applies them to the loopback)"
        )
    );
    // Nothing changed: nothing said.
    assert_eq!(follow.look(&ep, &g), None);
    ep.set(0.304, -20.0, false);
    assert_eq!(
        follow.look(&ep, &g),
        info(
            "the captured output's volume is now 30 % (-20.0 dB) (was 50 % (-10.0 dB)): \
             dsend applies a gain of 0.10"
        )
    );
    ep.set(0.304, -20.0, true);
    assert_eq!(
        follow.look(&ep, &g),
        info(
            "the captured output's volume is now 30 % (-20.0 dB), muted (was 30 % (-20.0 dB)): \
             dsend applies a gain of 0.00"
        )
    );
    // A failed read: warned once until it changes, the gain kept.
    ep.fail("the device is gone");
    let warned = follow.look(&ep, &g);
    assert_eq!(
        warned,
        Some(Note {
            warn: true,
            text: "the captured output's volume could not be read: the device is gone \
                   (the gain stays 0.00)"
                .to_string()
        })
    );
    assert_eq!(follow.look(&ep, &g), None);
    assert_eq!(follow.look(&ep, &g), None);
    assert_eq!(g.get(), 0.0);
    ep.fail("another");
    assert!(follow.look(&ep, &g).is_some_and(|n| n.warn));
    // Read again at the same level: nothing new; the same error after it
    // is warned again.
    ep.set(0.304, -20.0, true);
    assert_eq!(follow.look(&ep, &g), None);
    ep.fail("another");
    assert!(follow.look(&ep, &g).is_some_and(|n| n.warn));
}

#[test]
fn the_log_names_what_windows_applies() {
    let g = Gain::default();
    let cases = [
        (
            NONE,
            "the captured output's volume: 20 % (-30.0 dB), muted; Windows applies its volume and mute \
             to the loopback: dsend leaves them",
        ),
        (
            Hardware {
                volume: true,
                mute: false,
            },
            "the captured output's volume: 20 % (-30.0 dB), muted; dsend applies its volume (the \
             hardware's); Windows applies its mute to the loopback",
        ),
        (
            Hardware {
                volume: false,
                mute: true,
            },
            "the captured output's volume: 20 % (-30.0 dB), muted; dsend applies its mute (the \
             hardware's); Windows applies its volume to the loopback",
        ),
    ];
    for (hw, text) in cases {
        let ep = Fake::new(hw, 0.2, -30.0, true);
        let mut follow = Follow::new(hw);
        assert_eq!(
            follow.look(&ep, &g).map(|n| n.text),
            Some(text.to_string()),
            "{hw:?}"
        );
    }
    let ep = Fake::new(NONE, 0.2, -30.0, true);
    let mut follow = Follow::new(NONE);
    follow.look(&ep, &g);
    ep.set(0.9, -2.0, false);
    assert_eq!(
        follow.look(&ep, &g).map(|n| n.text),
        Some(
            "the captured output's volume is now 90 % (-2.0 dB) (was 20 % (-30.0 dB), muted): \
             Windows applies it, dsend's gain stays 1.00"
                .to_string()
        )
    );
    assert_eq!(g.get(), 1.0);
}

/// dstack #543 (review): a capture opened on a muted or attenuated output
/// starts at its gain, never ramped down from full level.
#[test]
fn a_ramp_starts_at_the_gain_read_before_the_capture() {
    let fifo = Fifo::new(2, 16);
    let mut muted = Ramp::at(0.0);
    push_scaled(&fifo, &packet(4), 2, f64::from, 0.0, &mut muted);
    assert_eq!(all(&fifo), [0.0; 8]);
    let mut half = Ramp::at(0.5);
    push_scaled(&fifo, &packet(4), 2, f64::from, 0.5, &mut half);
    let got = all(&fifo);
    assert_eq!(&got[..4], [f64::from(0.8f32) * 0.5; 4]);
}

/// A packet with no frame leaves the ramp where it was (the next one
/// ramps from the last gain applied, not from a gain never heard).
#[test]
fn an_empty_packet_moves_no_ramp() {
    let fifo = Fifo::new(2, 16);
    let mut ramp = Ramp::at(0.5);
    let none: [f32; 0] = [];
    assert_eq!(push_scaled(&fifo, &none, 2, f64::from, 0.0, &mut ramp), 0);
    // Two frames: a ramp from a gain never heard would read on the first.
    push_scaled(&fifo, &packet(2), 2, f64::from, 0.5, &mut ramp);
    let (l, r) = (f64::from(0.8f32) * 0.5, f64::from(-0.4f32) * 0.5);
    assert_eq!(all(&fifo), [l, l, r, r]);
}

/// A change on an output with one of the two in hardware is dsend's to
/// apply, and the log says so.
#[test]
fn a_change_on_an_output_with_one_hardware_control_names_dsend_s_gain() {
    let g = Gain::default();
    let cases = [
        (
            Hardware {
                volume: true,
                mute: false,
            },
            "0.32",
        ),
        (
            Hardware {
                volume: false,
                mute: true,
            },
            "0.00",
        ),
    ];
    for (hw, gain_text) in cases {
        let ep = Fake::new(hw, 0.5, -10.0, false);
        let mut follow = Follow::new(hw);
        follow.look(&ep, &g);
        ep.set(0.5, -10.0, true);
        let note = follow.look(&ep, &g).map(|n| n.text).unwrap_or_default();
        assert!(
            note.ends_with(&format!(": dsend applies a gain of {gain_text}")),
            "{hw:?}: {note}"
        );
    }
}

/// dstack #565: each look keeps the level read (dB and mute) for dsend's
/// status, whoever applies it; a failed read keeps the last one.
#[test]
fn a_look_keeps_the_level_for_the_status() {
    let g = Gain::default();
    assert_eq!(g.heard(), None, "nothing read yet");
    let ep = Fake::new(NONE, 0.5, -10.0, false);
    let mut follow = Follow::new(NONE);
    follow.look(&ep, &g);
    assert_eq!(
        g.heard(),
        Some(Heard {
            db: -10.0,
            muted: false
        })
    );
    ep.set(0.5, -10.0, true);
    follow.look(&ep, &g);
    assert_eq!(
        g.heard(),
        Some(Heard {
            db: -10.0,
            muted: true
        })
    );
    // 0 dB unmuted is a level read, never "nothing read".
    ep.set(1.0, 0.0, false);
    follow.look(&ep, &g);
    assert_eq!(
        g.heard(),
        Some(Heard {
            db: 0.0,
            muted: false
        })
    );
    ep.set(0.25, -20.5, true);
    let hw = Follow::new(BOTH).look(&ep, &g);
    assert!(hw.is_some());
    assert_eq!(
        g.heard(),
        Some(Heard {
            db: -20.5,
            muted: true
        })
    );
    ep.fail("gone");
    follow.look(&ep, &g);
    assert_eq!(
        g.heard(),
        Some(Heard {
            db: -20.5,
            muted: true
        }),
        "a failed read keeps the last level"
    );
    // The gain is apart from the level kept.
    assert!(near(g.get(), 0.0));
}

/// dstack #565: the status's `volume` key is the level in dB (one
/// decimal) and the mute; null before a read or with no level.
#[test]
fn the_status_shows_the_level_in_db_and_the_mute() {
    assert_eq!(status(None), serde_json::Value::Null);
    assert_eq!(
        status(Some(Heard {
            db: -10.04,
            muted: false
        })),
        serde_json::json!({"db": -10.0, "muted": false})
    );
    assert_eq!(
        status(Some(Heard {
            db: -6.46,
            muted: true
        })),
        serde_json::json!({"db": -6.5, "muted": true})
    );
    assert_eq!(
        status(Some(Heard {
            db: f32::NAN,
            muted: true
        })),
        serde_json::Value::Null
    );
    // A level that rounds to 0 is written 0.0, never "-0.0" (dtray would
    // show "Volume: -0.0 dB"; JSON values compare -0.0 equal, the text
    // does not).
    assert_eq!(
        status(Some(Heard {
            db: -0.04,
            muted: false
        }))
        .to_string(),
        r#"{"db":0.0,"muted":false}"#
    );
}
