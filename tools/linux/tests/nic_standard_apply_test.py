#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Tests of the Linux NIC setter (dstack #465, standard version 11):
`python3 -m unittest tools/linux/tests/nic_standard_apply_test.py`.

A fake ethtool keeps each NIC's state, answers the reads in the real
outputs' shape (the checker tests' texts) and changes the state on a set;
the sysfs tree is a temporary one, as in the checker's tests."""

import contextlib
import importlib.util
import io
import json
import os
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.normpath(os.path.join(HERE, "..", "..", ".."))
STANDARD = os.path.join(ROOT, "docs", "nic-standard.json")

_spec = importlib.util.spec_from_file_location("nic_standard_apply", os.path.join(HERE, "..", "nic-standard-apply.py"))
nsa = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(nsa)
nsc = nsa.nsc

_tspec = importlib.util.spec_from_file_location("nic_standard_check_test", os.path.join(HERE, "nic_standard_check_test.py"))
texts = importlib.util.module_from_spec(_tspec)
_tspec.loader.exec_module(texts)


class FakeEthtool:
    """Per-NIC state; reads render it, sets change it. A NIC in `stuck`
    accepts a set and keeps its old state; one in `refuse` fails it."""

    def __init__(self):
        self.eee = {}
        self.pause = {}
        self.ring = {}
        self.coalesce = {}
        self.features = {}
        self.unsupported_pause = set()
        self.stuck = set()
        self.refuse = set()
        self.calls = []

    def read(self, args, with_stderr=False):
        opt, iface = (args[1], args[2]) if len(args) > 2 else ("", args[1])
        if opt == "--show-eee":
            if self.eee.get(iface, "disabled") is None:
                return "netlink error: No such device\n" if with_stderr else ""
            return f"EEE settings for {iface}:\n\tEEE status: {self.eee.get(iface, 'disabled')}\n"
        if opt == "-a":
            if iface in self.unsupported_pause:
                return "netlink error: Operation not supported\n" if with_stderr else ""
            p = self.pause.get(iface, ("on", "off", "off"))
            return f"Pause parameters for {iface}:\nAutonegotiate:\t{p[0]}\nRX:\t\t{p[1]}\nTX:\t\t{p[2]}\n"
        if opt == "-g":
            rx, tx = self.ring.get(iface, ("4096", "n/a"))
            return f"Ring parameters for {iface}:\nCurrent hardware settings:\nRX:\t\t\t{rx}\nTX:\t\t\t{tx}\n"
        if opt == "-c":
            return f"Coalesce parameters for {iface}:\nrx-usecs:\t{self.coalesce.get(iface, '15')}\ntx-usecs:\t0\n"
        if opt == "-k":
            return texts.STREAM_K.replace("generic-receive-offload: on", f"generic-receive-offload: {self.features.get(iface, 'on')}")
        if opt == "-i":
            return texts.STREAM_I
        return texts.STREAM_LINK

    def execute(self, args):
        self.calls.append(tuple(args))
        iface = args[2]
        if iface in self.refuse:
            raise nsa.ApplyError(f"{' '.join(args)} exited 1: Operation not permitted")
        if iface in self.stuck:
            return
        if args[1] == "--set-eee":
            self.eee[iface] = "disabled"
        elif args[1] == "-A":
            self.pause[iface] = ("off", "off", "off")
        elif args[1] == "-G":
            rx, tx = self.ring.get(iface, ("4096", "n/a"))
            self.ring[iface] = (args[4], tx) if args[3] == "rx" else (rx, args[4])
        elif args[1] == "-C":
            self.coalesce[iface] = args[4]


