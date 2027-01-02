// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use dstack_audio_io::{Block, Process};

#[test]
fn the_channels_must_exist_and_be_used_once() {
    let ch = |inputs: &[u32], outputs: &[u32]| Channels {
        inputs: Inputs::Exact(inputs.to_vec()),
        outputs: outputs.to_vec(),
        block_frames: None,
    };
    assert_eq!(check_channels(&ch(&[0, 7], &[0, 1, 63]), 8, 64), Ok(()));
    assert_eq!(check_channels(&ch(&[], &[]), 0, 0), Ok(()));
    assert_eq!(
        check_channels(&ch(&[8], &[]), 8, 64),
        Err(Reason::Refused(
            "the driver has 8 input channels (asked for input 9)".into()
        ))
    );
    assert_eq!(
        check_channels(&ch(&[], &[0, 64]), 8, 64),
        Err(Reason::Refused(
            "the driver has 64 output channels (asked for output 65)".into()
        ))
    );
    assert_eq!(
        check_channels(&ch(&[1, 2, 1], &[]), 8, 64),
        Err(Reason::Refused("input channel 2 is asked for twice".into()))
    );
    assert_eq!(
        check_channels(&ch(&[], &[3, 3]), 8, 64),
        Err(Reason::Refused(
            "output channel 4 is asked for twice".into()
        ))
    );
}

#[test]
fn the_channels_used_have_one_supported_sample_type() {
    assert_eq!(one_sample(&[], "input"), Ok(None));
    assert_eq!(one_sample(&[18, 18, 18], "output"), Ok(Some(Sample::Int32)));
    assert_eq!(one_sample(&[27], "input"), Ok(Some(Sample::Int32In24)));
    assert_eq!(
        one_sample(&[18, 19], "output"),
        Err(Reason::Refused(
            "the driver's output channels mix sample types".into()
        ))
    );
    assert_eq!(
        one_sample(&[18, 20], "input"),
        Err(Reason::Refused(unsupported_sample_text(20)))
    );
}

/// What the hall's card reports (dstack #751).
const CARD: BlockSizes = BlockSizes {
    min: 32,
    max: 2048,
    preferred: 256,
    steps: Steps::PowersOfTwo,
};

fn no_block(frames: u32, offer: &str) -> Result<u32, Reason> {
    Err(Reason::Refused(format!(
        "the driver has no block of {frames} frames (it offers {offer})"
    )))
}

#[test]
fn with_no_block_named_the_preferred_one_is_taken_and_must_be_positive() {
    assert_eq!(CARD.admit(None), Ok(256));
    assert_eq!(BlockSizes::only(1).admit(None), Ok(1));
    for bad in [0, -1, i32::MIN] {
        assert_eq!(
            BlockSizes::only(bad).admit(None),
            Err(Reason::Refused(format!(
                "the driver prefers a buffer of {bad} frames"
            )))
        );
    }
}

#[test]
fn a_named_block_is_taken_when_it_is_a_doubling_of_the_smallest() {
    for frames in [32, 64, 128, 256, 512, 1024, 2048] {
        assert_eq!(CARD.admit(Some(frames)), Ok(frames));
    }
    for frames in [0, 16, 31, 33, 96, 127, 160, 2047, 4096, u32::MAX] {
        assert_eq!(
            CARD.admit(Some(frames)),
            no_block(frames, "32 to 2048, each double the last, preferred 256")
        );
    }
    // The smallest is no power of two itself.
    let card = BlockSizes { min: 48, ..CARD };
    assert!(card.offers(192) && !card.offers(144) && !card.offers(128));
}

#[test]
fn a_named_block_is_taken_when_it_lies_on_the_drivers_steps() {
    let card = BlockSizes {
        min: 24,
        max: 120,
        preferred: 50,
        steps: Steps::Linear(16),
    };
    for frames in [24, 40, 56, 104, 120, 50] {
        assert_eq!(card.admit(Some(frames)), Ok(frames));
    }
    for frames in [8, 23, 32, 48, 119, 136] {
        assert_eq!(
            card.admit(Some(frames)),
            no_block(frames, "24 to 120 in steps of 16, preferred 50")
        );
    }
}

#[test]
fn a_driver_with_no_steps_offers_its_smallest_largest_and_preferred() {
    let card = BlockSizes {
        min: 64,
        max: 512,
        preferred: 128,
        steps: Steps::Fixed,
    };
    for frames in [64, 128, 512] {
        assert_eq!(card.admit(Some(frames)), Ok(frames));
    }
    assert_eq!(
        card.admit(Some(256)),
        no_block(256, "64 or 512, preferred 128")
    );
    assert_eq!(
        BlockSizes::only(64).admit(Some(128)),
        no_block(128, "64, preferred 64")
    );
}

#[test]
fn sizes_that_make_no_sense_offer_nothing_between_them() {
    let steps = |min, max, steps| BlockSizes {
        min,
        max,
        preferred: 0,
        steps,
    };
    for card in [
        steps(0, 2048, Steps::PowersOfTwo),
        steps(0, 2048, Steps::Linear(32)),
        steps(-32, 2048, Steps::Linear(32)),
        steps(32, 2048, Steps::Linear(0)),
        steps(32, 2048, Steps::Linear(-2)),
    ] {
        assert!(!card.offers(64), "{card}");
        assert!(!card.offers(0), "{card}");
        assert!(card.offers(2048), "{card}");
    }
}

#[test]
fn off_windows_every_open_is_refused() {
    let mut d = Unsupported;
    assert_eq!(d.open("x", &Channels::default()), Err(Reason::WindowsOnly));
    assert_eq!(d.poll(), DeviceEvents::default());
    assert_eq!(d.consumed_frames(), 0);
    assert_eq!(d.latencies(), Started::default());
    d.close();
}

struct Nothing;

impl Process for Nothing {
    fn process(&mut self, _block: &mut Block<'_>) {}
}

#[test]
fn off_windows_no_engine_starts() {
    let opened = Opened {
        rate: 48_000.0,
        buffer_frames: 64,
        offers: crate::BlockSizes::only(64),
        driver_inputs: 0,
        driver_outputs: 2,
        inputs: vec![],
        outputs: vec![],
        input_sample: None,
        output_sample: Sample::Int32,
    };
    let engine = Engine::new(Box::new(Nothing), &opened);
    assert_eq!(Unsupported.start(engine), Err(Reason::WindowsOnly));
}
