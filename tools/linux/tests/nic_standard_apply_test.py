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


IXGBE_I = "driver: ixgbe\nversion: 7.0.0-38-generic\nfirmware-version: 0x000161c1\nbus-info: 0000:05:00.0\n"


class FakeEthtool:
    """Per-NIC state; reads render it, sets change it. A NIC in `stuck`
    accepts a set and keeps its old state; one in `refuse` fails it."""

    def __init__(self):
        self.eee = {}
        self.pause = {}
        self.ring = {}
        self.copybreak = {}
        self.coalesce = {}
        self.features = {}
        # `ethtool -i` per NIC (stream-snv's r8152 unless set).
        self.info = {}
        # `ethtool <nic>` per NIC (stream-snv's link unless set).
        self.link = {}
        self.unsupported_pause = set()
        # NICs whose `ethtool -a` fails (ethtool's real error text).
        self.lost_pause = set()
        # NICs whose driver answers -A by negotiating pause on again, and
        # ones that turn only RX off.
        self.renegotiates = set()
        self.half = set()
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
            if iface in self.lost_pause:
                return "netlink error: No such device\n" if with_stderr else ""
            if iface in self.unsupported_pause:
                return "netlink error: Operation not supported\n" if with_stderr else ""
            p = self.pause.get(iface, ("on", "off", "off"))
            return f"Pause parameters for {iface}:\nAutonegotiate:\t{p[0]}\nRX:\t\t{p[1]}\nTX:\t\t{p[2]}\n"
        if opt == "-g":
            rx, tx = self.ring.get(iface, ("4096", "n/a"))
            return f"Ring parameters for {iface}:\nCurrent hardware settings:\nRX:\t\t\t{rx}\nTX:\t\t\t{tx}\n"
        if opt == "--get-tunable":
            # Only r8152 has it; the checker may not ask another driver.
            assert "driver: r8152" in self.info.get(iface, "driver: r8152"), f"--get-tunable asked of {iface}"
            return f"{args[3]}: {self.copybreak.get(iface, '1600')}\n"
        if opt == "-c":
            c = {"rx-usecs": "15", "tx-usecs": "0", **self.coalesce.get(iface, {})}
            return f"Coalesce parameters for {iface}:\nrx-usecs:\t{c['rx-usecs']}\ntx-usecs:\t{c['tx-usecs']}\n"
        if opt == "-k":
            lines = []
            for line in texts.STREAM_K.splitlines():
                name, _, value = line.partition(": ")
                lines.append(f"{name}: {self.features.get(iface, {}).get(name, value)}")
            return "\n".join(lines) + "\n"
        if opt == "-i":
            return self.info.get(iface, texts.STREAM_I)
        return self.link.get(iface, texts.STREAM_LINK)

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
            self.pause[iface] = (
                ("on", "on", "on") if iface in self.renegotiates else ("off", "off", "on") if iface in self.half else ("off", "off", "off")
            )
        elif args[1] == "-G":
            ring = dict(zip(("rx", "tx"), self.ring.get(iface, ("4096", "n/a"))))
            ring.update(zip(args[3::2], args[4::2]))
            self.ring[iface] = (ring["rx"], ring["tx"])
        elif args[1] == "--set-tunable":
            self.copybreak[iface] = args[4]
        elif args[1] == "-C":
            self.coalesce[iface] = {**self.coalesce.get(iface, {}), **dict(zip(args[3::2], args[4::2]))}
        elif args[1] == "-K":
            names = {param: key.partition(":")[2] for key, (option, param) in nsa.ETHTOOL_SETS.items() if option == "-K"}
            now = self.features.setdefault(iface, {})
            now.update((names[k], v) for k, v in zip(args[3::2], args[4::2]))
            # The kernel: no GSO without scatter-gather, and the one asked for comes back with it.
            if now.get("scatter-gather", "on") == "on" and now.get("generic-segmentation-offload") == "off [requested on]":
                now["generic-segmentation-offload"] = "on"


