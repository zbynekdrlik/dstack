#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""The live rig version read (dstack #616).

The weekly consumer sync (`consumer_pins.py`, #399) reads each consumer's
pinned tag in its repo; that says nothing of what RUNS. This read asks the
Dante network itself: every dstack device announces its stack version in
the ARC service's TXT record (`dstack_vers=<x.y.z>`, `_netaudio-arc._udp`),
so `avahi-browse` on a box on a site's Dante network lists every dstack
device there with the version it runs. A device behind the latest release
is named, and the exit status is 1, so the sync issue closes only on a
read with none behind. A device the browse saw but that did not answer in
time is named too (`not read`), also with exit status 1, as is a browse
that had to be cut short.

Device names are site data: they are printed here, on the box, and never
written to the public repo or its issues (`--counts` prints the summary
line alone, for the sync issue). Dante devices of other makers carry no
`dstack_vers` key and are only counted.

    scripts/rig_versions.py                 # browse now, latest release from GitHub
    scripts/rig_versions.py --latest 0.6.298
    scripts/rig_versions.py --counts        # the summary line only
    scripts/rig_versions.py --from FILE     # parse a saved `avahi-browse -rpt` output
"""
import argparse
import json
import re
import subprocess
import sys
import urllib.request

SERVICE = "_netaudio-arc._udp"
KEY = "dstack_vers"
REPO = "zbynekdrlik/dstack"
# How long avahi-browse waits for answers (`-t` ends after the cache dump
# and the first answers; the timeout only bounds a hung browse).
BROWSE_TIMEOUT_S = 15

Version = tuple[int, int, int]

TXT_PAIR = re.compile(r'"([^"]*)"')


def parse_version(text: str) -> Version | None:
    """`0.6.298` or `v0.6.298` as a tuple; `None` for anything else."""
    m = re.fullmatch(r"v?(\d+)\.(\d+)\.(\d+)", text.strip())
    return (int(m[1]), int(m[2]), int(m[3])) if m else None


def show(v: Version) -> str:
    return "v{}.{}.{}".format(*v)


def rows_of(text: str) -> list[list[str]]:
    """The fields of each line, without those heard on `lo`: only a program
    of this box's own is there (a test's devices), none of the network's."""
    rows = [line.split(";") for line in text.splitlines()]
    return [fields for fields in rows if fields[1:2] != ["lo"]]


def parse_browse(text: str) -> tuple[dict[str, Version | None], set[str]]:
    """The dstack devices of an `avahi-browse -rpt` output, by name, with
    the version each announces (`None`: a `dstack_vers` that does not
    read), and the names of the other Dante devices (no such key).

    Only resolved lines (`=`) count; one device seen on several interfaces
    or address families is one entry, and the highest version it announces
    wins (a record cached from before a restart may still be heard)."""
    ours: dict[str, Version | None] = {}
    other: set[str] = set()
    for fields in rows_of(text):
        if len(fields) < 10 or fields[0] != "=":
            continue
        name = unescape(fields[3])
        txt = dict(pair.split("=", 1) for pair in TXT_PAIR.findall(";".join(fields[9:])) if "=" in pair)
        if KEY not in txt:
            other.add(name)
            continue
        version = parse_version(txt[KEY])
        known = ours.get(name)
        if name not in ours or (version is not None and (known is None or version > known)):
            ours[name] = version
    return ours, other - set(ours)


def not_read(text: str) -> list[str]:
    """The names the browse saw (`+`) that no interface or family resolved
    (`=`): nobody can tell what they run, or whose they are."""
    seen: dict[str, set[str]] = {"+": set(), "=": set()}
    for fields in rows_of(text):
        if len(fields) >= (10 if fields[0] == "=" else 4) and fields[0] in seen:
            seen[fields[0]].add(unescape(fields[3]))
    return sorted(seen["+"] - seen["="], key=str.lower)


def unescape(name: str) -> str:
    """avahi's parsable output escapes a name's dots, semicolons and other
    bytes as `\\DDD` (decimal); `\\\\` is a backslash."""
    return re.sub(r"\\(\d{3})", lambda m: chr(int(m[1])), name).replace("\\\\", "\\")


def report(ours: dict[str, Version | None], other: set[str], latest: Version) -> tuple[list[str], str, int]:
    """The per-device lines (behind first, then by name), the summary line
    and the number of dstack devices behind `latest` (an unreadable
    version counts as behind: nobody can tell what it runs)."""
    def behind(v: Version | None) -> bool:
        return v is None or v < latest

    rows = sorted(ours.items(), key=lambda kv: (not behind(kv[1]), kv[0].lower()))
    lines = []
    for name, v in rows:
        shown = show(v) if v else "unreadable"
        lines.append(f"{name}  {shown}  {'BEHIND' if behind(v) else 'current'}")
    n_behind = sum(1 for v in ours.values() if behind(v))
    summary = (f"{len(ours) - n_behind} of {len(ours)} dstack devices on {show(latest)}, "
               f"{n_behind} behind; {len(other)} other Dante devices")
    return lines, summary, n_behind


def browse() -> tuple[str, bool]:
    """`avahi-browse -rpt` of the ARC service, run now, and whether it was
    cut short: it never ends when a device says goodbye while avahi resolves
    it (24.12.2026, a device restarting during the read). Its whole lines up
    to then are kept; `stdbuf` makes it write each one as it comes."""
    command = ["stdbuf", "-oL", "avahi-browse", "-rpt", SERVICE]
    try:
        done = subprocess.run(command, stdout=subprocess.PIPE, timeout=BROWSE_TIMEOUT_S, check=True)
    except subprocess.TimeoutExpired as e:
        read = e.stdout or b""
        return read[:read.rfind(b"\n") + 1].decode(), True
    return done.stdout.decode(), False


def latest_release() -> Version:
    """The latest dstack release's tag, from GitHub's API."""
    with urllib.request.urlopen(f"https://api.github.com/repos/{REPO}/releases/latest", timeout=20) as r:
        tag = json.load(r)["tag_name"]
    v = parse_version(tag)
    if v is None:
        sys.exit(f"rig_versions: the latest release's tag {tag!r} is not a version")
    return v


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--latest", help="compare with this version instead of the latest release")
    ap.add_argument("--from", dest="source", help="parse this saved `avahi-browse -rpt` output")
    ap.add_argument("--counts", action="store_true", help="print the summary line only")
    a = ap.parse_args(argv)
    if a.latest:
        latest = parse_version(a.latest)
        if latest is None:
            ap.error(f"--latest {a.latest!r} is not a version")
    else:
        latest = latest_release()
    cut = False
    if a.source:
        with open(a.source, encoding="utf-8") as f:
            text = f.read()
    else:
        text, cut = browse()
    ours, other = parse_browse(text)
    missed = not_read(text)
    if not ours and not missed:
        print(f"rig_versions: no dstack device answered on {SERVICE} "
              "(is this box on the site's Dante network, and does its avahi listen there?)",
              file=sys.stderr)
        return 2
    lines, summary, n_behind = report(ours, other, latest)
    if missed:
        lines = [f"{name}  not read" for name in missed] + lines
        summary += f"; {len(missed)} seen but not read, read again"
    if cut:
        summary += "; the browse was cut short, read again"
    if not a.counts:
        print("\n".join(lines))
    print(summary)
    return 1 if n_behind or missed or cut else 0


if __name__ == "__main__":
    sys.exit(main())
