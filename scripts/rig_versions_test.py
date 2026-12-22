# SPDX-License-Identifier: MIT OR Apache-2.0
"""Tests of the live rig version read (dstack #616)."""
import io
import os
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rig_versions as rv

# An `avahi-browse -rpt _netaudio-arc._udp` output (documentation addresses,
# made-up names): two dstack devices current, one behind and heard on two
# interfaces, one whose key does not read, one maker's device without the
# key, and the browse (`+`) lines that carry no TXT.
BROWSE = """+;eth0;IPv4;pc-a-listen;_netaudio-arc._udp;local
+;eth0;IPv4;vendor-card;_netaudio-arc._udp;local
=;eth0;IPv4;pc-a-listen;_netaudio-arc._udp;local;pc-a.local;192.0.2.10;4440;"dstack_vers=0.6.298" "arcp_vers=2.7.41" "router_info=\\"DVS\\""
=;eth0;IPv4;pc-b-send;_netaudio-arc._udp;local;pc-b.local;192.0.2.11;4440;"router_vers=4.0.2" "dstack_vers=0.6.298"
=;eth0;IPv4;mixer\\032one;_netaudio-arc._udp;local;mixer.local;192.0.2.12;4440;"dstack_vers=0.6.227"
=;eth1;IPv4;mixer\\032one;_netaudio-arc._udp;local;mixer.local;198.51.100.12;4440;"dstack_vers=0.6.227"
=;eth0;IPv6;mixer\\032one;_netaudio-arc._udp;local;mixer.local;2001:db8::12;4440;"dstack_vers=0.6.227"
=;eth0;IPv4;odd-one;_netaudio-arc._udp;local;odd.local;192.0.2.13;4440;"dstack_vers=latest"
=;eth0;IPv4;vendor-card;_netaudio-arc._udp;local;card.local;192.0.2.20;4440;"arcp_vers=2.8.0" "router_vers=4.2.0"
"""


class ParseBrowse(unittest.TestCase):
    def test_reads_each_dstack_device_once_with_its_version(self):
        ours, other = rv.parse_browse(BROWSE)
        self.assertEqual(ours, {
            "pc-a-listen": (0, 6, 298),
            "pc-b-send": (0, 6, 298),
            "mixer one": (0, 6, 227),
            "odd-one": None,
        })
        self.assertEqual(other, {"vendor-card"})

    def test_a_device_heard_with_two_versions_reads_the_higher(self):
        text = ('=;eth0;IPv4;dev;_netaudio-arc._udp;local;h;192.0.2.1;4440;"dstack_vers=0.6.298"\n'
                '=;eth1;IPv4;dev;_netaudio-arc._udp;local;h;192.0.2.1;4440;"dstack_vers=0.6.280"\n'
                '=;eth2;IPv4;dev;_netaudio-arc._udp;local;h;192.0.2.1;4440;"dstack_vers=bad"\n')
        ours, _ = rv.parse_browse(text)
        self.assertEqual(ours, {"dev": (0, 6, 298)})

    def test_an_unreadable_version_first_then_a_readable_one_keeps_the_readable(self):
        text = ('=;eth0;IPv4;dev;_netaudio-arc._udp;local;h;192.0.2.1;4440;"dstack_vers=bad"\n'
                '=;eth1;IPv4;dev;_netaudio-arc._udp;local;h;192.0.2.1;4440;"dstack_vers=0.6.280"\n')
        ours, _ = rv.parse_browse(text)
        self.assertEqual(ours, {"dev": (0, 6, 280)})

    def test_short_and_browse_lines_are_skipped(self):
        ours, other = rv.parse_browse("+;eth0;IPv4;x;_netaudio-arc._udp;local\n=;eth0;IPv4\n")
        self.assertEqual((ours, other), ({}, set()))

    def test_unescape(self):
        self.assertEqual(rv.unescape("a\\032b\\046c"), "a b.c")
        self.assertEqual(rv.unescape("a\\\\b"), "a\\b")


