//! The split's decisions as pure functions (dstack #464): the pump's mode
//! and act per state, the RX thread's step, and the copies' drop against a
//! state that moves between the peek and the read.

use super::*;

use std::cell::Cell;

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
    assert_eq!(step(THREAD, true), Step::Write { take: false });
    assert_eq!(step(THREAD, false), Step::Write { take: true });
    assert_eq!(step(ASK, true), Step::Give { held: true });
    // Given back and asked again before this thread took the lane: the
    // lane is in the mail already.
    assert_eq!(step(ASK, false), Step::Give { held: false });
    assert_eq!(step(RING, false), Step::Copies);
    assert_eq!(step(GIVEN, false), Step::Wait);
    assert_eq!(step(LEAVING, false), Step::Wait);
}

/// A socket of `n` datagrams as the drop sees it: the peeks and reads.
struct Socket {
    left: Cell<usize>,
    reads: Cell<usize>,
}

impl Socket {
    fn of(n: usize) -> Socket {
        Socket {
            left: Cell::new(n),
            reads: Cell::new(0),
        }
    }

    fn peek(&self) -> io::Result<()> {
        if self.left.get() == 0 {
            return Err(io::Error::from(ErrorKind::WouldBlock));
        }
        Ok(())
    }

    fn recv(&self) -> io::Result<()> {
        self.peek()?;
        self.left.set(self.left.get() - 1);
        self.reads.set(self.reads.get() + 1);
        Ok(())
    }
}

#[test]
fn copies_are_dropped_until_the_socket_is_empty_and_counted() {
    let stats = RxStats::default();
    let copies = AtomicU64::new(0);
    let s = Socket::of(3);
    let mut buf = [0u8; 16];
    let got = drop_copies(
        &stats,
        &copies,
        &mut buf,
        8,
        |_| s.peek(),
        |_| s.recv(),
        || true,
    );
    assert_eq!(got, (Dropped::Emptied, 3));
    assert_eq!(copies.load(Ordering::Relaxed), 3);
    assert_eq!(stats.recv_errors.load(Ordering::Relaxed), 0);
    // A cap leaves the rest for the next pass.
    let s = Socket::of(5);
    let got = drop_copies(
        &stats,
        &copies,
        &mut buf,
        2,
        |_| s.peek(),
        |_| s.recv(),
        || true,
    );
    assert_eq!(got, (Dropped::More, 2));
    assert_eq!(s.left.get(), 3);
}

#[test]
fn a_datagram_peeked_after_the_slot_left_the_ring_is_never_dropped() {
    // The pump marked the slot leaving between the peek and the read: the
    // datagram's frame may be past the head the leaving drain reads, so it
    // stays for the RX thread's own read once the lane is back.
    let stats = RxStats::default();
    let copies = AtomicU64::new(0);
    let s = Socket::of(3);
    let looks = Cell::new(0);
    let mut buf = [0u8; 16];
    let got = drop_copies(
        &stats,
        &copies,
        &mut buf,
        8,
        |_| s.peek(),
        |_| s.recv(),
        || {
            looks.set(looks.get() + 1);
            looks.get() < 2
        },
    );
    assert_eq!(got, (Dropped::Left, 1));
    assert_eq!(copies.load(Ordering::Relaxed), 1);
    assert_eq!((s.reads.get(), s.left.get()), (1, 2), "the second stays");
}

#[test]
fn a_failed_read_is_counted_and_ends_the_drop() {
    let stats = RxStats::default();
    let copies = AtomicU64::new(0);
    let mut buf = [0u8; 16];
    let got = drop_copies(
        &stats,
        &copies,
        &mut buf,
        8,
        |_| Err(io::Error::from(ErrorKind::ConnectionReset)),
        |_| Ok(()),
        || true,
    );
    assert_eq!(got, (Dropped::Emptied, 0));
    assert_eq!(stats.recv_errors.load(Ordering::Relaxed), 1);
    let got = drop_copies(
        &stats,
        &copies,
        &mut buf,
        8,
        |_| Ok(()),
        |_| Err(io::Error::from(ErrorKind::ConnectionReset)),
        || true,
    );
    assert_eq!(got, (Dropped::Emptied, 0));
    assert_eq!(stats.recv_errors.load(Ordering::Relaxed), 2);
    assert_eq!(copies.load(Ordering::Relaxed), 0);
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

#[test]
fn a_peek_past_the_poll_leaves_the_datagram_and_names_an_empty_socket() {
    use super::super::socket::{handle_of, peek_handle, recv_handle};
    let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    s.set_nonblocking(true).unwrap();
    let mut buf = [0u8; 16];
    let h = handle_of(&s);
    let empty = peek_handle(h, &mut buf).unwrap_err();
    assert_eq!(empty.kind(), ErrorKind::WouldBlock);
    s.send_to(b"copy", s.local_addr().unwrap()).unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while peek_handle(h, &mut buf).is_err() {
        assert!(std::time::Instant::now() < end, "no datagram");
        std::thread::yield_now();
    }
    peek_handle(h, &mut buf).unwrap();
    assert_eq!(recv_handle(h, &mut buf).unwrap().len, 4);
    assert_eq!(&buf[..4], b"copy");
    assert!(peek_handle(h, &mut buf).is_err(), "read once");
    let none = peek_handle(0, &mut buf).unwrap_err();
    assert_eq!(none.kind(), ErrorKind::InvalidInput);
}
