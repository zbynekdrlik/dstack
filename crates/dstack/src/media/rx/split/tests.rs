//! The split's decisions as pure functions (dstack #464): the pump's mode
//! and act per state, the RX thread's step, and the copies' drop against a
//! state that moves between the read and the look.

use super::*;

use std::cell::Cell;
use std::net::Ipv4Addr;

#[test]
fn the_pump_asks_for_a_slot_the_table_holds_and_takes_it_once_given() {
    assert_eq!(decide(THREAD, false, true), (Mode::Away, Act::Ask));
    assert_eq!(decide(THREAD, false, false), (Mode::Away, Act::None));
    // Asked, not given yet: still the RX thread's.
    assert_eq!(decide(ASK, false, true), (Mode::Away, Act::None));
    // The pair left before the lane came: the ask is withdrawn.
    assert_eq!(decide(ASK, false, false), (Mode::Away, Act::Cancel));
    // Given: the pump reads the socket once, then the ring.
    assert_eq!(decide(GIVEN, true, true), (Mode::ToRing, Act::None));
    // Given while the pair left: straight back, nothing read.
    assert_eq!(decide(GIVEN, true, false), (Mode::Away, Act::Back));
    // Given but not taken yet (the take comes at a drain's start).
    assert_eq!(decide(GIVEN, false, true), (Mode::Away, Act::None));
}

#[test]
fn the_pump_reads_a_ring_slot_and_lets_it_leave_through_the_ring_once_more() {
    assert_eq!(decide(RING, true, true), (Mode::Ring, Act::None));
    assert_eq!(decide(RING, true, false), (Mode::FromRing, Act::Leave));
    // Leaving stays leaving until its drain read the window whole, even
    // when the pair comes back meanwhile.
    assert_eq!(decide(LEAVING, true, false), (Mode::FromRing, Act::None));
    assert_eq!(decide(LEAVING, true, true), (Mode::FromRing, Act::None));
    // States the pump never holds a lane in, or a lane it does not hold:
    // never its slot.
    assert_eq!(decide(THREAD, true, true), (Mode::Away, Act::None));
    assert_eq!(decide(RING, false, true), (Mode::Away, Act::None));
    assert_eq!(decide(LEAVING, false, false), (Mode::Away, Act::None));
}

#[test]
fn the_rx_thread_writes_its_slots_gives_the_asked_and_drops_the_ring_s_copies() {
    assert_eq!(step(THREAD, true, false), Step::Write { take: false });
    assert_eq!(step(THREAD, false, false), Step::Write { take: true });
    assert_eq!(step(ASK, true, false), Step::Give { held: true });
    // Given back and asked again before this thread took the lane: the
    // lane is in the mail already.
    assert_eq!(step(ASK, false, false), Step::Give { held: false });
    assert_eq!(step(RING, false, false), Step::Copies);
    assert_eq!(step(GIVEN, false, false), Step::Wait);
    assert_eq!(step(LEAVING, false, false), Step::Wait);
}

/// A socket of `n` datagrams as the drop sees it, and its reads.
struct Socket {
    left: Cell<usize>,
    reads: Cell<usize>,
    calls: Cell<usize>,
}

impl Socket {
    fn of(n: usize) -> Socket {
        Socket {
            left: Cell::new(n),
            reads: Cell::new(0),
            calls: Cell::new(0),
        }
    }

    /// The next datagram: one byte, its number.
    fn recv(&self, buf: &mut [u8]) -> io::Result<Received> {
        self.calls.set(self.calls.get() + 1);
        if self.left.get() == 0 {
            return Err(io::Error::from(ErrorKind::WouldBlock));
        }
        self.left.set(self.left.get() - 1);
        self.reads.set(self.reads.get() + 1);
        buf[0] = self.reads.get() as u8;
        Ok(one())
    }
}

/// A datagram of one byte.
fn one() -> Received {
    Received {
        len: 1,
        from: None,
        at_ns: Some(7),
    }
}

