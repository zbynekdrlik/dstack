use super::*;

fn lost(holes: u64, frames: u64) -> Lost {
    Lost {
        holes,
        frames,
        newest: None,
        ..Lost::default()
    }
}

#[test]
fn a_copy_is_wholly_behind_the_furthest_end_and_in_no_hole() {
    // dstack #464: at a slot's switch between its socket and the kernel
    // ring, what the other source placed already.
    let mut h = Holes::default();
    assert!(!copy_of(None, &h, 0, 32), "the flow's first packet");
    assert!(copy_of(Some(64), &h, 0, 32));
    assert!(copy_of(Some(64), &h, 32, 64), "ending at the end");
    assert!(!copy_of(Some(64), &h, 40, 72), "past the end");
    assert!(!copy_of(Some(64), &h, 64, 96));
    let _ = h.open(32, 48);
    assert!(!copy_of(Some(64), &h, 32, 64), "it fills the hole");
    assert!(!copy_of(Some(64), &h, 40, 44), "inside the hole");
    assert!(!copy_of(Some(64), &h, 47, 64), "touching its last frame");
    assert!(!copy_of(Some(64), &h, 0, 33), "touching its first frame");
    assert!(copy_of(Some(64), &h, 48, 64), "right after the hole");
    assert!(copy_of(Some(64), &h, 0, 32), "right before the hole");
}

#[test]
fn a_hole_opens_and_an_empty_one_is_none() {
    let mut h = Holes::default();
    assert_eq!(h.open(10, 10), Lost::default());
    assert!(h.open_holes().is_empty());
    assert_eq!(h.open(10, 42), Lost::default());
    assert_eq!(h.open_holes(), [(10, 42)]);
}

#[test]
fn a_packet_that_covers_a_hole_removes_it() {
    let mut h = Holes::default();
    h.open(32, 64);
    h.open(96, 128);
    assert_eq!(h.fill(32, 64), (true, Lost::default()));
    assert_eq!(h.open_holes(), [(96, 128)]);
    // Wider than the hole: still filled.
    assert_eq!(h.fill(90, 130), (true, Lost::default()));
    assert!(h.open_holes().is_empty());
}

#[test]
fn a_packet_beside_a_hole_fills_nothing() {
    let mut h = Holes::default();
    h.open(32, 64);
    assert_eq!(h.fill(0, 32), (false, Lost::default()));
    assert_eq!(h.fill(64, 96), (false, Lost::default()));
    assert_eq!(h.open_holes(), [(32, 64)]);
}

#[test]
fn a_packet_over_one_end_of_a_hole_trims_it() {
    let mut h = Holes::default();
    h.open(32, 96);
    assert_eq!(h.fill(20, 40), (true, Lost::default()));
    assert_eq!(h.open_holes(), [(40, 96)]);
    assert_eq!(h.fill(80, 100), (true, Lost::default()));
    assert_eq!(h.open_holes(), [(40, 80)]);
}

#[test]
fn a_packet_over_two_holes_trims_both() {
    let mut h = Holes::default();
    h.open(0, 32);
    h.open(64, 96);
    h.open(200, 300);
    assert_eq!(h.fill(16, 80), (true, Lost::default()));
    assert_eq!(h.open_holes(), [(0, 16), (80, 96), (200, 300)]);
    // Across one whole hole into the next.
    assert_eq!(h.fill(10, 250), (true, Lost::default()));
    assert_eq!(h.open_holes(), [(0, 10), (250, 300)]);
}

#[test]
fn a_packet_inside_a_hole_splits_it() {
    let mut h = Holes::default();
    h.open(0, 32);
    h.open(64, 160);
    h.open(200, 232);
    assert_eq!(h.fill(96, 128), (true, Lost::default()));
    assert_eq!(h.open_holes(), [(0, 32), (64, 96), (128, 160), (200, 232)]);
}

#[test]
fn a_full_set_loses_its_oldest_to_a_new_hole_or_a_split() {
    let mut h = Holes::default();
    for k in 0..HOLES as u64 {
        assert_eq!(h.open(100 * k, 100 * k + 10), Lost::default());
    }
    assert_eq!(h.open_holes().len(), HOLES);
    // A 17th hole: the oldest (0..10) is lost.
    assert_eq!(h.open(5_000, 5_032), lost(1, 10));
    assert_eq!(h.open_holes().first(), Some(&(100, 110)));
    assert_eq!(h.open_holes().last(), Some(&(5_000, 5_032)));
    // A split of the newest needs room: the oldest (100..110) goes.
    assert_eq!(h.fill(5_010, 5_020), (true, lost(1, 10)));
    let open = h.open_holes();
    assert_eq!(open.len(), HOLES);
    assert_eq!(open[0], (200, 210));
    assert_eq!(&open[HOLES - 2..], [(5_000, 5_010), (5_020, 5_032)]);
    // A split of the oldest itself in a full set: its first part is the
    // oldest and goes, the second stays in order.
    assert_eq!(h.fill(202, 205), (true, lost(1, 2)));
    assert_eq!(h.open_holes()[0], (205, 210));
    assert_eq!(h.open_holes()[1], (300, 310));
}

