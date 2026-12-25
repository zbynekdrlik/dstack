// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The [`Driver`]'s test hooks: the reads and watches a test sets to its
//! own fakes, the same on every OS.

use std::net::Ipv4Addr;

use super::Driver;

impl Driver {
    /// The PC watches, set before they are on their own thread.
    fn pc_watch(&mut self) -> &mut super::pc::PcWatch {
        self.pc.pc().expect("set before Driver::watch_apart")
    }

    /// The interface list both watches read (tests: a fake list and
    /// period), each watch started again on it.
    pub(crate) fn set_lister(&mut self, lister: crate::membership::Lister) {
        self.pc_watch().set_lister(lister);
    }

    /// The NIC's sent-bytes counter the traffic watch reads (tests: a fake
    /// one, the same on every OS).
    pub(crate) fn set_nic(&mut self, nic: fn(Ipv4Addr) -> Option<u64>) {
        self.pc_watch().nic = nic;
    }

    /// The leg-load watch's read (dstack #425; tests: a fake one, the same
    /// on every OS).
    pub(crate) fn set_leg_read(
        &mut self,
        read: fn(Ipv4Addr) -> Option<crate::host::leg_load::Reading>,
    ) {
        self.pc_watch().leg_read = read;
    }

    /// The leg filter's check (dstack #609; tests: a fake one, the same on
    /// every OS: a Linux probe's look or a Windows store's).
    pub(crate) fn set_filter_check(
        &mut self,
        check: fn(Ipv4Addr) -> crate::host::leg_filter::Look,
    ) {
        self.pc_watch().filter_check = check;
        // The first look only arms the watch; a test's tick probes at once.
        #[cfg(test)]
        {
            self.pc_watch().filter = crate::host::leg_filter::FilterWatch::armed();
        }
    }

    /// The leg filter's next check due at the next tick, what it told and
    /// held kept (tests: a second check without a minute's wait).
    #[cfg(test)]
    pub(crate) fn rearm_filter(&mut self) {
        self.pc_watch().filter.rearm();
    }

    /// The mDNS-via warning's watch due at the next tick (dstack #612; its
    /// first look only arms it).
    #[cfg(test)]
    pub(crate) fn arm_via(&mut self) {
        self.via = crate::announce::link::ViaWatch::armed();
    }

    /// The recorder's CPU read and the dump's process read (tests: fakes,
    /// the same on every OS).
    pub(crate) fn set_recorder_reads(
        &mut self,
        cpu: fn() -> Option<crate::traffic::recorder::CpuTimes>,
        processes: fn(Ipv4Addr) -> String,
    ) {
        self.pc_watch().cpu = cpu;
        self.pc_watch().processes = processes;
    }

    /// The traffic watch's discovery of our other devices (tests: their own
    /// [`crate::traffic::neighbours::Finder`]); set before
    /// [`Driver::set_status_port`].
    pub(crate) fn set_finder(&mut self, finder: Box<dyn crate::traffic::neighbours::Finder>) {
        self.pc_watch().neighbours = crate::traffic::neighbours::Neighbours::new(finder);
    }
}
