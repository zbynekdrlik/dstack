use super::*;

/// The holes given up, `(start, end)` in the order given up.
type Runs = Vec<(u64, u64)>;

fn open(h: &mut Holes, start: u64, end: u64) -> Runs {
    let mut runs = Runs::new();
    h.open(start, end, |a, b| runs.push((a, b)));
    runs
}

fn fill(h: &mut Holes, start: u64, end: u64) -> (bool, Runs) {
    let mut runs = Runs::new();
    let filled = h.fill(start, end, |a, b| runs.push((a, b)));
    (filled, runs)
}

fn expire(h: &mut Holes, before: u64) -> Runs {
    let mut runs = Runs::new();
    h.expire(before, |a, b| runs.push((a, b)));
    runs
}

fn clear(h: &mut Holes) -> Runs {
    let mut runs = Runs::new();
    h.clear(|a, b| runs.push((a, b)));
    runs
}

fn follow(end: &mut Option<u64>, h: &mut Holes, now: u64, since: u64) -> Runs {
    let mut runs = Runs::new();
    follow_clock(end, h, now, since, |a, b| runs.push((a, b)));
    runs
}

/// [`super::place`], and the holes it gave up.
fn put(end: &mut Option<u64>, h: &mut Holes, start: u64, to: u64, in_time: bool) -> (Placed, Runs) {
    let mut runs = Runs::new();
    let placed = place(end, h, start, to, in_time, |a, b| runs.push((a, b)));
    (placed, runs)
}

#[test]
fn a_hole_opens_and_an_empty_one_is_none() {
    let mut h = Holes::default();
    assert_eq!(open(&mut h, 10, 10), []);
    assert!(h.open_holes().is_empty());
    assert_eq!(open(&mut h, 10, 42), []);
    assert_eq!(h.open_holes(), [(10, 42)]);
}

#[test]
fn a_packet_that_covers_a_hole_removes_it() {
    let mut h = Holes::default();
    open(&mut h, 32, 64);
    open(&mut h, 96, 128);
    assert_eq!(fill(&mut h, 32, 64), (true, vec![]));
    assert_eq!(h.open_holes(), [(96, 128)]);
    // Wider than the hole: still filled.
    assert_eq!(fill(&mut h, 90, 130), (true, vec![]));
    assert!(h.open_holes().is_empty());
}

#[test]
fn a_packet_beside_a_hole_fills_nothing() {
    let mut h = Holes::default();
    open(&mut h, 32, 64);
    assert_eq!(fill(&mut h, 0, 32), (false, vec![]));
    assert_eq!(fill(&mut h, 64, 96), (false, vec![]));
    assert_eq!(h.open_holes(), [(32, 64)]);
}

#[test]
fn a_packet_over_one_end_of_a_hole_trims_it() {
    let mut h = Holes::default();
    open(&mut h, 32, 96);
    assert_eq!(fill(&mut h, 20, 40), (true, vec![]));
    assert_eq!(h.open_holes(), [(40, 96)]);
    assert_eq!(fill(&mut h, 80, 100), (true, vec![]));
    assert_eq!(h.open_holes(), [(40, 80)]);
}

#[test]
fn a_packet_over_two_holes_trims_both() {
    let mut h = Holes::default();
    open(&mut h, 0, 32);
    open(&mut h, 64, 96);
    open(&mut h, 200, 300);
    assert_eq!(fill(&mut h, 16, 80), (true, vec![]));
    assert_eq!(h.open_holes(), [(0, 16), (80, 96), (200, 300)]);
    // Across one whole hole into the next.
    assert_eq!(fill(&mut h, 10, 250), (true, vec![]));
    assert_eq!(h.open_holes(), [(0, 10), (250, 300)]);
}

#[test]
fn a_packet_inside_a_hole_splits_it() {
    let mut h = Holes::default();
    open(&mut h, 0, 32);
    open(&mut h, 64, 160);
    open(&mut h, 200, 232);
    assert_eq!(fill(&mut h, 96, 128), (true, vec![]));
    assert_eq!(h.open_holes(), [(0, 32), (64, 96), (128, 160), (200, 232)]);
}

