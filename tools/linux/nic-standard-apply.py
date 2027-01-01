#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Sets a Linux PC's NICs to dstack's NIC standard (dstack #465, version 14).

The checker's sibling (`nic-standard-check.py`, imported, never copied): the
same standard file, the same wired-NIC walk, the same reads. It sets what
the checker judges and a tool can set:

- `eee` on every wired NIC, up or down, any vendor: `ethtool --set-eee
  <nic> eee off`;
- `every_nic`'s pause on every wired NIC: `ethtool -A <nic> autoneg off rx
  off tx off`. A NIC named `--no-dante IFACE` (no Dante leg) keeps a pause
  it autonegotiated ("Autonegotiate: on"); a forced one is turned off there
  too;
- each matching Linux entry's settable values in this profile (a Realtek
  chip's, or a NIC an entry matches by its driver, atlantic and ixgbe:
  their RX ring, version 14):
  the offload features (`feature:*`, `ethtool -K`; it does not reset the
  link; one the driver holds `[fixed]` is a FAIL, not made). When one
  differs, the one command names them all: the kernel keeps a GSO that was
  asked for while scatter-gather is off (`off [requested on]`) and brings it
  back with scatter-gather, so setting that alone turns GSO on,
  `ring:rx|tx` (`ethtool -G`), `coalesce:rx-usecs|tx-usecs` (`ethtool -C`),
  `tunable:rx-copybreak` (`ethtool --set-tunable`, no link reset),
  `usb:power/control` and `pci:power/control` (the NIC's own sysfs node) and
  `usbcore:no_lpm` (usbcore's `quirks` parameter; it acts at the device's
  next enumeration, and a boot keeps it only from the kernel command line,
  `usbcore.quirks=<vid>:<pid>:k`). Never `ethtool -C` on a running r8152
  link (it restarts the MAC): such a change is a FAIL, not made; on an
  r8152 with no carrier it is made.

A value is changed only when it differs from the standard. Settled and open
values are set (an open one is the standard's value until its measurement
decides); a value with status `report`, or of another profile, is never
set; the entry's driver and its other values (its link) are
printed as INFO when they differ and left alone: run the checker for the
whole verdict. A `--no-dante` name that is no wired NIC of the PC (a typo, a
renamed USB NIC) fails the run before anything is set.

Every change prints its before value and, read back after it, its after
value. A pause set on a NIC with no carrier ("Link detected: no", read before
the set: `ethtool -A` itself resets a live link) is stored
but `ethtool -a` shows the last link's pause until a link is up (ixgbe's
current_mode, camera-box#1577): a differing read-back there prints INFO
"applies at link up" and is no mismatch; with a link it stays strict. The
exit status is 1 when a read-back differs, a command fails (the
run stops there: nothing after it is changed), a value to set cannot be
read, its standard names several values (r8152's coalescing: 15 us on one
driver, 15000 ns on the other), it is a coalescing change on a running
r8152 link, a named interface or a Realtek chip has no entry to set from,
or a `--no-dante` name is no wired NIC; 2 when the standard cannot be read
or is given as a plain http:// URL; else 0.

`ethtool -A`, `-G`, `-C` and `--set-eee` can renegotiate or reset the link
(an atlantic NIC reset its link for ~8 s on a VLAN add and took its PC off
the network on an `ethtool -G`; `ethtool -C` restarts a running r8152's
MAC): `--dry-run` prints the plan, with that warning on each such change,
and changes nothing. The values of one option are set in one command (one
reset, not one a value). A real run needs root.

    python3 -I nic-standard-apply.py --standard PATH|URL [--profile normal|low_latency] [--all]
        [--no-dante IFACE ...] [--dry-run] [IFACE ...]

Fetch this file and `nic-standard-check.py` from the same tag into one
folder: the setter loads the checker from its own folder. `--standard` is
required (a pinned tag's copy). A URL must be https:// (only the scheme
given is checked: the checker's reader follows a redirect, and
raw.githubusercontent.com serves a tag's file without one). `--all` also
sets the entry values of NICs that are down; IFACEs limit the entry pass
to those interfaces (eee and pause hold for every wired NIC).
"""

import argparse
import importlib.util
import os
import subprocess
import sys
from dataclasses import dataclass
from typing import Callable, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))


def _load_checker():
    """The checker module (hyphenated file name, so by path)."""
    spec = importlib.util.spec_from_file_location("nic_standard_check", os.path.join(HERE, "nic-standard-check.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


nsc = _load_checker()

# The ethtool option and parameter that set each value.
ETHTOOL_SETS = {
    "ring:rx": ("-G", "rx"),
    "ring:tx": ("-G", "tx"),
    "coalesce:rx-usecs": ("-C", "rx-usecs"),
    "coalesce:tx-usecs": ("-C", "tx-usecs"),
    "tunable:rx-copybreak": ("--set-tunable", "rx-copybreak"),
    "feature:scatter-gather": ("-K", "sg"),
    "feature:tcp-segmentation-offload": ("-K", "tso"),
    "feature:generic-segmentation-offload": ("-K", "gso"),
    "feature:rx-checksumming": ("-K", "rx"),
    "feature:tx-checksumming": ("-K", "tx"),
    "feature:generic-receive-offload": ("-K", "gro"),
    "feature:rx-vlan-offload": ("-K", "rxvlan"),
    "feature:tx-vlan-offload": ("-K", "txvlan"),
}
# How each option's values are read back: ethtool's read option, the checker's
# parser of its output and what the read names after the NIC.
ETHTOOL_READS = {
    "-G": ("-g", "parse_ring", ()),
    "-C": ("-c", "parse_coalesce", ()),
    "-K": ("-k", "parse_features", ()),
    "--set-tunable": ("--get-tunable", "parse_tunable", ("rx-copybreak",)),
}
# The options that do not reset the link.
NO_LINK_RESET = ("-K", "--set-tunable")
POWER_KEYS = ("usb:power/control", "pci:power/control")
NO_LPM_KEY = "usbcore:no_lpm"
# Set by the every-NIC passes (eee, pause), not again from an entry: an
# entry's value for them expects only the rules' passing values.
RULE_KEYS = ("eee:status", "pause:rx", "pause:tx", "pause:autonegotiate")
LINK_RESET_NOTE = "may renegotiate or reset the link: pick the moment, read the link back"
# ethtool -C on a running r8152 link restarts its MAC (dstack #290): never
# from this tool, whatever the entry says.
R8152_COALESCE_NOTE = "never ethtool -C a running r8152 link: it restarts the MAC; not set"
# A pause set on a NIC with no carrier: ixgbe stores it (requested_mode) and
# `ethtool -a` reports current_mode, which takes it only at link up
# (camera-box#1577, 7.12.2026). Not a mismatch; the checker judges it later.
AT_LINK_UP_NOTE = "applies at link up: no carrier, ethtool -a shows the last link's pause until then"


class ApplyError(Exception):
    """A set command or a sysfs write failed: the run stops."""


@dataclass
class Change:
    """One value to set: `apply` sets it, `read_back` reads it again and
    gives (shown, verdict, note): DONE when it now holds, FAIL when not,
    INFO when only a link can show it (a pause without a carrier)."""

    iface: str
    key: str
    before: str
    target: str
    action: str
    apply: Callable[[], None]
    read_back: Callable[[], Tuple[str, str, str]]
    resets_link: bool


def held(ok):
    """A read-back's verdict and note: DONE when the value holds, else FAIL."""
    return ("DONE" if ok else "FAIL"), ""


# --------------------------------------------------------------- doing


def execute(args):
    """Runs a set command; any failure raises ApplyError (never ignored)."""
    try:
        r = subprocess.run(args, capture_output=True, text=True, timeout=30, check=False)
    except (OSError, subprocess.TimeoutExpired) as e:
        raise ApplyError(f"{' '.join(args)} did not run: {e}") from e
    if r.returncode != 0:
        raise ApplyError(f"{' '.join(args)} exited {r.returncode}: {r.stderr.strip()}")


def write_file(path, value):
    """Writes a sysfs value; a failure raises ApplyError."""
    try:
        with open(path, "w", encoding="utf-8") as f:
            f.write(value)
    except OSError as e:
        raise ApplyError(f"cannot write {value} to {path}: {e}") from e


def with_no_lpm(quirks, ident, on):
    """usbcore's `quirks` (`vid:pid:flags,...`) with the NO_LPM flag `k` of
    the USB device `ident` set (`on`) or cleared, every other entry kept."""
    items = [x.strip() for x in quirks.split(",") if x.strip()]
    out = []
    found = False
    for item in items:
        parts = item.split(":")
        if len(parts) == 3 and f"{parts[0]}:{parts[1]}".lower() == ident:
            found = True
            flags = parts[2].replace("k", "").replace("K", "") + ("k" if on else "")
            if flags:
                out.append(f"{parts[0]}:{parts[1]}:{flags}")
            continue
        out.append(item)
    if on and not found:
        out.append(f"{ident}:k")
    return ",".join(out)


# ------------------------------------------------------------ planning


class Plan:
    """What a run changes (`changes`), cannot do (`problems`, each a FAIL)
    and leaves alone on purpose (`notes`, INFO)."""

    def __init__(self):
        self.changes = []
        self.problems = []
        self.notes = []


def plan_eee(plan, rule, iface, sysfs):
    """EEE off on a wired NIC whose EEE reads enabled."""
    driver = nsc.nic_driver(iface, sysfs)

    def judge():
        return nsc.judge_eee_linux(rule, nsc.run(["ethtool", "--show-eee", iface], with_stderr=True), driver)

    row = judge()
    if row[0] == "PASS":
        return
    if row[3] == "(unreadable)":
        plan.problems.append(f"FAIL  {iface}  eee:status  unreadable: not set")
        return
    args = ["ethtool", "--set-eee", iface, "eee", "off"]

    def read_back():
        after = judge()
        return (after[3], *held(after[0] == "PASS"))

    plan.changes.append(
        Change(iface, "eee:status", row[3], "disabled", " ".join(args), lambda: execute(args), read_back, True)
    )


def _pause_shown(facts):
    return " ".join(f"{k} {facts.get('pause:' + k, '(absent)')}" for k in ("autonegotiate", "rx", "tx"))


def plan_pause(plan, rule, iface, no_dante, sysfs):
    """Pause off on a wired NIC whose pause fails the every-NIC rule; on a
    `--no-dante` NIC an autonegotiated pause is kept (INFO). Set with or
    without a carrier; on a NIC with no carrier before the set and still
    none at the read-back, a read value that differs is INFO
    (AT_LINK_UP_NOTE), never a mismatch."""
    driver = nsc.nic_driver(iface, sysfs)

    def read():
        text = nsc.run(["ethtool", "-a", iface], with_stderr=True)
        return nsc.parse_pause(text), nsc.judge_every_nic_linux(rule, text, driver)

    facts, rows = read()
    if iface in no_dante:
        rows = [nsc.no_dante_pause(rule, r, facts) for r in rows]
    if any(r[0] == "FAIL" and r[3] == "(unreadable)" for r in rows):
        plan.problems.append(f"FAIL  {iface}  pause  unreadable: not set")
        return
    if not any(r[0] == "FAIL" for r in rows):
        if any(r[0] == "INFO" for r in rows):
            plan.notes.append(f"INFO  {iface}  pause  kept: {_pause_shown(facts)} (no Dante leg: negotiated with the link partner)")
        return
    args = ["ethtool", "-A", iface, "autoneg", "off", "rx", "off", "tx", "off"]

    def no_carrier():
        return nsc.no_link(nsc.parse_link(nsc.run(["ethtool", iface])))

    # Read before the set: `ethtool -A` itself resets a live ixgbe/atlantic
    # link, so a carrier read only after it would excuse a real mismatch.
    down = no_carrier()

    def read_back():
        # The change targets off: every row must pass, on a --no-dante NIC
        # too (a negotiated pause after it is no success). INFO only for a
        # NIC down before the set and still down now. The link is read
        # first: a link up by then shows its pause (DONE or FAIL); only one
        # that comes up between the two reads can still read INFO.
        still_down = down and no_carrier()
        after, after_rows = read()
        if all(r[0] == "PASS" for r in after_rows):
            return _pause_shown(after), "DONE", ""
        if still_down and not any(r[3] == "(unreadable)" for r in after_rows):
            return _pause_shown(after), "INFO", AT_LINK_UP_NOTE
        return _pause_shown(after), "FAIL", ""

    plan.changes.append(
        Change(iface, "pause", _pause_shown(facts), "autonegotiate off rx off tx off", " ".join(args), lambda: execute(args), read_back, True)
    )


def _sysfs_setter(key, ids, target, iface, sysfs, quirks_path):
    """(action, apply, read) for a value set through sysfs, or None."""
    bus, ident = ids
    if key in POWER_KEYS and key == f"{bus}:power/control":
        path = nsc.power_node(iface, bus, sysfs)
        return f"write {target} to {path}", lambda: write_file(path, target), lambda: nsc._read(path)
    if key == NO_LPM_KEY and bus == "usb":

        def apply():
            write_file(quirks_path, with_no_lpm(nsc._read(quirks_path) or "", ident, target == "on"))

        def read():
            quirks = nsc._read(quirks_path)
            return None if quirks is None else nsc.parse_no_lpm(quirks, ident)[NO_LPM_KEY]

        return f"set the k flag of {ident} in {quirks_path} (acts at the next enumeration)", apply, read
    return None


def _ethtool_change(iface, option, items):
    """One command for every value of one ethtool option on a NIC (`-G rx
    4096 tx 256`): one link reset, not one a value. `items` are (param,
    target, spec, actual)."""
    args = ["ethtool", option, iface] + [x for param, target, _, _ in items for x in (param, target)]
    read_opt, parser, names = ETHTOOL_READS[option]
    parse = getattr(nsc, parser)

    def read_back():
        facts = parse(nsc.run(["ethtool", read_opt, iface, *names]))
        values = [(param, facts.get(spec["key"]), spec) for param, _, spec, _ in items]
        shown = " ".join(f"{param} {'(absent)' if v is None else v}" for param, v, _ in values)
        return (shown, *held(all(v is not None and nsc.holds(spec, v) for _, v, spec in values)))

    return Change(
        iface,
        ",".join(spec["key"] for _, _, spec, _ in items),
        " ".join(f"{param} {actual}" for param, _, _, actual in items),
        " ".join(f"{param} {target}" for param, target, _, _ in items),
        " ".join(args),
        lambda: execute(args),
        read_back,
        option not in NO_LINK_RESET,
    )


def fixed_features(iface):
    """The features the driver does not let anybody change (`[fixed]`)."""
    lines = nsc.run(["ethtool", "-k", iface]).splitlines()
    return {"feature:" + line.split(":", 1)[0].strip() for line in lines if line.rstrip().endswith("[fixed]")}


def plan_entry(plan, entry, iface, ids, facts, profile, sysfs, quirks_path):
    """Each settable value of the NIC's entry that differs (settled
    and open values of this profile; never a report value). A failing
    driver or firmware row and every value no tool here sets are printed as
    INFO when they differ."""
    for row in nsc.judge_driver(entry["driver"], facts):
        if row[0] == "FAIL":
            plan.notes.append(f"INFO  {iface}  {row[1]}  expected={row[2]}  actual={row[3]}  (not set by this tool)")
    by_option = {}
    features = []
    for spec in entry["values"]:
        key = spec["key"]
        if spec.get("status", "settled") == "report" or spec.get("profile", "normal") not in ("normal", profile):
            continue
        if key in RULE_KEYS or (key in nsc.LINK_STATE_KEYS and nsc.no_link(facts)):
            continue
        actual = facts.get(key)
        if key in ETHTOOL_SETS and ETHTOOL_SETS[key][0] == "-K" and actual is not None:
            features.append((ETHTOOL_SETS[key][1], nsc.as_list(spec["expected"])[0], spec, actual))
        if actual is None and spec.get("absent", "fail") == "pass":
            continue
        if actual is not None and nsc.holds(spec, actual):
            continue
        shown = "(absent)" if actual is None else actual
        expected = nsc.as_list(spec["expected"])
        sysfs_set = _sysfs_setter(key, ids, expected[0], iface, sysfs, quirks_path)
        if key not in ETHTOOL_SETS and sysfs_set is None:
            plan.notes.append(f"INFO  {iface}  {key}  expected={'|'.join(expected)}  actual={shown}  (not set by this tool)")
            continue
        if actual is None:
            plan.problems.append(f"FAIL  {iface}  {key}  unreadable: not set")
            continue
        if len(expected) > 1:
            plan.problems.append(f"FAIL  {iface}  {key}  expected={'|'.join(expected)}  actual={actual}  (several values: not set)")
            continue
        if key in ETHTOOL_SETS:
            option, param = ETHTOOL_SETS[key]
            if option == "-K" and key in fixed_features(iface):
                plan.problems.append(f"FAIL  {iface}  {key}  expected={expected[0]}  actual={actual}  (fixed by the driver: not set)")
                continue
            if option == "-C" and facts.get("driver") == "r8152" and not nsc.no_link(facts):
                plan.problems.append(f"FAIL  {iface}  {key}  expected={expected[0]}  actual={actual}  ({R8152_COALESCE_NOTE})")
                continue
            by_option.setdefault(option, []).append((param, expected[0], spec, actual))
            continue
        action, apply, read = sysfs_set

        def read_back(read=read, spec=spec):
            value = read()
            return ("(absent)" if value is None else value, *held(value is not None and nsc.holds(spec, value)))

        plan.changes.append(Change(iface, key, actual, expected[0], action, apply, read_back, False))
    if "-K" in by_option:
        fixed = fixed_features(iface)
        by_option["-K"] = [item for item in features if item[2]["key"] not in fixed]
    for option, items in by_option.items():
        plan.changes.append(_ethtool_change(iface, option, items))


def unknown_no_dante(no_dante, sysfs):
    """The --no-dante names that are no wired NIC of this PC."""
    wired = nsc.wired_nics(sysfs)
    return [iface for iface in no_dante if iface not in wired]


def make_plan(std, ifaces, include_down, no_dante, profile, sysfs, quirks_path):
    plan = Plan()
    for iface in nsc.wired_nics(sysfs):
        plan_eee(plan, std["eee"], iface, sysfs)
        plan_pause(plan, std["every_nic"], iface, no_dante, sysfs)
    named = bool(ifaces)
    for iface, ids, state, verdict, entry in nsc.realtek_plan(std, ifaces, include_down, sysfs):
        if verdict == "none":
            if named:
                plan.problems.append(f"FAIL  {iface}: no such Realtek NIC")
        elif verdict == "down":
            plan.notes.append(f"SKIP  {iface}  {ids[0]} {ids[1]} is {state}")
        elif verdict == "no-entry":
            plan.problems.append(f"FAIL  {iface}  {ids[0]} {ids[1]}: no standard for this Realtek chip on Linux, nothing set")
        else:
            facts = nsc.read_facts(iface, ids, sysfs, quirks_path)
            plan_entry(plan, entry, iface, ids, facts, profile, sysfs, quirks_path)
    return plan


# ------------------------------------------------------------------ run


def main(argv=None, sysfs=nsc.SYSFS_NET, quirks_path=nsc.USBCORE_QUIRKS):
    ap = argparse.ArgumentParser(description="Set this PC's NICs to dstack's NIC standard (Linux).")
    ap.add_argument("--standard", required=True, help="the standard's path or URL (a pinned tag's copy)")
    ap.add_argument("--profile", choices=nsc.PROFILES, default="normal")
    ap.add_argument("--all", action="store_true", help="also set the entry values of NICs that are down")
    ap.add_argument(
        "--no-dante",
        action="append",
        default=[],
        metavar="IFACE",
        help="a NIC with no Dante leg: an autonegotiated pause is kept (repeatable)",
    )
    ap.add_argument("--dry-run", action="store_true", help="print the plan, change nothing")
    ap.add_argument("ifaces", nargs="*")
    a = ap.parse_args(argv)
    if a.standard.startswith("http://"):
        print(f"FAIL  {a.standard}: a root setter reads its standard over https only")
        return 2
    try:
        std = nsc.load_standard(a.standard)
    except nsc.StandardError as e:
        print(f"FAIL  {e}")
        return 2
    print(f"nic-standard v{std['version']} ({a.standard}), profile {a.profile}{', dry run' if a.dry_run else ''}")
    # A --no-dante name that is no wired NIC (a typo, a USB NIC renamed by a
    # re-enumeration) would turn that NIC's negotiated pause off: nothing is
    # set then.
    unknown = unknown_no_dante(a.no_dante, sysfs)
    if unknown:
        for iface in unknown:
            print(f"FAIL  --no-dante {iface}: no such wired NIC; nothing set")
        return 1
    plan = make_plan(std, a.ifaces, a.all, set(a.no_dante), a.profile, sysfs, quirks_path)
    for line in plan.notes + plan.problems:
        print(line)
    for c in plan.changes:
        print(f"PLAN  {c.iface}  {c.key}  {c.before} -> {c.target}  ({c.action})")
        if c.resets_link:
            print(f"WARN  {c.iface}  {c.key}: {LINK_RESET_NOTE}")
    if a.dry_run:
        print(f"{len(plan.changes)} change(s) planned, {len(plan.problems)} FAIL")
        return 1 if plan.problems else 0
    done = mismatched = later = 0
    for c in plan.changes:
        print(f"SET   {c.iface}  {c.key}  before={c.before}  ({c.action})", flush=True)
        try:
            c.apply()
        except ApplyError as e:
            print(f"FAIL  {c.iface}  {c.key}: {e}; stopped, {len(plan.changes) - done - 1} change(s) left undone")
            return 1
        done += 1
        after, verdict, note = c.read_back()
        line = f"{verdict:<4}  {c.iface}  {c.key}  before={c.before}  after={after}  expected={c.target}"
        print(f"{line}  ({note})" if note else line)
        mismatched += verdict == "FAIL"
        later += verdict == "INFO"
    at_link_up = f", {later} applies at link up" if later else ""
    print(f"{done} change(s) made, {mismatched} not read back, {len(plan.problems)} FAIL{at_link_up}")
    return 1 if mismatched or plan.problems else 0


if __name__ == "__main__":
    sys.exit(main())
