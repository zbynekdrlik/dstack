#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Tests of the NIC standard's Linux entries matched by a kernel driver
(dstack #465, standard version 14): the rig's 10G NICs, `atlantic` and
`ixgbe`, in the file, the Python validator, the checker and the setter:
`python3 -m unittest tools/linux/tests/nic_standard_driver_test.py`.

The `ethtool -g` texts carry camera-box's read of 8.12.2026 08:3x CET
(camera-box#1543, #465): atlantic (strih-snv enp7s0, AQC113, fw 1.5.45) RX
2048 of a maximum 8184, ixgbe (strih-pp enp5s0f0/f1, fw 0x000161c1) RX 512
of 8192, in ethtool 6.7's layout (as read on dev1). The atlantic's TX 4096
is that read (camera-box#1543 issuecomment-7509714349); the ixgbe's TX 512
(the driver's default) and both TX maxima are stand-ins, never read; no
entry judges TX. The PCI ids were not read either: the entries match the
driver, whatever the id."""

import contextlib
import copy
import importlib.util
import io
import os
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.normpath(os.path.join(HERE, "..", "..", ".."))
STANDARD = os.path.join(ROOT, "docs", "nic-standard.json")

_spec = importlib.util.spec_from_file_location("nic_standard_apply_tests", os.path.join(HERE, "nic_standard_apply_test.py"))
_apply_tests = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_apply_tests)
# One checker module for both sides: the setter calls it through `nsa.nsc`.
nsa = _apply_tests.nsa
nsc = nsa.nsc
FakeEthtool = _apply_tests.FakeEthtool

ATLANTIC_G = """Ring parameters for enp7s0:
Pre-set maximums:
RX:\t\t\t8184
RX Mini:\t\tn/a
RX Jumbo:\t\tn/a
TX:\t\t\t8184
TX push buff len:\tn/a
Current hardware settings:
RX:\t\t\t2048
RX Mini:\t\tn/a
RX Jumbo:\t\tn/a
TX:\t\t\t4096
RX Buf Len:\t\tn/a
CQE Size:\t\tn/a
TX Push:\t\toff
RX Push:\t\toff
TX push buff len:\tn/a
TCP data split:\t\tn/a
"""
IXGBE_G = """Ring parameters for enp5s0f1:
Pre-set maximums:
RX:\t\t\t8192
RX Mini:\t\tn/a
RX Jumbo:\t\tn/a
TX:\t\t\t8192
TX push buff len:\tn/a
Current hardware settings:
RX:\t\t\t512
RX Mini:\t\tn/a
RX Jumbo:\t\tn/a
TX:\t\t\t512
RX Buf Len:\t\tn/a
CQE Size:\t\tn/a
TX Push:\t\toff
RX Push:\t\toff
TX push buff len:\tn/a
TCP data split:\t\tn/a
"""
ATLANTIC_I = "driver: atlantic\nversion: 7.0.0-38-generic\nfirmware-version: 1.5.45\nbus-info: 0000:07:00.0\n"
IXGBE_I = _apply_tests.IXGBE_I
PLAN_WORDS = ("InDroppedDma", "rx_missed_errors", "JXS")


def load():
    return nsc.load_standard(STANDARD)


def entry(std, eid):
    return next(e for e in std["adapters"] if e["id"] == eid)


class TheEntries(unittest.TestCase):
    def test_the_file_has_both_10g_entries_with_the_drivers_maximum(self):
        std = load()
        self.assertGreaterEqual(std["version"], 14)
        for eid, driver, maximum, read in (("atlantic-linux", "atlantic", "8184", "2048"), ("ixgbe-linux", "ixgbe", "8192", "512")):
            e = entry(std, eid)
            self.assertEqual(e["os"], "linux")
            self.assertEqual(e["match"], {"driver": [driver]})
            self.assertEqual(e["driver"]["modules"], [driver])
            self.assertEqual([v["key"] for v in e["values"]], ["ring:rx"])
            ring = e["values"][0]
            self.assertEqual(ring["expected"], maximum)
            self.assertEqual(ring["status"], "open")
            for word in PLAN_WORDS:
                self.assertIn(word, ring["plan"])
            self.assertIn("issuecomment-7508898179", ring["evidence"])
            self.assertIn(f"RX {read} of {maximum}", ring["evidence"])

    def test_an_entry_is_found_by_its_driver_after_the_ids(self):
        std = load()
        self.assertEqual(nsc.find_entry(std, "linux", "pci", "1d6a:04c0", "atlantic")["id"], "atlantic-linux")
        self.assertEqual(nsc.find_entry(std, "linux", "pci", "8086:10fb", "ixgbe")["id"], "ixgbe-linux")
        self.assertIsNone(nsc.find_entry(std, "linux", "pci", "8086:10fb"))
        self.assertIsNone(nsc.find_entry(std, "linux", "pci", "8086:1533", "igb"))
        self.assertIsNone(nsc.find_entry(std, "windows", "pci", "8086:10fb", "ixgbe"))
        # An id match wins over another entry's driver match.
        moved = copy.deepcopy(std)
        entry(moved, "ixgbe-linux")["match"] = {"driver": ["r8169"]}
        self.assertEqual(nsc.find_entry(moved, "linux", "pci", "10ec:8168", "r8169")["id"], "rtl8168-linux")
        self.assertEqual(nsc.find_entry(moved, "linux", "pci", "10ec:9999", "r8169")["id"], "ixgbe-linux")

    def test_only_a_linux_entry_matches_by_driver(self):
        good = load()

        def validated(change):
            std = copy.deepcopy(good)
            change(std)
            return nsc.validate(std)

        validated(lambda s: entry(s, "rtl8168-linux")["match"].update(driver=["r8169"]))
        for change in (
            lambda s: entry(s, "rtl8156b-windows")["match"].update(driver=["rtucx22x64"]),
            lambda s: entry(s, "atlantic-linux")["match"].update(driver=[]),
            lambda s: entry(s, "atlantic-linux")["match"].update(driver="atlantic"),
            lambda s: entry(s, "atlantic-linux")["match"].update(drivers=["atlantic"]),
        ):
            with self.assertRaises(nsc.StandardError):
                validated(change)

    def test_the_ring_reads_the_current_rx_not_the_maximum(self):
        self.assertEqual(nsc.parse_ring(ATLANTIC_G), {"ring:rx": "2048", "ring:tx": "4096"})
        self.assertEqual(nsc.parse_ring(IXGBE_G), {"ring:rx": "512", "ring:tx": "512"})

    def test_the_8_12_reads_fail_their_open_ring(self):
        std = load()
        for eid, info, ring, line in (
            ("atlantic-linux", ATLANTIC_I, ATLANTIC_G, ("ring:rx", "8184", "2048")),
            ("ixgbe-linux", IXGBE_I, IXGBE_G, ("ring:rx", "8192", "512")),
        ):
            facts = {**nsc.parse_driver_info(info), **nsc.parse_ring(ring)}
            rows = {r[1]: r for r in nsc.check(entry(std, eid), facts, "normal")}
            self.assertEqual(rows["driver"][0], "PASS")
            self.assertEqual(rows["ring:rx"][:4], ("FAIL", *line))
            self.assertTrue(rows["ring:rx"][4].startswith("open: "), rows["ring:rx"])


class Rig(unittest.TestCase):
    """A rig PC's 10G NICs on a temporary sysfs tree: enp5s0f0/f1 (ixgbe,
    as strih-pp), enp7s0 (atlantic, as strih-snv) and enp3s0 (an igb I210,
    which no entry covers), all up; ethtool is the setter tests' fake, its
    rings at the 8.12 read."""

    NICS = (
        ("enp5s0f0", "0000:05:00.0", "8086", "10fb", "ixgbe"),
        ("enp5s0f1", "0000:05:00.1", "8086", "10fb", "ixgbe"),
        ("enp7s0", "0000:07:00.0", "1d6a", "04c0", "atlantic"),
        ("enp3s0", "0000:03:00.0", "8086", "1533", "igb"),
    )

    def setUp(self):
        self.root = tempfile.TemporaryDirectory()
        root = self.root.name
        self.net = os.path.join(root, "net")
        for iface, slot, vendor, device, driver in self.NICS:
            dev = os.path.join(root, "devices", "pci", slot)
            os.makedirs(os.path.join(dev, "power"))
            self._write(os.path.join(dev, "vendor"), "0x" + vendor)
            self._write(os.path.join(dev, "device"), "0x" + device)
            self._write(os.path.join(dev, "class"), "0x020000")
            self._write(os.path.join(dev, "power", "control"), "on")
            os.makedirs(os.path.join(root, "drivers", driver), exist_ok=True)
            os.symlink(os.path.join(root, "drivers", driver), os.path.join(dev, "driver"))
            os.makedirs(os.path.join(self.net, iface))
            os.symlink(dev, os.path.join(self.net, iface, "device"))
            self._write(os.path.join(self.net, iface, "operstate"), "up")
        self.quirks = os.path.join(root, "quirks")
        self.fake = FakeEthtool()
        for iface in ("enp5s0f0", "enp5s0f1"):
            self.fake.info[iface] = IXGBE_I
            self.fake.ring[iface] = ("512", "512")
        self.fake.info["enp7s0"] = ATLANTIC_I
        self.fake.ring["enp7s0"] = ("2048", "4096")
        self.fake.info["enp3s0"] = "driver: igb\nversion: 7.0.0\nfirmware-version: 3.16, 0x800004d6\n"
        self.fake.ring["enp3s0"] = ("256", "256")
        self._run, self._execute = nsc.run, nsa.execute
        nsc.run = self.fake.read
        nsa.execute = self.fake.execute

    def tearDown(self):
        nsc.run, nsa.execute = self._run, self._execute
        self.root.cleanup()

    @staticmethod
    def _write(path, text):
        with open(path, "w") as f:
            f.write(text + "\n")

    def _main(self, tool, argv):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = tool.main(["--standard", STANDARD, *argv], sysfs=self.net, quirks_path=self.quirks)
        return rc, out.getvalue().splitlines()

    def check(self, *argv):
        return self._main(nsc, argv)

    def apply(self, *argv):
        return self._main(nsa, argv)

    # ------------------------------------------------------------ checker

    def test_each_10g_nic_is_judged_by_its_driver_entry(self):
        rc, lines = self.check()
        self.assertEqual(rc, 1)
        self.assertIn("--    enp7s0  Aquantia AQC113 (atlantic-linux)", lines)
        self.assertIn("--    enp5s0f1  Intel 10GbE (ixgbe-linux)", lines)
        self.assertIn("PASS  enp5s0f0  driver  expected=ixgbe  actual=ixgbe", lines)
        self.assertIn("PASS  enp7s0  driver  expected=atlantic  actual=atlantic", lines)
        for iface, want, got in (("enp5s0f0", "8192", "512"), ("enp5s0f1", "8192", "512"), ("enp7s0", "8184", "2048")):
            prefix = f"FAIL  {iface}  ring:rx  expected={want}  actual={got}  (open: "
            self.assertTrue(any(x.startswith(prefix) for x in lines), (prefix, lines))
        # The igb has no entry: the every-NIC rules only, no FAIL for it.
        self.assertFalse([x for x in lines if "enp3s0" in x and "eee:status" not in x and "pause:" not in x], lines)
        self.assertEqual(lines[-1], "3 Realtek or driver-matched NIC(s) checked, 3 FAIL")

    def test_at_the_drivers_maximum_every_row_passes(self):
        for iface in ("enp5s0f0", "enp5s0f1"):
            self.fake.ring[iface] = ("8192", "512")
        self.fake.ring["enp7s0"] = ("8184", "4096")
        rc, lines = self.check()
        self.assertEqual(rc, 0, lines)
        self.assertIn("PASS  enp7s0  ring:rx  expected=8184  actual=8184", lines)
        self.assertIn("PASS  enp5s0f1  ring:rx  expected=8192  actual=8192", lines)
        self.assertEqual(lines[-1], "3 Realtek or driver-matched NIC(s) checked, 0 FAIL")

    def test_a_named_driver_matched_nic_is_checked_a_named_igb_fails(self):
        rc, lines = self.check("enp7s0", "enp3s0")
        self.assertEqual(rc, 1)
        self.assertIn("--    enp7s0  Aquantia AQC113 (atlantic-linux)", lines)
        self.assertIn("FAIL  enp3s0: no such Realtek NIC", lines)
        self.assertFalse(any(x.startswith("--    enp5s0f0") for x in lines))
        self.assertEqual(lines[-1], "1 Realtek or driver-matched NIC(s) checked, 2 FAIL")

    def test_a_down_one_is_skipped_unless_all(self):
        self._write(os.path.join(self.net, "enp5s0f1", "operstate"), "down")
        rc, lines = self.check()
        self.assertIn("SKIP  enp5s0f1  pci 8086:10fb is down", lines)
        rc, lines = self.check("--all")
        self.assertIn("--    enp5s0f1  Intel 10GbE (ixgbe-linux)", lines)

    def test_the_every_nic_rule_still_judges_their_pause(self):
        self.fake.pause["enp5s0f0"] = ("off", "on", "on")
        rc, lines = self.check()
        self.assertEqual(rc, 1)
        self.assertTrue(any(x.startswith("FAIL  enp5s0f0  pause:rx  expected=off|not supported  actual=on  (driver ixgbe; ") for x in lines), lines)

    # ------------------------------------------------------------- setter

    def test_dry_run_plans_one_ring_set_a_nic_and_changes_nothing(self):
        rc, lines = self.apply("--dry-run")
        self.assertEqual(rc, 0, lines)
        self.assertEqual(self.fake.calls, [])
        self.assertIn("PLAN  enp7s0  ring:rx  rx 2048 -> rx 8184  (ethtool -G enp7s0 rx 8184)", lines)
        self.assertIn("PLAN  enp5s0f1  ring:rx  rx 512 -> rx 8192  (ethtool -G enp5s0f1 rx 8192)", lines)
        self.assertIn(f"WARN  enp7s0  ring:rx: {nsa.LINK_RESET_NOTE}", lines)
        self.assertFalse(any("enp3s0  ring" in x for x in lines), lines)
        self.assertEqual(lines[-1], "3 change(s) planned, 0 FAIL")

    def test_a_run_sets_the_rx_ring_only_and_reads_it_back(self):
        rc, lines = self.apply()
        self.assertEqual(rc, 0, lines)
        self.assertEqual(
            sorted(self.fake.calls),
            [
                ("ethtool", "-G", "enp5s0f0", "rx", "8192"),
                ("ethtool", "-G", "enp5s0f1", "rx", "8192"),
                ("ethtool", "-G", "enp7s0", "rx", "8184"),
            ],
        )
        self.assertIn("DONE  enp7s0  ring:rx  before=rx 2048  after=rx 8184  expected=rx 8184", lines)
        # TX is no entry's value: left as it was.
        self.assertEqual(self.fake.ring["enp7s0"], ("8184", "4096"))
        self.assertEqual(lines[-1], "3 change(s) made, 0 not read back, 0 FAIL")
        rc, lines = self.apply()
        self.assertEqual(rc, 0, lines)
        self.assertEqual(lines[-1], "0 change(s) made, 0 not read back, 0 FAIL")

    def test_a_ring_the_driver_keeps_is_a_mismatch(self):
        self.fake.stuck.add("enp7s0")
        rc, lines = self.apply("enp7s0")
        self.assertEqual(rc, 1)
        self.assertIn("FAIL  enp7s0  ring:rx  before=rx 2048  after=rx 2048  expected=rx 8184", lines)


if __name__ == "__main__":
    unittest.main()
