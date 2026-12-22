# SPDX-License-Identifier: MIT OR Apache-2.0
"""Unit tests of the NDI-off-the-Dante-network check (dstack #609)."""
import contextlib
import io
import tempfile
import unittest

from scripts import ndi_leg_check as c

DANTE = c.Network("192.0.2.0/24")


def source(name: str, address: str, port: int, service: str = "_ndi._tcp") -> str:
    family = "IPv6" if ":" in address else "IPv4"
    return f'=;eth0;{family};{name};{service};local;h.local;{address};{port};""\n'


class Sources(unittest.TestCase):
    def test_a_source_at_a_dante_address_fails_and_is_named(self) -> None:
        text = source("GOOD", "198.51.100.7", 5961) + source("BAD", "192.0.2.7", 5962)
        status, message = c.check(text, DANTE, False)
        self.assertEqual(status, 1)
        self.assertIn("1 NDI sources announced at a Dante address (2 read)", message)
        self.assertIn("BAD at 192.0.2.7:5962", message)
        self.assertNotIn("GOOD", message)

    def test_sources_on_the_lan_pass(self) -> None:
        self.assertEqual(c.check(source("GOOD", "198.51.100.7", 5961), DANTE, False)[0], 0)

    def test_a_source_heard_twice_counts_once_and_other_lines_not_at_all(self) -> None:
        text = (
            source("A", "192.0.2.7", 5961) * 2
            + "+;eth0;IPv4;A;_ndi._tcp;local\n"
            + source("A", "fe80::1", 5961)
            + source("dante", "192.0.2.9", 4440, "_netaudio-arc._udp")
        )
        self.assertEqual(len(c.sources(text)), 1)

    def test_nothing_heard_is_no_pass(self) -> None:
        self.assertEqual(c.check("", DANTE, False)[0], 2)


class Connections(unittest.TestCase):
    def test_ndi_with_a_dante_address_at_either_end_fails(self) -> None:
        text = (
            "ESTAB 0 0 192.0.2.7:5961 192.0.2.8:51000\n"
            "ESTAB 0 0 198.51.100.7:51001 192.0.2.9:5999\n"
            "ESTAB 0 0 [::ffff:192.0.2.7]:5959 [::ffff:198.51.100.9]:51002\n"
            "ESTAB 0 0 192.0.2.7%leg:5960 198.51.100.9:51003\n"
            "ESTAB 0 0 198.51.100.7:5961 198.51.100.9:51004\n"
        )
        self.assertEqual(len(c.on_leg(text, DANTE)), 4)
        self.assertEqual(c.check(text, DANTE, True)[0], 1)

    def test_other_ports_on_the_leg_and_ndi_on_the_lan_pass(self) -> None:
        text = (
            "ESTAB 0 0 192.0.2.7:22 192.0.2.8:51000\n"
            "ESTAB 0 0 192.0.2.7:5958 192.0.2.8:6000\n"
            "ESTAB 0 0 198.51.100.7:5961 198.51.100.9:51004\n"
        )
        self.assertEqual(c.check(text, DANTE, True), (0, "0 NDI connections on the Dante leg (3 read)"))

    def test_windows_netstat_reads(self) -> None:
        text = (
            "Active Connections\n\n  Proto  Local Address          Foreign Address        State\n"
            "  TCP    192.0.2.7:51000        192.0.2.8:5962         ESTABLISHED\n"
            "  TCP    [::1]:5961             [::1]:51000            ESTABLISHED\n"
        )
        self.assertEqual(c.on_leg(text, DANTE), ["192.0.2.7:51000 <-> 192.0.2.8:5962"])

    def test_nothing_read_is_no_pass(self) -> None:
        self.assertEqual(c.check("Active Connections\n", DANTE, True)[0], 2)


class Main(unittest.TestCase):
    def run_main(self, *argv: str) -> int:
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            return c.main(list(argv))

    def test_a_saved_read_gives_the_status(self) -> None:
        with tempfile.NamedTemporaryFile("w", suffix=".txt") as f:
            f.write(source("BAD", "192.0.2.7", 5962))
            f.flush()
            self.assertEqual(self.run_main("--dante", "192.0.2.0/24", "--from", f.name), 1)
            self.assertEqual(self.run_main("--dante", "198.51.100.0/24", "--from", f.name), 0)

    def test_a_read_that_fails_is_no_pass(self) -> None:
        self.assertEqual(self.run_main("--dante", "192.0.2.0/24", "--from", "/nonexistent"), 2)


if __name__ == "__main__":
    unittest.main()