#[test]
fn a_full_set_loses_its_oldest_to_a_new_hole_or_a_split() {
    let mut h = Holes::default();
    for k in 0..HOLES as u64 {
        assert_eq!(open(&mut h, 100 * k, 100 * k + 10), []);
    }
    assert_eq!(h.open_holes().len(), HOLES);
    // A 17th hole: the oldest (0..10) is lost.
    assert_eq!(open(&mut h, 5_000, 5_032), [(0, 10)]);
    assert_eq!(h.open_holes().first(), Some(&(100, 110)));
    assert_eq!(h.open_holes().last(), Some(&(5_000, 5_032)));
    // A split of the newest needs room: the oldest (100..110) goes.
    assert_eq!(fill(&mut h, 5_010, 5_020), (true, vec![(100, 110)]));
    let open = h.open_holes();
    assert_eq!(open.len(), HOLES);
    assert_eq!(open[0], (200, 210));
    assert_eq!(&open[HOLES - 2..], [(5_000, 5_010), (5_020, 5_032)]);
    // A split of the oldest itself in a full set: its first part is the
    // oldest and goes, the second stays in order.
    assert_eq!(fill(&mut h, 202, 205), (true, vec![(200, 202)]));
    assert_eq!(h.open_holes()[0], (205, 210));
    assert_eq!(h.open_holes()[1], (300, 310));
}

#[test]
fn a_hole_expires_once_its_end_is_at_the_playout_point() {
    let mut h = Holes::default();
    open(&mut h, 64, 96);
    open(&mut h, 160, 192);
    assert_eq!(expire(&mut h, 95), []);
    assert_eq!(expire(&mut h, 96), [(64, 96)]);
    assert_eq!(h.open_holes(), [(160, 192)]);
    assert_eq!(expire(&mut h, 96), []);
    open(&mut h, 300, 301);
    assert_eq!(expire(&mut h, 10_000), [(160, 192), (300, 301)]);
    assert!(h.open_holes().is_empty());
}

#[test]
fn a_clear_loses_every_open_hole() {
    let mut h = Holes::default();
    assert_eq!(clear(&mut h), []);
    open(&mut h, 0, 5);
    open(&mut h, 10, 30);
    assert_eq!(clear(&mut h), [(0, 5), (10, 30)]);
    assert!(h.open_holes().is_empty());
    assert_eq!(clear(&mut h), []);
}

#[test]
fn a_flow_s_first_packet_opens_nothing_and_a_contiguous_one_neither() {
    let (mut end, mut h) = (None, Holes::default());
    assert_eq!(
        put(&mut end, &mut h, 100, 132, true),
        (Placed::default(), vec![])
    );
    assert_eq!(end, Some(132));
    assert_eq!(
        put(&mut end, &mut h, 132, 164, true),
        (Placed::default(), vec![])
    );
    assert_eq!((end, h.open_holes().len()), (Some(164), 0));
}

#[test]
fn a_jump_opens_a_hole_and_its_filler_in_time_is_a_reorder() {
    let (mut end, mut h) = (Some(64), Holes::default());
    assert_eq!(
        put(&mut end, &mut h, 96, 128, true),
        (Placed::default(), vec![])
    );
    assert_eq!((end, h.open_holes()), (Some(128), &[(64, 96)][..]));
    let (placed, lost) = put(&mut end, &mut h, 64, 96, true);
    assert_eq!(lost, []);
    assert_eq!(
        placed,
        Placed {
            out_of_order: true,
            reordered: true,
        }
    );
    assert_eq!((end, h.open_holes().len()), (Some(128), 0));
    // A repeat: out of order, no reorder, the end kept.
    let (placed, _) = put(&mut end, &mut h, 64, 96, true);
    assert_eq!((placed.out_of_order, placed.reordered), (true, false));
    assert_eq!(end, Some(128));
}

/// A filler past the playout (late): its frames were read already, so it
/// is no reorder ("not lost" would be wrong), though the hole closes.
#[test]
fn a_late_filler_is_no_reorder() {
    let (mut end, mut h) = (Some(64), Holes::default());
    put(&mut end, &mut h, 96, 128, true);
    let (placed, _) = put(&mut end, &mut h, 64, 96, false);
    assert_eq!((placed.out_of_order, placed.reordered), (true, false));
    assert!(h.open_holes().is_empty());
}