class Apply(unittest.TestCase):
    """rig0: a USB RTL8156B (r8152, entry rtl8156b-linux), up; enp7s0: an
    Intel NIC (ixgbe, no entry), up; enp2s0: a PCI RTL8168, down."""

    def setUp(self):
        self.root = tempfile.TemporaryDirectory()
        root = self.root.name
        self.net = os.path.join(root, "net")
        usbdev = os.path.join(root, "devices", "usb4", "4-4")
        os.makedirs(os.path.join(usbdev, "4-4:1.0"))
        os.makedirs(os.path.join(usbdev, "power"))
        self._write(os.path.join(usbdev, "idVendor"), "0bda")
        self._write(os.path.join(usbdev, "idProduct"), "8156")
        self.usb_power = os.path.join(usbdev, "power", "control")
        self._write(self.usb_power, "on")
        pcidev = os.path.join(root, "devices", "pci", "0000:02:00.0")
        os.makedirs(os.path.join(pcidev, "power"))
        self._write(os.path.join(pcidev, "vendor"), "0x10ec")
        self._write(os.path.join(pcidev, "device"), "0x8168")
        self._write(os.path.join(pcidev, "class"), "0x020000")
        self.pci_power = os.path.join(pcidev, "power", "control")
        self._write(self.pci_power, "auto")
        intel = os.path.join(root, "devices", "pci", "0000:07:00.0")
        os.makedirs(intel)
        self._write(os.path.join(intel, "vendor"), "0x8086")
        self._write(os.path.join(intel, "device"), "0x10fb")
        for target, driver in ((os.path.join(usbdev, "4-4:1.0"), "r8152"), (pcidev, "r8169"), (intel, "ixgbe")):
            os.makedirs(os.path.join(root, "drivers", driver), exist_ok=True)
            os.symlink(os.path.join(root, "drivers", driver), os.path.join(target, "driver"))
        for iface, target, state in (
            ("rig0", os.path.join(usbdev, "4-4:1.0"), "up"),
            ("enp2s0", pcidev, "down"),
            ("enp7s0", intel, "up"),
        ):
            os.makedirs(os.path.join(self.net, iface))
            os.symlink(target, os.path.join(self.net, iface, "device"))
            self._write(os.path.join(self.net, iface, "operstate"), state)
        self.quirks = os.path.join(root, "quirks")
        self._write(self.quirks, "0bda:8156:k")
        self.fake = FakeEthtool()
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

    @staticmethod
    def _readf(path):
        with open(path) as f:
            return f.read().strip()

    def main(self, *argv, standard=STANDARD):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = nsa.main(["--standard", standard, *argv], sysfs=self.net, quirks_path=self.quirks)
        return rc, out.getvalue().splitlines()

    def std_with(self, change):
        std = nsc.load_standard(STANDARD)
        change(std)
        path = os.path.join(self.root.name, "std.json")
        with open(path, "w") as f:
            json.dump(std, f)
        return path

    def off_standard(self):
        """rig0 off the standard on every settable value; enp7s0's EEE on
        and pause forced on."""
        self.fake.ring["rig0"] = ("1024", "n/a")
        self._write(self.usb_power, "auto")
        self._write(self.quirks, "")
        self.fake.eee["enp7s0"] = "enabled - active"
        self.fake.pause["enp7s0"] = ("off", "on", "on")

    def test_the_setter_uses_the_checkers_walk_and_reads(self):
        with open(os.path.join(HERE, "..", "nic-standard-apply.py")) as f:
            source = f.read()
        for name in ("def wired_nics", "def realtek_plan", "def read_facts", "def parse_pause", "def load_standard", "def judge_every_nic_linux"):
            self.assertNotIn(name, source, name)

    def test_a_pc_at_the_standard_changes_nothing(self):
        rc, lines = self.main()
        self.assertEqual(rc, 0, lines)
        self.assertEqual(self.fake.calls, [])
        self.assertEqual(lines[-1], "0 change(s) made, 0 not read back, 0 FAIL")
        self.assertIn("SKIP  enp2s0  pci 10ec:8168 is down", lines)

    def test_dry_run_prints_the_plan_and_the_link_warning_and_changes_nothing(self):
        self.off_standard()
        rc, lines = self.main("--dry-run")
        self.assertEqual(rc, 0, lines)
        self.assertEqual(self.fake.calls, [])
        self.assertEqual(self._readf(self.usb_power), "auto")
        self.assertEqual(self._readf(self.quirks), "")
        self.assertIn("PLAN  enp7s0  eee:status  enabled - active -> disabled  (ethtool --set-eee enp7s0 eee off)", lines)
        self.assertIn(
            "PLAN  enp7s0  pause  autonegotiate off rx on tx on -> autonegotiate off rx off tx off  "
            "(ethtool -A enp7s0 autoneg off rx off tx off)",
            lines,
        )
        self.assertIn("PLAN  rig0  ring:rx  1024 -> 4096  (ethtool -G rig0 rx 4096)", lines)
        self.assertTrue(any(x.startswith("PLAN  rig0  usb:power/control  auto -> on  (write on to ") for x in lines), lines)
        self.assertTrue(any(x.startswith("PLAN  rig0  usbcore:no_lpm  off -> on  ") for x in lines), lines)
        warned = [x.split(":")[0] for x in lines if x.startswith("WARN")]
        self.assertEqual(warned, ["WARN  enp7s0  eee", "WARN  enp7s0  pause", "WARN  rig0  ring"])
        self.assertTrue(all("may renegotiate or reset the link" in x for x in lines if x.startswith("WARN")))
        self.assertEqual(lines[-1], "5 change(s) planned, 0 FAIL")

    def test_a_run_sets_only_what_differs_and_reads_it_back(self):
        self.off_standard()
        rc, lines = self.main()
        self.assertEqual(rc, 0, lines)
        self.assertEqual(
            self.fake.calls,
            [
                ("ethtool", "--set-eee", "enp7s0", "eee", "off"),
                ("ethtool", "-A", "enp7s0", "autoneg", "off", "rx", "off", "tx", "off"),
                ("ethtool", "-G", "rig0", "rx", "4096"),
            ],
        )
        self.assertEqual(self._readf(self.usb_power), "on")
        self.assertEqual(self._readf(self.quirks), "0bda:8156:k")
        self.assertIn("DONE  enp7s0  eee:status  before=enabled - active  after=disabled  expected=disabled", lines)
        self.assertIn(
            "DONE  enp7s0  pause  before=autonegotiate off rx on tx on  after=autonegotiate off rx off tx off  "
            "expected=autonegotiate off rx off tx off",
            lines,
        )
        self.assertIn("DONE  rig0  ring:rx  before=1024  after=4096  expected=4096", lines)
        self.assertIn("DONE  rig0  usb:power/control  before=auto  after=on  expected=on", lines)
        self.assertIn("DONE  rig0  usbcore:no_lpm  before=off  after=on  expected=on", lines)
        self.assertEqual(lines[-1], "5 change(s) made, 0 not read back, 0 FAIL")
        # The PC now passes the checker, and a second run changes nothing.
        self.fake.calls.clear()
        rc, lines = self.main()
        self.assertEqual((rc, self.fake.calls), (0, []), lines)

    def test_a_down_nic_is_set_with_all(self):
        # enp2s0's RTL8168 at its entry but for its runtime PM.
        self.fake.ring["enp2s0"] = ("256", "256")
        self.fake.coalesce["enp2s0"] = "0"
        rc, lines = self.main("--all")
        self.assertEqual(rc, 0, lines)
        self.assertEqual(self._readf(self.pci_power), "on")
        self.assertIn("DONE  enp2s0  pci:power/control  before=auto  after=on  expected=on", lines)

    def test_no_dante_keeps_an_autonegotiated_pause(self):
        self.fake.pause["enp7s0"] = ("on", "on", "on")
        rc, lines = self.main("--no-dante", "enp7s0")
        self.assertEqual(rc, 0, lines)
        self.assertEqual(self.fake.calls, [])
        self.assertIn(
            "INFO  enp7s0  pause  kept: autonegotiate on rx on tx on (no Dante leg: negotiated with the link partner)", lines
        )
        # Without --no-dante it carries a Dante leg: pause goes off.
        rc, lines = self.main()
        self.assertEqual(rc, 0, lines)
        self.assertEqual(self.fake.calls, [("ethtool", "-A", "enp7s0", "autoneg", "off", "rx", "off", "tx", "off")])

    def test_no_dante_turns_a_forced_pause_off(self):
        self.fake.pause["enp7s0"] = ("off", "on", "off")
        rc, lines = self.main("--no-dante", "enp7s0")
        self.assertEqual(rc, 0, lines)
        self.assertEqual(self.fake.calls, [("ethtool", "-A", "enp7s0", "autoneg", "off", "rx", "off", "tx", "off")])

    def test_no_dante_covers_a_realtek_nic_with_its_entrys_pause(self):
        self.fake.pause["rig0"] = ("on", "on", "on")
        rc, lines = self.main("--no-dante", "rig0")
        self.assertEqual((rc, self.fake.calls), (0, []), lines)
        rc, lines = self.main("--no-dante", "rgi0")
        self.assertIn("INFO  --no-dante rgi0: no such wired NIC", lines)

    def test_no_pause_settings_is_left_alone(self):
        self.fake.unsupported_pause.add("enp7s0")
        rc, lines = self.main()
        self.assertEqual((rc, self.fake.calls), (0, []), lines)

    def test_a_read_back_that_differs_exits_1(self):
        self.off_standard()
        self.fake.stuck.add("rig0")
        rc, lines = self.main()
        self.assertEqual(rc, 1)
        self.assertIn("FAIL  rig0  ring:rx  before=1024  after=1024  expected=4096", lines)
        self.assertEqual(lines[-1], "5 change(s) made, 1 not read back, 0 FAIL")

    def test_a_failed_command_stops_the_run(self):
        self.off_standard()
        self.fake.refuse.add("enp7s0")
        rc, lines = self.main()
        self.assertEqual(rc, 1)
        self.assertEqual(self.fake.calls, [("ethtool", "--set-eee", "enp7s0", "eee", "off")])
        self.assertIn(
            "FAIL  enp7s0  eee:status: ethtool --set-eee enp7s0 eee off exited 1: Operation not permitted; "
            "stopped, 4 change(s) left undone",
            lines,
        )
        self.assertEqual(self._readf(self.usb_power), "auto")

    def test_an_unreadable_quirks_node_is_not_set(self):
        os.remove(self.quirks)
        os.makedirs(self.quirks)
        rc, lines = self.main()
        self.assertEqual(rc, 1)
        self.assertIn("FAIL  rig0  usbcore:no_lpm  unreadable: not set", lines)

    def test_a_sysfs_write_that_fails_raises(self):
        # Through a regular file: no such directory, for root too.
        with self.assertRaises(nsa.ApplyError) as e:
            nsa.write_file(os.path.join(self.quirks, "control"), "on")
        self.assertIn("cannot write on to ", str(e.exception))

    def test_a_sysfs_write_that_fails_stops_the_run(self):
        self.off_standard()
        writes = []

        def refuse(path, value):
            writes.append(path)
            raise nsa.ApplyError(f"cannot write {value} to {path}: Permission denied")

        nsa.write_file, keep = refuse, nsa.write_file
        try:
            rc, lines = self.main()
        finally:
            nsa.write_file = keep
        self.assertEqual(rc, 1)
        self.assertEqual([os.path.realpath(w) for w in writes], [os.path.realpath(self.usb_power)])
        self.assertTrue(any(x.startswith("FAIL  rig0  usb:power/control: cannot write on to ") and x.endswith("stopped, 1 change(s) left undone") for x in lines), lines)
        self.assertEqual(self._readf(self.quirks), "")

    def test_report_and_other_profile_values_are_never_set(self):
        def change(std):
            values = next(e for e in std["adapters"] if e["id"] == "rtl8156b-linux")["values"]
            ring = next(v for v in values if v["key"] == "ring:rx")
            ring["profile"] = "low_latency"
            power = next(v for v in values if v["key"] == "usb:power/control")
            power.update(status="report", expected=None)

        path = self.std_with(change)
        self.fake.ring["rig0"] = ("1024", "n/a")
        self._write(self.usb_power, "auto")
        rc, lines = self.main(standard=path)
        self.assertEqual((rc, self.fake.calls), (0, []), lines)
        self.assertEqual(self._readf(self.usb_power), "auto")
        # The profile that holds the value sets it.
        rc, lines = self.main("--profile", "low_latency", standard=path)
        self.assertEqual(self.fake.calls, [("ethtool", "-G", "rig0", "rx", "4096")])

    def test_several_expected_values_are_not_guessed(self):
        # r8152's coalescing: 15 (us, Realtek's driver) or 15000 (ns, the
        # kernel's): no single value to set.
        self.fake.coalesce["rig0"] = "20"
        rc, lines = self.main()
        self.assertEqual(rc, 1)
        self.assertEqual(self.fake.calls, [])
        self.assertIn("FAIL  rig0  coalesce:rx-usecs  expected=15|15000  actual=20  (several values: not set)", lines)

    def test_a_value_no_tool_here_sets_is_info(self):
        self.fake.features["rig0"] = "off"
        rc, lines = self.main()
        self.assertEqual((rc, self.fake.calls), (0, []), lines)
        self.assertIn(
            "INFO  rig0  feature:generic-receive-offload  expected=on  actual=off  (not set by this tool)", lines
        )

    def test_an_unreadable_settable_value_fails(self):
        self.fake.eee["enp7s0"] = None
        rc, lines = self.main()
        self.assertEqual(rc, 1)
        self.assertIn("FAIL  enp7s0  eee:status  unreadable: not set", lines)

    def test_a_chip_without_an_entry_or_a_missing_name_fails(self):
        self._write(os.path.join(self.root.name, "devices", "usb4", "4-4", "idProduct"), "8153")
        rc, lines = self.main()
        self.assertEqual(rc, 1)
        self.assertIn("FAIL  rig0  usb 0bda:8153: no standard for this Realtek chip on Linux, nothing set", lines)
        rc, lines = self.main("rgi0")
        self.assertIn("FAIL  rgi0: no such Realtek NIC", lines)

    def test_an_unreadable_standard_exits_2(self):
        rc, lines = self.main(standard=os.path.join(self.root.name, "missing.json"))
        self.assertEqual(rc, 2)
        self.assertTrue(lines[0].startswith("FAIL  cannot read the standard"))


