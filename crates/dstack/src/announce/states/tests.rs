use super::*;

use std::net::Ipv4Addr;

use crate::device::{DeviceConfig, DeviceState};

const TEST_DEVICE: &str = include_str!("../../../../../config/test-device.toml");
/// A synthetic address (public repository, P6).
const IP: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 10);

fn records() -> Vec<ServiceRecord> {
    let cfg = DeviceConfig::from_toml(TEST_DEVICE).expect("config/test-device.toml");
    let state = DeviceState::from_config(&cfg);
    crate::announce::records(&state, &cfg, "test-device.local.", IP)
}

const VERDICTS: [Verdict; 3] = [Verdict::Filtered, Verdict::Open, Verdict::Unknown];
const VIAS: [Via; 3] = [Via::Service, Via::ServiceDown, Via::Process];

#[test]
fn the_keys_are_dstack_s_own_names() {
    assert_eq!(OLD_CLIENT_KEY, "dstack_old_client");
    assert_eq!(LEG_FILTER_KEY, "dstack_leg_filter");
    assert_eq!(MDNS_KEY, "dstack_mdns");
    assert_eq!(RESEND_KEY, "dstack_resend");
    assert_eq!(UNHEARD_KEY, "dstack_unheard");
}

/// dstack #609: only a verdict worth an alarm is a value; a filtered leg
/// and a leg not checked carry no key.
#[test]
fn the_leg_filter_is_a_value_only_while_not_filtered() {
    assert_eq!(leg_filter_word(None), None);
    assert_eq!(leg_filter_word(Some(Verdict::Filtered)), None);
    assert_eq!(leg_filter_word(Some(Verdict::Open)), Some("open"));
    assert_eq!(leg_filter_word(Some(Verdict::Unknown)), Some("unknown"));
}

/// dstack #612: only the app's own daemon is a value; the hub, a device
/// not started and a hub whose link is down (its record would reach the
/// network only at the reconnect, no longer true) carry no key.
#[test]
fn the_mdns_state_is_a_value_only_on_the_app_s_own_daemon() {
    assert_eq!(mdns_word(None), None);
    assert_eq!(mdns_word(Some(Via::Service)), None);
    assert_eq!(mdns_word(Some(Via::ServiceDown)), None);
    assert_eq!(mdns_word(Some(Via::Process)), Some("process"));
}

/// Equal states are an equal record: a change that leaves the TXT as it
/// was announces nothing, any change of a key or a value does.
#[test]
fn two_states_are_equal_exactly_when_their_txt_is() {
    let all = |o: Option<Version>| {
        let mut v = Vec::new();
        for l in [
            None,
            Some(Verdict::Filtered),
            Some(Verdict::Open),
            Some(Verdict::Unknown),
        ] {
            for m in [
                None,
                Some(Via::Service),
                Some(Via::ServiceDown),
                Some(Via::Process),
            ] {
                let s = States::new(o, l, m);
                v.push(s);
                v.extend(Missing::ALL.map(|r| s.with_resend(Some(r))));
            }
        }
        v
    };
    let mut every = all(None);
    every.extend(all(Some(Version::new(0, 6, 20))));
    every.extend(all(Some(Version::new(0, 6, 21))));
    for a in &every {
        for b in &every {
            assert_eq!(a == b, a.txt() == b.txt(), "{a:?} {b:?}");
        }
    }
    assert_eq!(
        States::new(None, Some(Verdict::Filtered), Some(Via::Service)),
        States::default()
    );
}

#[test]
fn the_txt_names_each_state_in_a_fixed_order() {
    assert_eq!(States::default().txt(), Vec::<String>::new());
    assert_eq!(States::default().describe(), "none");
    let all = States::new(
        Some(Version::new(0, 6, 20)),
        Some(Verdict::Open),
        Some(Via::Process),
    )
    .with_resend(Some(Missing::Silent))
    .with_unheard(Some("192.0.2.10:14593".parse().unwrap()));
    assert_eq!(
        all.txt(),
        [
            "dstack_old_client=0.6.20",
            "dstack_leg_filter=open",
            "dstack_mdns=process",
            "dstack_resend=silent",
            "dstack_unheard=192.0.2.10:14593"
        ]
    );
    assert_eq!(
        all.describe(),
        "dstack_old_client=0.6.20 dstack_leg_filter=open dstack_mdns=process dstack_resend=silent dstack_unheard=192.0.2.10:14593"
    );
    assert_eq!(
        States::default().with_resend(Some(Missing::NoFlow)).txt(),
        ["dstack_resend=no_flow"]
    );
    assert_eq!(States::default().with_resend(None), States::default());
    assert_eq!(States::default().with_unheard(None), States::default());
    assert_eq!(
        States::new(None, Some(Verdict::Unknown), None).txt(),
        ["dstack_leg_filter=unknown"]
    );
    assert_eq!(
        States::new(None, None, Some(Via::Process)).txt(),
        ["dstack_mdns=process"]
    );
    assert_eq!(
        States::new(None, None, Some(Via::ServiceDown)),
        States::default()
    );
}

/// The states ride on the ARC record only, after its own TXT; a healthy
/// device's records are exactly as before.
#[test]
fn the_states_ride_on_the_arc_record_only_and_none_change_nothing() {
    let before = records();
    let mut recs = before.clone();
    with_states(
        &mut recs,
        &States::new(None, Some(Verdict::Filtered), Some(Via::Service)),
    );
    assert_eq!(recs, before);
    with_states(
        &mut recs,
        &States::new(None, Some(Verdict::Open), Some(Via::Process)),
    );
    for (r, b) in recs.iter().zip(&before) {
        if r.service == ARC_SERVICE {
            assert_eq!(r.txt[..b.txt.len()], b.txt[..]);
            assert_eq!(
                r.txt[b.txt.len()..],
                ["dstack_leg_filter=open", "dstack_mdns=process"]
            );
            // The record still builds for mdns-sd, both keys in its TXT.
            let info = r.info().unwrap();
            assert_eq!(info.get_property_val_str(LEG_FILTER_KEY), Some("open"));
            assert_eq!(info.get_property_val_str(MDNS_KEY), Some("process"));
        } else {
            assert_eq!(r, b);
        }
    }
    assert_eq!(recs.iter().filter(|r| r.service == ARC_SERVICE).count(), 1);
}

/// A reader turns each word back into its state; any other text is none.
#[test]
fn each_word_reads_back_and_other_text_reads_none() {
    for v in VERDICTS {
        assert_eq!(Verdict::from_word(v.word()), Some(v));
    }
    for v in VIAS {
        assert_eq!(Via::from_word(v.word()), Some(v));
    }
    for other in ["", "Open", "opened", "service-down", "PROCESS", "x"] {
        assert_eq!(Verdict::from_word(other), None, "{other}");
        assert_eq!(Via::from_word(other), None, "{other}");
    }
}