/// A packet that begins before the end and reaches past it moves the end.
#[test]
fn an_overlap_past_the_end_moves_it_on() {
    let (mut end, mut h) = (Some(64), Holes::default());
    let (placed, _) = put(&mut end, &mut h, 60, 92, true);
    assert_eq!((placed.out_of_order, placed.reordered), (true, false));
    assert_eq!(end, Some(92));
}

/// A full set: the jump that opens a 17th hole loses the oldest.
#[test]
fn a_jump_into_a_full_set_loses_the_oldest() {
    let (mut end, mut h) = (Some(0), Holes::default());
    for k in 0..=HOLES as u64 {
        let (_, lost) = put(&mut end, &mut h, 64 * k + 32, 64 * k + 64, true);
        let full = k == HOLES as u64;
        assert_eq!(lost, if full { vec![(0, 32)] } else { vec![] }, "{k}");
    }
}

/// dstack #379: a flow whose furthest end is a whole ring past the clock's
/// now starts over, its open holes lost; nearer, nothing changes.
#[test]
fn a_flow_starts_over_when_the_clock_goes_back_a_ring() {
    let ring = crate::media::ring::SLOTS as u64;
    let now = 1_000_000;
    let mut h = Holes::default();
    open(&mut h, now + ring - 64, now + ring - 32);
    let mut end = Some(now + ring - 1);
    assert_eq!(follow(&mut end, &mut h, now, 0), []);
    assert_eq!((end, h.open_holes().len()), (Some(now + ring - 1), 1));
    let mut end = Some(now + ring);
    assert_eq!(
        follow(&mut end, &mut h, now, 0),
        [(now + ring - 64, now + ring - 32)]
    );
    assert_eq!((end, h.open_holes().len()), (None, 0));
    let mut none = None;
    assert_eq!(follow(&mut none, &mut h, now, 0), []);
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
    open(&mut h, now - ring - 64, now - ring - 32);
    let mut end = Some(now - ring + 1);
    assert_eq!(follow(&mut end, &mut h, now, 0), []);
    assert_eq!((end, h.open_holes().len()), (Some(now - ring + 1), 1));
    // A silence of 3 rings, lived through by the reader: the same base.
    let mut end = Some(now - 3 * ring);
    assert_eq!(follow(&mut end, &mut h, now, 2 * ring + 1), []);
    assert_eq!((end, h.open_holes().len()), (Some(now - 3 * ring), 1));
    // The same distance with a ring less of the reader's time: a step.
    assert_eq!(
        follow(&mut end, &mut h, now, 2 * ring),
        [(now - ring - 64, now - ring - 32)]
    );
    assert_eq!((end, h.open_holes().len()), (None, 0));
    let mut h = Holes::default();
    open(&mut h, now - ring - 64, now - ring - 32);
    let mut end = Some(now - ring);
    assert_eq!(
        follow(&mut end, &mut h, now, 0),
        [(now - ring - 64, now - ring - 32)]
    );
    assert_eq!((end, h.open_holes().len()), (None, 0));
}

/// dstack #524: each hole given up is handed on, start..end in the order
/// given up: by the playout point, a flow's end, a split and a full set.
#[test]
fn each_lost_hole_is_handed_on_in_the_order_given_up() {
    let mut h = Holes::default();
    open(&mut h, 10, 20);
    open(&mut h, 30, 45);
    open(&mut h, 60, 70);
    assert_eq!(expire(&mut h, 10), [], "none lost, three open");
    assert_eq!(expire(&mut h, 50), [(10, 20), (30, 45)]);
    assert_eq!(clear(&mut h), [(60, 70)]);
    assert_eq!(clear(&mut h), []);
    // A full set: the oldest is pushed out by a new hole and by a split.
    let mut h = Holes::default();
    for k in 0..HOLES as u64 {
        open(&mut h, 100 * k, 100 * k + 10);
    }
    assert_eq!(open(&mut h, 5_000, 5_010), [(0, 10)]);
    assert_eq!(fill(&mut h, 5_002, 5_004), (true, vec![(100, 110)]));
    // Every open hole at once: all HOLES handed on.
    let lost = clear(&mut h);
    assert_eq!(lost.len(), HOLES);
    assert_eq!(lost[0], (200, 210));
    assert_eq!(lost[HOLES - 1], (5_004, 5_010));
}