class Quirks(unittest.TestCase):
    def test_the_flag_is_added_kept_or_cleared_for_this_device_only(self):
        self.assertEqual(nsa.with_no_lpm("", "0bda:8156", True), "0bda:8156:k")
        self.assertEqual(nsa.with_no_lpm("0b95:1790:g", "0bda:8156", True), "0b95:1790:g,0bda:8156:k")
        self.assertEqual(nsa.with_no_lpm("0bda:8156:g", "0bda:8156", True), "0bda:8156:gk")
        self.assertEqual(nsa.with_no_lpm("0BDA:8156:k", "0bda:8156", True), "0BDA:8156:k")
        self.assertEqual(nsa.with_no_lpm("0bda:8156:gk,0b95:1790:k", "0bda:8156", False), "0bda:8156:g,0b95:1790:k")
        self.assertEqual(nsa.with_no_lpm("0bda:8156:k", "0bda:8156", False), "")
        for quirks in ("", "0b95:1790:g", "0bda:8156:gk"):
            self.assertEqual(nsc.parse_no_lpm(nsa.with_no_lpm(quirks, "0bda:8156", True), "0bda:8156"), {"usbcore:no_lpm": "on"})


class Ci(unittest.TestCase):
    def test_ci_runs_these_tests_beside_the_checkers(self):
        with open(os.path.join(ROOT, ".github", "workflows", "ci.yml")) as f:
            ci = f.read()
        self.assertIn("python3 -m unittest tools/linux/tests/nic_standard_apply_test.py", ci)
        self.assertIn("python3 -m unittest tools/linux/tests/nic_standard_check_test.py", ci)


if __name__ == "__main__":
    unittest.main()