class Apply(unittest.TestCase):
    """rig0: a USB RTL8156B (r8152, entry rtl8156b-linux), up; enp7s0: an
    Intel 82599 (ixgbe, its RX ring at the driver's maximum 8192), up;
    enp2s0: a PCI RTL8168, down."""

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
        # enp2s0's RTL8168 on r8169 (the iemmixer box's driver and firmware).
        self.fake.info["enp2s0"] = "driver: r8169\nversion: 7.0.0\nfirmware-version: rtl8168h-2_0.0.2 02/26/15\n"
        # enp7s0's ixgbe (strih-pp's firmware), its rings at the driver's
        # maximum RX and default TX.
        self.fake.info["enp7s0"] = IXGBE_I
        self.fake.ring["enp7s0"] = ("8192", "512")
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
        self.assertIn("PLAN  rig0  ring:rx  rx 1024 -> rx 4096  (ethtool -G rig0 rx 4096)", lines)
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
        self.assertIn("DONE  rig0  ring:rx  before=rx 1024  after=rx 4096  expected=rx 4096", lines)
        self.assertIn("DONE  rig0  usb:power/control  before=auto  after=on  expected=on", lines)
        self.assertIn("DONE  rig0  usbcore:no_lpm  before=off  after=on  expected=on", lines)
        self.assertEqual(lines[-1], "5 change(s) made, 0 not read back, 0 FAIL")
        # The PC now passes the checker, and a second run changes nothing.
        self.fake.calls.clear()
        rc, lines = self.main()
        self.assertEqual((rc, self.fake.calls), (0, []), lines)

    def test_an_r8152_copies_every_packet_out_of_its_receive_memory(self):
        # dstack #408: a packet over the driver's 256 keeps its whole 16 KB
        # transfer until its program reads it.
        self.fake.copybreak["rig0"] = "256"
        rc, lines = self.main()
        self.assertEqual((rc, self.fake.calls), (0, [("ethtool", "--set-tunable", "rig0", "rx-copybreak", "1600")]), lines)
        self.assertIn(
            "DONE  rig0  tunable:rx-copybreak  before=rx-copybreak 256  after=rx-copybreak 1600  expected=rx-copybreak 1600", lines
        )
        self.assertFalse([x for x in lines if x.startswith("WARN")], lines)

    def test_a_down_nic_is_set_with_all(self):
        # enp2s0's RTL8168 at its entry but for its runtime PM.
        self.fake.ring["enp2s0"] = ("256", "256")
        self.fake.coalesce["enp2s0"] = {"rx-usecs": "0"}
        rc, lines = self.main("--all")
        self.assertEqual((rc, self.fake.calls), (0, []), lines)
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
        self.assertIn("INFO  rig0  pause  kept: autonegotiate on rx on tx on (no Dante leg: negotiated with the link partner)", lines)

    def test_a_no_dante_name_that_is_no_wired_nic_sets_nothing(self):
        # A typo or a USB NIC renamed by a re-enumeration: the named NIC's
        # negotiated pause would be turned off.
        self.off_standard()
        self.fake.pause["enp7s0"] = ("on", "on", "on")
        for argv in (("--no-dante", "enp7so"), ("--no-dante", "enp7so", "--dry-run")):
            rc, lines = self.main(*argv)
            self.assertEqual((rc, self.fake.calls), (1, []), lines)
            self.assertIn("FAIL  --no-dante enp7so: no such wired NIC; nothing set", lines)
            self.assertFalse(any(x.startswith(("PLAN", "SET")) for x in lines), lines)
        self.assertEqual(self._readf(self.usb_power), "auto")

    def test_a_pause_that_comes_back_negotiated_is_no_success(self):
        # Forced on, --no-dante: -A is sent; a driver that negotiates pause
        # on again has not reached the target (off), INFO or not.
        self.fake.pause["enp7s0"] = ("off", "on", "on")
        self.fake.renegotiates.add("enp7s0")
        rc, lines = self.main("--no-dante", "enp7s0")
        self.assertEqual(rc, 1, lines)
        self.assertIn(
            "FAIL  enp7s0  pause  before=autonegotiate off rx on tx on  after=autonegotiate on rx on tx on  "
            "expected=autonegotiate off rx off tx off",
            lines,
        )
        # One row still on is no success either.
        self.fake.renegotiates.clear()
        self.fake.half.add("enp7s0")
        self.fake.pause["enp7s0"] = ("off", "on", "on")
        rc, lines = self.main()
        self.assertEqual(rc, 1, lines)
        self.assertIn(
            "FAIL  enp7s0  pause  before=autonegotiate off rx on tx on  after=autonegotiate off rx off tx on  "
            "expected=autonegotiate off rx off tx off",
            lines,
        )

    def test_a_pause_set_without_a_carrier_applies_at_link_up(self):
        # strih-pp's ixgbe enp5s0f0, down, 7.12.2026 (camera-box#1577): the
        # set sticks (requested_mode) but `ethtool -a` reads the last link's
        # pause (current_mode) until a link comes up.
        self.fake.link["enp7s0"] = texts.NO_LINK.replace("enp6s0", "enp7s0")
        self.fake.pause["enp7s0"] = ("off", "on", "on")
        self.fake.stuck.add("enp7s0")
        rc, lines = self.main()
        self.assertEqual(rc, 0, lines)
        self.assertEqual(self.fake.calls, [("ethtool", "-A", "enp7s0", "autoneg", "off", "rx", "off", "tx", "off")])
        line = next(x for x in lines if x.startswith("INFO  enp7s0  pause  "))
        self.assertTrue(
            line.startswith(
                "INFO  enp7s0  pause  before=autonegotiate off rx on tx on  after=autonegotiate off rx on tx on  "
                "expected=autonegotiate off rx off tx off  (applies at link up"
            ),
            line,
        )
        self.assertEqual(lines[-1], "1 change(s) made, 0 not read back, 0 FAIL, 1 applies at link up")
        # A read-back that holds without a link is done as before.
        self.fake.stuck.clear()
        self.fake.calls.clear()
        self.fake.pause["enp7s0"] = ("off", "on", "on")
        rc, lines = self.main()
        self.assertEqual(rc, 0, lines)
        self.assertEqual(lines[-1], "1 change(s) made, 0 not read back, 0 FAIL")

    def test_a_pause_read_back_with_a_link_stays_strict(self):
        # The UP sibling enp5s0f1 took the set; one that does not is a FAIL.
        self.fake.pause["enp7s0"] = ("off", "on", "on")
        self.fake.stuck.add("enp7s0")
        rc, lines = self.main()
        self.assertEqual(rc, 1, lines)
        self.assertIn(
            "FAIL  enp7s0  pause  before=autonegotiate off rx on tx on  after=autonegotiate off rx on tx on  "
            "expected=autonegotiate off rx off tx off",
            lines,
        )
        self.assertEqual(lines[-1], "1 change(s) made, 1 not read back, 0 FAIL")

    def test_a_set_that_drops_the_link_is_no_excuse(self):
        # ethtool -A resets an ixgbe/atlantic link: right after it, a NIC that
        # had a carrier reads "Link detected: no". A pause negotiated on
        # again there is still a FAIL: only a NIC down before the set waits
        # for its link.
        self.fake.pause["enp7s0"] = ("off", "on", "on")
        self.fake.renegotiates.add("enp7s0")
        real = self.fake.execute

        def reset(args):
            real(args)
            self.fake.link["enp7s0"] = texts.NO_LINK

        nsa.execute = reset
        rc, lines = self.main()
        self.assertEqual(rc, 1, lines)
        self.assertIn(
            "FAIL  enp7s0  pause  before=autonegotiate off rx on tx on  after=autonegotiate on rx on tx on  "
            "expected=autonegotiate off rx off tx off",
            lines,
        )
        self.assertEqual(lines[-1], "1 change(s) made, 1 not read back, 0 FAIL")

    def test_a_link_that_comes_up_during_the_set_is_strict(self):
        # Down at the plan, up at the read-back: the link shows its pause,
        # so a pause negotiated on again is a FAIL, not "applies at link up".
        self.fake.link["enp7s0"] = texts.NO_LINK
        self.fake.pause["enp7s0"] = ("off", "on", "on")
        self.fake.renegotiates.add("enp7s0")
        real = self.fake.execute

        def link_up(args):
            real(args)
            self.fake.link["enp7s0"] = texts.STREAM_LINK

        nsa.execute = link_up
        rc, lines = self.main()
        self.assertEqual(rc, 1, lines)
        self.assertIn(
            "FAIL  enp7s0  pause  before=autonegotiate off rx on tx on  after=autonegotiate on rx on tx on  "
            "expected=autonegotiate off rx off tx off",
            lines,
        )
        self.assertEqual(lines[-1], "1 change(s) made, 1 not read back, 0 FAIL")

    def test_an_unreadable_pause_after_a_set_without_a_carrier_fails(self):
        # No link excuses a value that cannot be read back at all.
        self.fake.link["enp7s0"] = texts.NO_LINK
        self.fake.pause["enp7s0"] = ("off", "on", "on")
        real = self.fake.execute

        def lose(args):
            real(args)
            self.fake.lost_pause.add("enp7s0")

        nsa.execute = lose
        rc, lines = self.main()
        self.assertEqual(rc, 1, lines)
        self.assertTrue(any(x.startswith("FAIL  enp7s0  pause  ") for x in lines), lines)

    def test_never_coalesce_on_a_running_r8152_link(self):
        def change(std):
            values = next(e for e in std["adapters"] if e["id"] == "rtl8156b-linux")["values"]
            next(v for v in values if v["key"] == "coalesce:rx-usecs")["expected"] = "15"

        self.fake.coalesce["rig0"] = {"rx-usecs": "20"}
        rc, lines = self.main(standard=self.std_with(change))
        self.assertEqual((rc, self.fake.calls), (1, []), lines)
        self.assertIn(
            "FAIL  rig0  coalesce:rx-usecs  expected=15  actual=20  "
            "(never ethtool -C a running r8152 link: it restarts the MAC; not set)",
            lines,
        )

    def test_an_r8152_with_no_carrier_is_coalesced(self):
        def change(std):
            values = next(e for e in std["adapters"] if e["id"] == "rtl8156b-linux")["values"]
            next(v for v in values if v["key"] == "coalesce:rx-usecs")["expected"] = "15"

        self.fake.coalesce["rig0"] = {"rx-usecs": "20"}
        self.fake.link["rig0"] = texts.NO_LINK
        rc, lines = self.main(standard=self.std_with(change))
        self.assertEqual((rc, self.fake.calls), (0, [("ethtool", "-C", "rig0", "rx-usecs", "15")]), lines)
        self.assertIn("DONE  rig0  coalesce:rx-usecs  before=rx-usecs 20  after=rx-usecs 15  expected=rx-usecs 15", lines)

    def test_a_plain_http_standard_is_refused(self):
        rc, lines = self.main(standard="http://example.invalid/nic-standard.json")
        self.assertEqual((rc, self.fake.calls), (2, []), lines)
        self.assertEqual(lines, ["FAIL  http://example.invalid/nic-standard.json: a root setter reads its standard over https only"])

    def test_one_command_for_every_value_of_one_option(self):
        # enp2s0's RTL8168 (rings 256/256, coalescing 0/0) off on all four.
        self.fake.ring["enp2s0"] = ("128", "64")
        self.fake.coalesce["enp2s0"] = {"rx-usecs": "15", "tx-usecs": "30"}
        self._write(self.pci_power, "on")
        rc, lines = self.main("--all")
        self.assertEqual(rc, 0, lines)
        self.assertEqual(
            self.fake.calls,
            [("ethtool", "-G", "enp2s0", "rx", "256", "tx", "256"), ("ethtool", "-C", "enp2s0", "rx-usecs", "0", "tx-usecs", "0")],
        )
        self.assertIn("DONE  enp2s0  ring:rx,ring:tx  before=rx 128 tx 64  after=rx 256 tx 256  expected=rx 256 tx 256", lines)
        self.assertIn(
            "DONE  enp2s0  coalesce:rx-usecs,coalesce:tx-usecs  before=rx-usecs 15 tx-usecs 30  "
            "after=rx-usecs 0 tx-usecs 0  expected=rx-usecs 0 tx-usecs 0",
            lines,
        )
        # One value of the option differs: only it is in the command.
        self.fake.calls.clear()
        self.fake.ring["enp2s0"] = ("256", "64")
        rc, lines = self.main("--all")
        self.assertEqual((rc, self.fake.calls), (0, [("ethtool", "-G", "enp2s0", "tx", "256")]), lines)

    def test_a_value_absent_where_the_standard_allows_it_is_not_set(self):
        def change(absent):
            def edit(std):
                values = next(e for e in std["adapters"] if e["id"] == "rtl8156b-linux")["values"]
                values.append({"key": "ring:tx", "expected": "256", "absent": absent, "evidence": "test"})

            return edit

        # rig0's r8152 has no TX ring (n/a): absent.
        rc, lines = self.main(standard=self.std_with(change("pass")))
        self.assertEqual((rc, self.fake.calls), (0, []), lines)
        rc, lines = self.main(standard=self.std_with(change("fail")))
        self.assertEqual((rc, self.fake.calls), (1, []), lines)
        self.assertIn("FAIL  rig0  ring:tx  unreadable: not set", lines)

    def test_a_failing_driver_is_info_never_set(self):
        def change(std):
            next(e for e in std["adapters"] if e["id"] == "rtl8156b-linux")["driver"]["modules"] = ["r8152-other"]

        rc, lines = self.main(standard=self.std_with(change))
        self.assertEqual((rc, self.fake.calls), (0, []), lines)
        self.assertIn("INFO  rig0  driver  expected=r8152-other  actual=r8152  (not set by this tool)", lines)
        # A driver that passes prints nothing (its version is no standard yet).
        rc, lines = self.main()
        self.assertFalse(any("  driver" in x for x in lines), lines)

    def test_the_standard_must_be_named(self):
        err = io.StringIO()
        with contextlib.redirect_stderr(err), self.assertRaises(SystemExit) as e:
            nsa.main(["--dry-run"], sysfs=self.net, quirks_path=self.quirks)
        self.assertEqual(e.exception.code, 2)
        self.assertIn("--standard", err.getvalue())

    def test_no_pause_settings_is_left_alone(self):
        self.fake.unsupported_pause.add("enp7s0")
        rc, lines = self.main()
        self.assertEqual((rc, self.fake.calls), (0, []), lines)

    def test_a_read_back_that_differs_exits_1(self):
        self.off_standard()
        self.fake.stuck.add("rig0")
        rc, lines = self.main()
        self.assertEqual(rc, 1)
        self.assertIn("FAIL  rig0  ring:rx  before=rx 1024  after=rx 1024  expected=rx 4096", lines)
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
        self.assertTrue(any(x.startswith("FAIL  rig0  usb:power/control: cannot write on to ") and x.endswith("stopped, 2 change(s) left undone") for x in lines), lines)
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
        ring, features = self.fake.calls
        self.assertEqual((rc, ring, features[:3]), (0, ("ethtool", "-G", "rig0", "rx", "4096"), ("ethtool", "-K", "rig0")), lines)

    def test_several_expected_values_are_not_guessed(self):
        # r8152's coalescing: 15 (us, Realtek's driver) or 15000 (ns, the
        # kernel's): no single value to set.
        self.fake.coalesce["rig0"] = {"rx-usecs": "20"}
        rc, lines = self.main()
        self.assertEqual(rc, 1)
        self.assertEqual(self.fake.calls, [])
        self.assertIn("FAIL  rig0  coalesce:rx-usecs  expected=15|15000  actual=20  (several values: not set)", lines)

    def test_offload_features_are_set_in_one_command(self):
        self.fake.features["rig0"] = {"generic-receive-offload": "off", "scatter-gather": "off"}
        rc, lines = self.main("--profile", "low_latency")
        (call,) = self.fake.calls
        self.assertEqual((rc, call[:3]), (0, ("ethtool", "-K", "rig0")), lines)
        self.assertEqual(dict(zip(call[3::2], call[4::2])), {
            "sg": "on", "gro": "on", "tso": "off", "gso": "off", "rx": "on", "tx": "on", "rxvlan": "on", "txvlan": "on"})
        self.assertFalse([line for line in lines if line.startswith("WARN")], lines)
        self.fake.calls.clear()
        self.assertEqual((self.main("--profile", "low_latency")[0], self.fake.calls), (0, []))

    def test_scatter_gather_does_not_bring_gso_back(self):
        # r8169 as it starts: read on an RTL8125, 1.1.2027.
        self.fake.features["rig0"] = {
            "scatter-gather": "off", "tcp-segmentation-offload": "off", "generic-segmentation-offload": "off [requested on]"}
        rc, lines = self.main("--profile", "low_latency")
        self.assertEqual(rc, 0, lines)
        self.assertEqual(self.fake.features["rig0"]["generic-segmentation-offload"], "off")
        self.assertEqual(self.fake.features["rig0"]["scatter-gather"], "on")

    def test_the_normal_profile_leaves_segmentation_alone(self):
        self.fake.features["rig0"] = {"tcp-segmentation-offload": "off"}
        rc, lines = self.main()
        self.assertEqual((rc, self.fake.calls), (0, []), lines)

    def test_a_feature_that_does_not_take_or_is_fixed_fails(self):
        self.fake.features["rig0"] = {"generic-receive-offload": "off"}
        self.fake.stuck.add("rig0")
        rc, lines = self.main()
        self.assertEqual(rc, 1)
        self.assertTrue([line for line in lines if line.startswith("FAIL  rig0  feature:") and "gro off" in line], lines)
        self.fake.stuck.clear()
        self.fake.calls.clear()
        self.fake.features["rig0"] = {"scatter-gather": "off [fixed]"}
        rc, lines = self.main()
        self.assertEqual((rc, self.fake.calls), (1, []), lines)
        self.assertIn("FAIL  rig0  feature:scatter-gather  expected=on  actual=off  (fixed by the driver: not set)", lines)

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
        self.assertIn("python3 -m unittest tools/linux/tests/nic_standard_driver_test.py", ci)


if __name__ == "__main__":
    unittest.main()