/// One `recv` a datagram and one that finds the socket empty, no other
/// call: a peek maps the caller's memory on Windows, and one such call held
/// the socket from the network card's thread for 2.7 ms (mbc, 22.12.2026).
#[test]
fn copies_are_dropped_until_the_socket_is_empty_and_counted() {
    let stats = RxStats::default();
    let copies = AtomicU64::new(0);
    let mut kept = Kept::new(16);
    let s = Socket::of(3);
    let mut buf = [0u8; 16];
    let read = |buf: &mut [u8]| s.recv(buf);
    let got = drop_copies(&stats, &copies, &mut buf, 8, &mut kept, read, || true);
    assert_eq!(got, (Dropped::Emptied, 3));
    assert_eq!(s.calls.get(), 4);
    assert_eq!(copies.load(Ordering::Relaxed), 3);
    assert_eq!(stats.recv_errors.load(Ordering::Relaxed), 0);
    assert!(!kept.waits());
    // A cap leaves the rest for the next pass.
    let s = Socket::of(5);
    let read = |buf: &mut [u8]| s.recv(buf);
    let got = drop_copies(&stats, &copies, &mut buf, 2, &mut kept, read, || true);
    assert_eq!(got, (Dropped::More, 2));
    assert_eq!(s.left.get(), 3);
    assert!(!kept.waits());
}

#[test]
fn a_datagram_read_after_the_slot_left_the_ring_is_put_back_in_front() {
    // The pump marked the slot leaving between the read and the look: the
    // datagram's frame may be past the head the leaving drain reads, so it
    // is the first one the slot's next reader gets.
    let stats = RxStats::default();
    let copies = AtomicU64::new(0);
    let mut kept = Kept::new(16);
    let s = Socket::of(3);
    let looks = Cell::new(0);
    let mut buf = [0u8; 16];
    let read = |buf: &mut [u8]| s.recv(buf);
    let got = drop_copies(&stats, &copies, &mut buf, 8, &mut kept, read, || {
        looks.set(looks.get() + 1);
        looks.get() < 2
    });
    assert_eq!(got, (Dropped::Left, 1));
    assert_eq!(copies.load(Ordering::Relaxed), 1);
    assert_eq!((s.reads.get(), s.left.get()), (2, 1));
    assert!(kept.waits(), "the second is kept");

    // Still not on the ring: the same one stays in front, the socket is
    // left alone.
    buf[0] = 0;
    let read = |buf: &mut [u8]| s.recv(buf);
    let got = drop_copies(&stats, &copies, &mut buf, 8, &mut kept, read, || false);
    assert_eq!(got, (Dropped::Left, 0));
    assert_eq!(s.left.get(), 1);

    // The slot's reader: the kept one whole, then the socket's.
    buf[0] = 0;
    let first = kept.read(&mut buf, |b| s.recv(b)).unwrap();
    assert_eq!((first.len, first.at_ns, buf[0]), (1, Some(7), 2));
    assert!(!kept.waits());
    kept.read(&mut buf, |b| s.recv(b)).unwrap();
    assert_eq!(buf[0], 3);
    let end = kept.read(&mut buf, |b| s.recv(b)).unwrap_err();
    assert_eq!(end.kind(), ErrorKind::WouldBlock);
    assert_eq!(copies.load(Ordering::Relaxed), 1);
}

#[test]
fn a_kept_datagram_is_dropped_first_once_the_slot_reads_the_ring_again() {
    let stats = RxStats::default();
    let copies = AtomicU64::new(0);
    let mut kept = Kept::new(16);
    let mut buf = [9u8; 16];
    kept.put_back(one(), &buf);
    let s = Socket::of(1);
    let read = |buf: &mut [u8]| s.recv(buf);
    let got = drop_copies(&stats, &copies, &mut buf, 8, &mut kept, read, || true);
    assert_eq!(got, (Dropped::Emptied, 2));
    assert!(!kept.waits());
}