#[test]
fn a_hole_expires_once_its_end_is_at_the_playout_point() {
    let mut h = Holes::default();
    h.open(64, 96);
    h.open(160, 192);
    assert_eq!(h.expire(95), Lost::default());
    assert_eq!(h.expire(96), lost(1, 32));
    assert_eq!(h.open_holes(), [(160, 192)]);
    assert_eq!(h.expire(96), Lost::default());
    h.open(300, 301);
    assert_eq!(h.expire(10_000), lost(2, 33));
    assert!(h.open_holes().is_empty());
}

#[test]
fn a_clear_loses_every_open_hole() {
    let mut h = Holes::default();
    assert_eq!(h.clear(), Lost::default());
    h.open(0, 5);
    h.open(10, 30);
    assert_eq!(h.clear(), lost(2, 25));
    assert!(h.open_holes().is_empty());
    assert_eq!(h.clear(), Lost::default());
}

#[test]
fn a_flow_s_first_packet_opens_nothing_and_a_contiguous_one_neither() {
    let (mut end, mut h) = (None, Holes::default());
    assert_eq!(place(&mut end, &mut h, 100, 132, true), Placed::default());
    assert_eq!(end, Some(132));
    assert_eq!(place(&mut end, &mut h, 132, 164, true), Placed::default());
    assert_eq!((end, h.open_holes().len()), (Some(164), 0));
}

#[test]
fn a_jump_opens_a_hole_and_its_filler_in_time_is_a_reorder() {
    let (mut end, mut h) = (Some(64), Holes::default());
    assert_eq!(place(&mut end, &mut h, 96, 128, true), Placed::default());
    assert_eq!((end, h.open_holes()), (Some(128), &[(64, 96)][..]));
    let placed = place(&mut end, &mut h, 64, 96, true);
    assert_eq!(
        placed,
        Placed {
            out_of_order: true,
            reordered: true,
            lost: Lost::default()
        }
    );
    assert_eq!((end, h.open_holes().len()), (Some(128), 0));
    // A repeat: out of order, no reorder, the end kept.
    let placed = place(&mut end, &mut h, 64, 96, true);
    assert_eq!((placed.out_of_order, placed.reordered), (true, false));
    assert_eq!(end, Some(128));
}

/// A filler past the playout (late): its frames were read already, so it
/// is no reorder ("not lost" would be wrong), though the hole closes.
#[test]
fn a_late_filler_is_no_reorder() {
    let (mut end, mut h) = (Some(64), Holes::default());
    place(&mut end, &mut h, 96, 128, true);
    let placed = place(&mut end, &mut h, 64, 96, false);
    assert_eq!((placed.out_of_order, placed.reordered), (true, false));
    assert!(h.open_holes().is_empty());
}

/// A packet that begins before the end and reaches past it moves the end.
#[test]
fn an_overlap_past_the_end_moves_it_on() {
    let (mut end, mut h) = (Some(64), Holes::default());
    let placed = place(&mut end, &mut h, 60, 92, true);
    assert_eq!((placed.out_of_order, placed.reordered), (true, false));
    assert_eq!(end, Some(92));
}

/// A full set: the jump that opens a 17th hole loses the oldest.
#[test]
fn a_jump_into_a_full_set_loses_the_oldest() {
    let (mut end, mut h) = (Some(0), Holes::default());
    for k in 0..=HOLES as u64 {
        let p = place(&mut end, &mut h, 64 * k + 32, 64 * k + 64, true);
        let want = if k == HOLES as u64 {
            lost(1, 32)
        } else {
            Lost::default()
        };
        assert_eq!(p.lost, want, "{k}");
    }
}

/// dstack #379: a flow whose furthest end is a whole ring past the clock's
/// now starts over, its open holes lost; nearer, nothing changes.
#[test]
fn a_flow_starts_over_when_the_clock_goes_back_a_ring() {
    let ring = crate::media::ring::SLOTS as u64;
    let now = 1_000_000;
    let mut h = Holes::default();
    h.open(now + ring - 64, now + ring - 32);
    let mut end = Some(now + ring - 1);
    assert_eq!(follow_clock(&mut end, &mut h, now, 0), Lost::default());
    assert_eq!((end, h.open_holes().len()), (Some(now + ring - 1), 1));
    let mut end = Some(now + ring);
    assert_eq!(follow_clock(&mut end, &mut h, now, 0), lost(1, 32));
    assert_eq!((end, h.open_holes().len()), (None, 0));
    let mut none = None;
    assert_eq!(follow_clock(&mut none, &mut h, now, 0), Lost::default());
    assert_eq!(none, None);
}