class Report(unittest.TestCase):
    def test_behind_first_with_the_count_and_summary(self):
        ours, other = rv.parse_browse(BROWSE)
        lines, summary, behind = rv.report(ours, other, (0, 6, 298))
        self.assertEqual(lines, [
            "mixer one  v0.6.227  BEHIND",
            "odd-one  unreadable  BEHIND",
            "pc-a-listen  v0.6.298  current",
            "pc-b-send  v0.6.298  current",
        ])
        self.assertEqual(behind, 2)
        self.assertEqual(summary, "2 of 4 dstack devices on v0.6.298, 2 behind; 1 other Dante devices")

    def test_a_device_ahead_of_the_release_is_current(self):
        _, summary, behind = rv.report({"dev": (0, 6, 299)}, set(), (0, 6, 298))
        self.assertEqual(behind, 0)
        self.assertEqual(summary, "1 of 1 dstack devices on v0.6.298, 0 behind; 0 other Dante devices")


class Main(unittest.TestCase):
    def run_main(self, text, *args):
        with tempfile.NamedTemporaryFile("w", suffix=".txt", delete=False) as f:
            f.write(text)
        out, err = io.StringIO(), io.StringIO()
        try:
            with redirect_stdout(out), redirect_stderr(err):
                code = rv.main(["--from", f.name, *args])
        finally:
            os.unlink(f.name)
        return code, out.getvalue(), err.getvalue()

    def test_exit_1_with_any_behind(self):
        code, out, _ = self.run_main(BROWSE, "--latest", "0.6.298")
        self.assertEqual(code, 1)
        self.assertIn("mixer one  v0.6.227  BEHIND", out)

    def test_an_unreadable_version_keeps_exit_1(self):
        code, _, _ = self.run_main(BROWSE, "--latest", "0.6.227")
        self.assertEqual(code, 1)

    def test_exit_0_when_all_current(self):
        text = "\n".join(l for l in BROWSE.splitlines() if "odd-one" not in l)
        code, _, _ = self.run_main(text, "--latest", "0.6.227")
        self.assertEqual(code, 0)

    def test_counts_prints_no_names(self):
        code, out, _ = self.run_main(BROWSE, "--latest", "v0.6.298", "--counts")
        self.assertEqual(out, "2 of 4 dstack devices on v0.6.298, 2 behind; 1 other Dante devices\n")
        self.assertEqual(code, 1)

    def test_no_dstack_device_is_exit_2(self):
        code, out, err = self.run_main("", "--latest", "0.6.298")
        self.assertEqual((code, out), (2, ""))
        self.assertIn("no dstack device answered", err)

    def test_only_unresolved_devices_are_named_too(self):
        text = "+;eth0;IPv4;late\\032one;_netaudio-arc._udp;local\n"
        code, out, err = self.run_main(text, "--latest", "0.6.298")
        self.assertEqual((code, err), (1, ""))
        self.assertIn("late one  not read\n", out)
        self.assertIn("1 seen but not read, read again", out)

    def test_a_device_seen_but_not_resolved_is_named_and_keeps_exit_1(self):
        # Field shape of 22.12.2026: the browse line came, the answer did not.
        text = ('+;eth0;IPv4;dev-a;_netaudio-arc._udp;local\n'
                '+;eth0;IPv4;late\\032one;_netaudio-arc._udp;local\n'
                '=;eth0;IPv4;dev-a;_netaudio-arc._udp;local;h;192.0.2.1;4440;"dstack_vers=0.6.298"\n')
        code, out, _ = self.run_main(text, "--latest", "0.6.298")
        self.assertEqual(code, 1)
        self.assertEqual(out, "late one  not read\n"
                         "dev-a  v0.6.298  current\n"
                         "1 of 1 dstack devices on v0.6.298, 0 behind; 0 other Dante devices; "
                         "1 seen but not read, read again\n")

    def test_a_device_resolved_on_one_interface_only_is_read(self):
        text = ('+;eth0;IPv4;dev-a;_netaudio-arc._udp;local\n'
                '+;eth1;IPv4;dev-a;_netaudio-arc._udp;local\n'
                '=;eth1;IPv4;dev-a;_netaudio-arc._udp;local;h;192.0.2.1;4440;"dstack_vers=0.6.298"\n')
        code, _, _ = self.run_main(text, "--latest", "0.6.298")
        self.assertEqual(code, 0)

    def test_a_bad_latest_is_refused(self):
        with self.assertRaises(SystemExit), redirect_stderr(io.StringIO()):
            rv.main(["--from", os.devnull, "--latest", "newest"])


if __name__ == "__main__":
    unittest.main()