#[test]
fn a_kept_datagram_goes_with_the_group_its_socket_was_joined_to() {
    let group = |last| Some(SocketAddrV4::new(Ipv4Addr::new(239, 255, 77, last), 4321));
    let mut kept = Kept::new(16);
    assert!(!kept.of(group(1)), "none kept, none lost");
    kept.put_back(one(), &[9; 16]);
    // The same group joined again (another socket): the same flow.
    assert!(!kept.of(group(1)));
    assert!(kept.waits());
    assert!(kept.of(group(2)), "another flow's");
    assert!(!kept.waits());
    kept.put_back(one(), &[9; 16]);
    assert!(kept.of(None), "the slot's own socket");
    assert!(!kept.waits() && !kept.of(None));
}

#[test]
fn a_failed_read_is_counted_and_ends_the_drop() {
    let stats = RxStats::default();
    let copies = AtomicU64::new(0);
    let mut kept = Kept::new(16);
    let mut buf = [0u8; 16];
    let read = |_: &mut [u8]| Err(io::Error::from(ErrorKind::ConnectionReset));
    let got = drop_copies(&stats, &copies, &mut buf, 8, &mut kept, read, || true);
    assert_eq!(got, (Dropped::Emptied, 0));
    assert_eq!(stats.recv_errors.load(Ordering::Relaxed), 1);
    assert_eq!(copies.load(Ordering::Relaxed), 0);
}

/// A slot asked for while its datagram is kept: the pump would read only
/// the socket, so the RX thread writes the slot once more before it gives.
#[test]
fn a_slot_with_a_kept_datagram_is_written_before_it_is_given() {
    assert_eq!(step(ASK, true, true), Step::Write { take: false });
    assert_eq!(step(ASK, false, true), Step::Write { take: true });
    assert_eq!(step(ASK, true, false), Step::Give { held: true });
    assert_eq!(step(RING, false, true), Step::Copies);
    assert_eq!(step(LEAVING, false, true), Step::Wait);
    assert_eq!(step(GIVEN, false, true), Step::Wait);
}

#[test]
fn the_states_move_only_from_the_state_each_side_expects() {
    let sp = Split::new(1);
    assert!(sp.claim_thread());
    assert!(!sp.claim_thread(), "one RX thread");
    assert_eq!(sp.state(0), THREAD);
    sp.cancel(0);
    assert_eq!(sp.state(0), THREAD, "no ask to withdraw");
    sp.ask(0);
    assert_eq!(sp.state(0), ASK);
    sp.set(0, GIVEN);
    // The RX thread gave meanwhile: the withdrawal leaves the lane given.
    sp.cancel(0);
    assert_eq!(sp.state(0), GIVEN);
    sp.ask(0);
    assert_eq!(sp.state(0), GIVEN, "asked only while the thread writes");
    sp.set(0, RING);
    sp.leave(0);
    assert_eq!(sp.state(0), LEAVING);
    // A slot past the table: nothing, never a panic.
    sp.set(MAX_FLOWS, RING);
    assert_eq!(sp.state(MAX_FLOWS), THREAD);
}

#[test]
fn the_mail_swaps_lanes_without_losing_one() {
    let sp = Split::new(2);
    let mut lane = Lane::new(2);
    lane.end = Some(42);
    sp.swap(3, &mut lane);
    assert_eq!(lane.end, None, "the mail's empty lane came out");
    let mut other = Lane::new(2);
    sp.swap(3, &mut other);
    assert_eq!(other.end, Some(42), "the lane put in comes out whole");
}

#[test]
fn the_copies_are_visited_once_a_step_and_a_late_visit_takes_more() {
    const MS: u64 = 1_000_000;
    let one = super::super::DRAIN;
    let mut v = Visits::default();
    assert_eq!(v.next(), 0, "the first visit is due at once");
    assert_eq!(v.due(5 * MS), Some(one));
    assert_eq!(v.next(), 6 * MS);
    assert_eq!(v.due(6 * MS - 1), None);
    assert_eq!(v.next(), 6 * MS, "no visit moves nothing");
    assert_eq!(v.due(6 * MS), Some(one));
    assert_eq!(v.due(9 * MS - 1), Some(2 * one), "whole steps only");
    assert_eq!(v.due(25 * MS), Some(16 * one));
    assert_eq!(v.due(90 * MS), Some(16 * one), "at most");
    // A clock gone back is no visit, never a panic.
    assert_eq!(v.due(80 * MS), None);
}