/// dstack #489: a flow whose furthest end is a whole ring BEHIND the
/// clock's now by more than the reader's own clock moved since that end
/// (our clock stepped forward to a new base) starts over too, its open
/// holes lost; nearer, or a silence the reader's clock lived through on
/// the same base, nothing changes.
#[test]
fn a_flow_starts_over_when_the_clock_goes_a_ring_past_its_end() {
    let ring = crate::media::ring::SLOTS as u64;
    let now = 10_000_000;
    let mut h = Holes::default();
    h.open(now - ring - 64, now - ring - 32);
    let mut end = Some(now - ring + 1);
    assert_eq!(follow_clock(&mut end, &mut h, now, 0), Lost::default());
    assert_eq!((end, h.open_holes().len()), (Some(now - ring + 1), 1));
    // A silence of 3 rings, lived through by the reader: the same base.
    let mut end = Some(now - 3 * ring);
    assert_eq!(
        follow_clock(&mut end, &mut h, now, 2 * ring + 1),
        Lost::default()
    );
    assert_eq!((end, h.open_holes().len()), (Some(now - 3 * ring), 1));
    // The same distance with a ring less of the reader's time: a step.
    assert_eq!(follow_clock(&mut end, &mut h, now, 2 * ring), lost(1, 32));
    assert_eq!((end, h.open_holes().len()), (None, 0));
    let mut h = Holes::default();
    h.open(now - ring - 64, now - ring - 32);
    let mut end = Some(now - ring);
    assert_eq!(follow_clock(&mut end, &mut h, now, 0), lost(1, 32));
    assert_eq!((end, h.open_holes().len()), (None, 0));
}

/// dstack #408: a loss carries its newest hole's start, from each way a
/// hole is lost (expired, pushed out of a full set, cleared); none lost,
/// none.
#[test]
fn a_loss_carries_its_newest_hole_s_start() {
    let mut h = Holes::default();
    h.open(32, 64);
    h.open(96, 128);
    h.open(200, 232);
    assert_eq!(h.expire(10).newest, None);
    assert_eq!(h.expire(128).newest, Some(96));
    assert_eq!(h.clear().newest, Some(200));
    let mut h = Holes::default();
    for k in 0..HOLES as u64 {
        h.open(100 * k, 100 * k + 10);
    }
    assert_eq!(
        h.open(5_000, 5_010).newest,
        Some(0),
        "the oldest pushed out"
    );
    // The equality is the counts only.
    assert_eq!(
        Lost {
            holes: 1,
            frames: 2,
            newest: Some(7),
            ..Lost::default()
        },
        Lost {
            holes: 1,
            frames: 2,
            newest: None,
            ..Lost::default()
        }
    );
    assert_ne!(lost(1, 2), lost(1, 3));
    assert_ne!(lost(1, 2), lost(2, 2));
}

/// dstack #524: each hole given up is listed, start..end in the order
/// given up: by the playout point, a flow's end, a split and a full set.
#[test]
fn each_lost_hole_is_listed_in_the_order_given_up() {
    let mut h = Holes::default();
    h.open(10, 20);
    h.open(30, 45);
    h.open(60, 70);
    let lost = h.expire(50);
    assert_eq!(lost.runs(), [(10, 20), (30, 45)]);
    assert_eq!((lost.holes, lost.frames), (2, 25));
    assert_eq!(h.clear().runs(), [(60, 70)]);
    assert!(h.clear().runs().is_empty());
    assert!(Lost::default().runs().is_empty());
    // A full set: the oldest is pushed out by a new hole and by a split.
    let mut h = Holes::default();
    for k in 0..HOLES as u64 {
        h.open(100 * k, 100 * k + 10);
    }
    assert_eq!(h.open(5_000, 5_010).runs(), [(0, 10)]);
    let (filled, lost) = h.fill(5_002, 5_004);
    assert!(filled);
    assert_eq!(lost.runs(), [(100, 110)]);
    // Every open hole at once: all HOLES listed.
    let lost = h.clear();
    assert_eq!(lost.runs().len(), HOLES);
    assert_eq!(lost.holes, HOLES as u64);
    assert_eq!(lost.runs()[0], (200, 210));
    assert_eq!(lost.runs()[HOLES - 1], (5_004, 5_010));
    // The runs are not part of the equality.
    assert_eq!(
        lost,
        Lost {
            holes: HOLES as u64,
            frames: lost.frames,
            ..Lost::default()
        }
    );
}
