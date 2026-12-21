#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""No NDI on the Dante network (dstack #609, docs/two-networks.md section 6).

The owner's rule: NDI runs on the service network, never over the Dante
VLAN. Two reads, exit 1 with every offender named when either finds one,
exit 2 when a read could not be made (never a pass):

- the sources: `avahi-browse` lists every NDI source announced
  (`_ndi._tcp`); one whose address is in the Dante subnet makes a receiver
  dial the Dante leg. No source at all is exit 2: a check that saw nothing
  proves nothing.
- `--connections`: this PC's TCP connections (`ss -Htn`, or a saved
  `netstat -n` of a Windows PC); one on NDI's ports 5959-5999 with a Dante
  address at either end is NDI on the leg.

    scripts/ndi_leg_check.py --dante 192.0.2.0/24
    scripts/ndi_leg_check.py --dante 192.0.2.0/24 --connections
    scripts/ndi_leg_check.py --dante 192.0.2.0/24 --connections --from FILE

Addresses and source names are site data: printed here, never written to
the public repo or its issues.
"""
import argparse
import ipaddress
import re
import subprocess
import sys
from collections.abc import Iterator

SERVICE = "_ndi._tcp"
PORTS = range(5959, 6000)
READ_TIMEOUT_S = 15

Network = ipaddress.IPv4Network
Address = ipaddress.IPv4Address

# An IPv4 endpoint of `ss` or `netstat`; `ss` may name the interface
# (`192.0.2.7%leg:5961`) or map the address into IPv6
# (`[::ffff:192.0.2.7]:5961`).
ENDPOINT = re.compile(r"^(?:\[::ffff:)?(\d+\.\d+\.\d+\.\d+)\]?(?:%[^:\]]+\]?)?:(\d+)$")


def sources(text: str) -> list[tuple[str, Address, int]]:
    """The NDI sources of an `avahi-browse -rpt` output, `(name, address,
    port)`, each once: its resolved IPv4 lines."""
    found = set()
    for line in text.splitlines():
        fields = line.split(";")
        if len(fields) < 9 or fields[0] != "=" or fields[4] != SERVICE:
            continue
        try:
            found.add((fields[3], Address(fields[7]), int(fields[8])))
        except ValueError:
            continue  # an IPv6 address: the Dante leg is IPv4 only
    return sorted(found)


def connections(text: str) -> Iterator[tuple[tuple[Address, int], tuple[Address, int]]]:
    """The connections of an `ss -Htn` or `netstat -n` output: each line's
    two IPv4 endpoints, local first. Other lines are skipped."""
    for line in text.splitlines():
        ends = [m for m in map(ENDPOINT.match, line.split()) if m]
        if len(ends) == 2:
            local, peer = ((Address(m[1]), int(m[2])) for m in ends)
            yield local, peer


def on_leg(text: str, dante: Network) -> list[str]:
    """The NDI connections with a Dante address at either end."""
    return [
        f"{a[0]}:{a[1]} <-> {b[0]}:{b[1]}"
        for a, b in connections(text)
        if (a[1] in PORTS or b[1] in PORTS) and (a[0] in dante or b[0] in dante)
    ]


def read(command: list[str]) -> str:
    return subprocess.run(command, check=True, capture_output=True, text=True, timeout=READ_TIMEOUT_S).stdout


def check(text: str, dante: Network, of_connections: bool) -> tuple[int, str]:
    """The exit status and what to print for one read."""
    if of_connections:
        total = sum(1 for _ in connections(text))
        bad = on_leg(text, dante)
        what = "NDI connections on the Dante leg"
        if total == 0:
            return 2, "no TCP connection could be read: nothing is proven"
    else:
        found = sources(text)
        total = len(found)
        bad = [f"{name} at {address}:{port}" for name, address, port in found if address in dante]
        what = "NDI sources announced at a Dante address"
        if total == 0:
            return 2, "no NDI source heard: nothing is proven"
    lines = [f"{len(bad)} {what} ({total} read)", *(f"  {b}" for b in bad)]
    return (1 if bad else 0), "\n".join(lines)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="No NDI on the Dante network (dstack #609).")
    parser.add_argument("--dante", required=True, type=Network, help="the Dante VLAN's subnet, CIDR")
    parser.add_argument("--connections", action="store_true", help="this PC's connections, not the announced sources")
    parser.add_argument("--from", dest="saved", metavar="FILE", help="a saved output instead of a read now")
    args = parser.parse_args(argv)
    command = ["ss", "-Htn"] if args.connections else ["avahi-browse", "-rpt", SERVICE]
    try:
        if args.saved:
            with open(args.saved, encoding="utf-8") as f:
                text = f.read()
        else:
            text = read(command)
    except (OSError, UnicodeDecodeError, subprocess.SubprocessError) as e:
        print(f"the read failed: {e}", file=sys.stderr)
        return 2
    status, message = check(text, args.dante, args.connections)
    print(message)
    return status


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
