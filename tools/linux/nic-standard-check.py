#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Checks a Linux PC's NICs against dstack's NIC standard (dstack #465).

The standard is `docs/nic-standard.json` (by path or URL; default: the file on
dstack's main branch, a project pins a tag's copy). For every NIC that is up
and has an entry (a Realtek chip's by its USB or PCI id, or any vendor's by its
kernel driver: atlantic, ixgbe, version 14; the id wins), it reads the driver
and the values with `ethtool` and sysfs and prints one line per value:

    PASS  rig0  ring:rx  expected=4096  actual=4096
    FAIL  rig0  pause:tx  expected=off  actual=on  (dstack #425)

PASS and FAIL judge a value; INFO prints a value the standard does not decide
yet (status `report`, or a driver version under an open question); SKIP is a
value of another profile or a NIC that is down. A Realtek NIC without an entry
FAILs (a new chip is measured and added first), as does a named interface that
is missing or neither Realtek nor driver-matched; another vendor's NIC without
an entry gets the every-NIC rules only. A NIC with no carrier ("Link detected:
no") gets no speed, duplex or read pause verdict: INFO "no link" (ixgbe's
`ethtool -a` shows the last link's pause until a link is up); every other
value, EEE included, is judged. Wireless NICs (a `wireless` or `phy80211`
node, or PCI class 0x0280, such as the Realtek WiFi 10ec:b852) are out.

First, whatever the vendor, it checks the standard's vendor-independent rule
`eee` on EVERY wired physical NIC, up or down, with or without an entry and
whatever IFACEs name (the owner, 20.11.2026: EEE enabled on any rig device is
a serious failure): `ethtool --show-eee` "enabled - active"/"- inactive" FAIL
(naming the NIC, its driver and the key), "disabled" and "not supported" pass.
Then, on the same NICs, the rule `every_nic` (songplayer#346, version 10):
`ethtool -a` RX and TX must read off ("not supported", ethtool's answer for a
driver without pause settings, passes). A key the NIC's own entry judges in
this run is left to the entry, so no NIC is reported twice for it.
The pause rule binds every NIC that carries a Dante leg (version 11,
ROZHODNUTÉ on camera-box#1577): a NIC named with `--no-dante IFACE` may
autonegotiate pause ("Autonegotiate: on" with RX or TX on reads INFO, here and
in its entry's own pause rows); a forced pause ("Autonegotiate: off") FAILs.

Exit 1 when anything FAILs, 2 when the standard cannot be read or is
malformed, else 0. It only reads: no `ethtool -s/-K/-G/-C/-A/--set-eee`.

    python3 -I nic-standard-check.py [--standard PATH|URL] [--profile normal|low_latency] [--all]
        [--no-dante IFACE ...] [IFACE ...]

`--profile low_latency` adds the values only the lowest-latency hosts need
(iemmixer gen3, dasio); `--all` also checks NICs that are down; IFACEs limit
the run to those interfaces. The judging (validate, holds, judge_value,
judge_driver) is the PowerShell checker's too, and works on Windows facts.
"""

import argparse
import json
import os
import re
import subprocess
import sys
import urllib.request

SCHEMA = "dstack-nic-standard/2"
DEFAULT_STANDARD = "https://raw.githubusercontent.com/zbynekdrlik/dstack/main/docs/nic-standard.json"
SYSFS_NET = "/sys/class/net"
USBCORE_QUIRKS = "/sys/module/usbcore/parameters/quirks"
REALTEK_USB = "0bda"
REALTEK_PCI = "10ec"
STATUSES = ("settled", "open", "report")
COMPARES = ("equals", "bits", "contains")
PROFILES = ("normal", "low_latency")
# A Linux entry may match any vendor's NIC by its kernel driver (version 14).
MATCH_KEYS = {"windows": ("hardware_id",), "linux": ("usb", "pci", "driver")}


class StandardError(Exception):
    """The standard file is missing, unreadable or malformed."""


# ------------------------------------------------------------ the standard


def as_list(expected):
    return expected if isinstance(expected, list) else [expected]


def _strings(value):
    """A non-empty list of non-empty strings."""
    return isinstance(value, list) and bool(value) and all(isinstance(x, str) and x for x in value)


def is_number(text):
    """A decimal number of at most 18 digits (ASCII only: no other digit
    characters, no sign, no space), so it always fits a 64-bit integer."""
    return isinstance(text, str) and re.fullmatch(r"[0-9]{1,18}", text) is not None


# The keys each object may hold: an unknown key is a typo, never ignored.
TOP_KEYS = {"schema", "version", "updated", "issue", "doc", "scope", "fields", "eee", "every_nic", "adapters"}
EEE_KEYS = {"name", "scope", "windows", "linux", "evidence"}
EEE_WINDOWS_KEYS = {"keywords", "off", "display_name", "display_off", "display_on"}
EEE_LINUX_KEYS = {"off"}
# The every-wired-NIC rule beside eee (songplayer#346, version 10): the same
# object and Windows part; its Linux part names the ethtool -a rows it judges.
EVERY_NIC_LINUX_KEYS = {"keys", "off"}
EVERY_NIC_LINUX_ROWS = ("pause:rx", "pause:tx")
ENTRY_KEYS = {"id", "chip", "covers", "os", "match", "driver", "values"}
DRIVER_KEYS = {"allowed", "modules", "bad", "status", "evidence", "plan", "firmware"}
ALLOWED_KEYS = {"file", "min_version", "evidence"}
BAD_KEYS = {"file", "version", "evidence"}
VALUE_KEYS = {"key", "name", "expected", "compare", "absent", "status", "profile", "evidence", "plan"}
# The driver's names per OS: Windows judges the driver file (each allowed
# file with its own minimum, #465), Linux the module.
DRIVER_NAMES = {"windows": "allowed", "linux": "modules"}


def _only(where, obj, allowed):
    unknown = sorted(set(obj) - allowed)
    if unknown:
        raise StandardError(f"{where}: unknown key(s) {', '.join(unknown)}")


def _text(where, obj, key, required=False):
    """A string field: absent unless required, else a non-empty string."""
    if key not in obj:
        if required:
            raise StandardError(f"{where}: no {key}")
        return
    if not isinstance(obj[key], str) or not obj[key]:
        raise StandardError(f"{where}: {key} must be a non-empty string")


def _allowed(eid, allowed):
    """Whether `allowed` is a non-empty list of allowed files: objects, each
    naming its file once (any case), with an optional minimum and evidence.
    A malformed item raises."""
    if not isinstance(allowed, list) or not allowed:
        return False
    seen = set()
    for item in allowed:
        if not isinstance(item, dict):
            return False
        _only(f"{eid}/allowed", item, ALLOWED_KEYS)
        _text(f"{eid}/allowed", item, "file", required=True)
        _text(f"{eid}/allowed", item, "min_version")
        _text(f"{eid}/allowed", item, "evidence")
        if item["file"].casefold() in seen:
            raise StandardError(f"{eid}: the allowed file {item['file']} is named twice")
        seen.add(item["file"].casefold())
    return True


def _validate_driver(eid, os_name, driver):
    if not isinstance(driver, dict):
        raise StandardError(f"{eid}: no driver")
    _only(f"{eid}/driver", driver, DRIVER_KEYS)
    _text(f"{eid}/driver", driver, "evidence", required=True)
    names = DRIVER_NAMES[os_name]
    other = DRIVER_NAMES["linux" if os_name == "windows" else "windows"]
    listed = driver.get(names)
    shaped = _allowed(eid, listed) if os_name == "windows" else _strings(listed)
    if not shaped or other in driver:
        raise StandardError(f"{eid}: a {os_name} driver names its {names} (and no {other})")
    for key in ("plan", "firmware"):
        _text(f"{eid}/driver", driver, key)
    if os_name == "windows" and "firmware" in driver:
        raise StandardError(f"{eid}: Windows has no firmware read; a firmware rule is Linux only")
    status = driver.get("status", "settled")
    if status not in ("settled", "open"):
        raise StandardError(f"{eid}: unknown driver status {status!r}")
    if status == "open" and "plan" not in driver:
        raise StandardError(f"{eid}: an open driver rule needs its plan")
    bads = driver.get("bad", [])
    if not isinstance(bads, list):
        raise StandardError(f"{eid}: bad must be a list")
    for bad in bads:
        if not isinstance(bad, dict):
            raise StandardError(f"{eid}: a bad driver is an object")
        _only(f"{eid}/bad", bad, BAD_KEYS)
        _text(f"{eid}/bad", bad, "evidence", required=True)
        _text(f"{eid}/bad", bad, "file")
        _text(f"{eid}/bad", bad, "version")
        if "file" not in bad and "version" not in bad:
            raise StandardError(f"{eid}: a bad driver names a file or a version")


def _validate_value(eid, v, keys):
    key = v.get("key") if isinstance(v, dict) else None
    where = f"{eid}/{key}"
    if not isinstance(key, str) or not key:
        raise StandardError(f"{where}: a value needs a key")
    _only(where, v, VALUE_KEYS)
    _text(where, v, "evidence", required=True)
    _text(where, v, "name")
    _text(where, v, "plan")
    if key.lower() in keys:
        raise StandardError(f"{where}: the key is repeated")
    keys.add(key.lower())
    status = v.get("status", "settled")
    if status not in STATUSES:
        raise StandardError(f"{where}: unknown status {status!r}")
    if v.get("compare", "equals") not in COMPARES:
        raise StandardError(f"{where}: unknown compare")
    if v.get("absent", "fail") not in ("fail", "pass"):
        raise StandardError(f"{where}: absent must be fail or pass")
    if v.get("profile", "normal") not in PROFILES:
        raise StandardError(f"{where}: unknown profile")
    expected = v.get("expected")
    if status == "report":
        if expected is not None:
            raise StandardError(f"{where}: a report value has no expected value")
        return
    if not (isinstance(expected, str) and expected) and not _strings(expected):
        raise StandardError(f"{where}: expected must be a string or a list of strings")
    if v.get("compare") == "bits" and not all(is_number(x) for x in as_list(expected)):
        raise StandardError(f"{where}: a bits value is a decimal number")
    if status == "open" and "plan" not in v:
        raise StandardError(f"{where}: an open value needs its plan")


def _validate_wired_rule(name, rule, linux_keys):
    """A vendor-independent rule (`eee`, `every_nic`): Windows keywords and
    display patterns, Linux passing states, and for `every_nic` the Linux
    rows it judges."""
    if not isinstance(rule, dict):
        raise StandardError(f"no {name} rule")
    _only(name, rule, EEE_KEYS)
    _text(name, rule, "evidence", required=True)
    _text(name, rule, "name")
    _text(name, rule, "scope")
    win, lin = rule.get("windows"), rule.get("linux")
    if not isinstance(win, dict) or not isinstance(lin, dict):
        raise StandardError(f"{name}: needs its windows and linux parts")
    _only(f"{name}/windows", win, EEE_WINDOWS_KEYS)
    _only(f"{name}/linux", lin, linux_keys)
    lists = [("windows", win, "keywords"), ("windows", win, "off")] + [("linux", lin, k) for k in sorted(linux_keys)]
    for part, obj, key in lists:
        if not _strings(obj.get(key)):
            raise StandardError(f"{name}/{part}: {key} must be a list of strings")
    for key in ("display_name", "display_off", "display_on"):
        _text(f"{name}/windows", win, key, required=True)
        try:
            re.compile(win[key])
        except re.error as e:
            raise StandardError(f"{name}/windows: {key} is no regular expression: {e}") from e
    return lin


def _validate_eee(rule):
    """The vendor-independent EEE rule: Windows keywords and display
    patterns, Linux passing states (dstack #465, owner 20.11.2026)."""
    _validate_wired_rule("eee", rule, EEE_LINUX_KEYS)


def _validate_every_nic(rule):
    """The every-wired-NIC rule (songplayer#346, dstack #465, version 10):
    the eee shape, plus the ethtool -a rows its Linux part judges, each a
    known one, once."""
    lin = _validate_wired_rule("every_nic", rule, EVERY_NIC_LINUX_KEYS)
    keys = lin["keys"]
    if any(k not in EVERY_NIC_LINUX_ROWS for k in keys) or len(set(keys)) != len(keys):
        raise StandardError(f"every_nic/linux: keys are {' and '.join(EVERY_NIC_LINUX_ROWS)}, each once")


def _within_every_nic(eid, os_name, v, rule):
    """An entry's value for a key of the every-NIC rule (the entry then
    judges that key on its NICs, the rule leaves it) expects only values the
    rule lets pass: an entry never overrides the owner's every-NIC rule."""
    keys = rule["windows"]["keywords"] if os_name == "windows" else rule["linux"]["keys"]
    off = rule["windows"]["off"] if os_name == "windows" else rule["linux"]["off"]
    if v["key"].casefold() not in {k.casefold() for k in keys} or v.get("status", "settled") == "report":
        return
    if v.get("compare", "equals") != "equals" or any(x.casefold() not in {o.casefold() for o in off} for x in as_list(v["expected"])):
        raise StandardError(f"{eid}/{v['key']}: an every_nic key expects only {'|'.join(off)}")


def validate(std):
    """Raises StandardError unless `std` is a well-formed standard: the
    checkers trust its shape, so a broken file stops the run (exit 2)
    instead of passing a PC by accident. Every rule is case-sensitive, as
    the PowerShell checker's `Test-NicStandard`."""
    if not isinstance(std, dict) or std.get("schema") != SCHEMA:
        raise StandardError(f"not a {SCHEMA} file")
    _only("the file", std, TOP_KEYS)
    if not isinstance(std.get("version"), int) or isinstance(std.get("version"), bool):
        raise StandardError("no integer version")
    _validate_eee(std.get("eee"))
    _validate_every_nic(std.get("every_nic"))
    if not isinstance(std.get("adapters"), list):
        raise StandardError("no adapters list")
    seen = set()
    for entry in std["adapters"]:
        eid = entry.get("id") if isinstance(entry, dict) else None
        if not isinstance(eid, str) or not eid or eid in seen:
            raise StandardError(f"adapter id missing or repeated: {eid!r}")
        seen.add(eid)
        _only(eid, entry, ENTRY_KEYS)
        os_name = entry.get("os")
        if os_name not in MATCH_KEYS:
            raise StandardError(f"{eid}: os must be windows or linux")
        match = entry.get("match")
        if not isinstance(match, dict) or not match or any(
            k not in MATCH_KEYS[os_name] or not _strings(ids) for k, ids in match.items()
        ):
            raise StandardError(f"{eid}: match needs {' or '.join(MATCH_KEYS[os_name])} id lists")
        _validate_driver(eid, os_name, entry.get("driver"))
        if not isinstance(entry.get("values"), list):
            raise StandardError(f"{eid}: no values list")
        keys = set()
        for v in entry["values"]:
            _validate_value(eid, v, keys)
            _within_every_nic(eid, os_name, v, std["every_nic"])
    return std


def load_standard(source):
    """The standard from a path or an http(s) URL, validated."""
    try:
        if re.match(r"https?://", source):
            with urllib.request.urlopen(source, timeout=20) as r:
                text = r.read().decode("utf-8")
        else:
            with open(source, encoding="utf-8") as f:
                text = f.read()
        std = json.loads(text)
    except (OSError, ValueError) as e:
        raise StandardError(f"cannot read the standard {source}: {e}") from e
    return validate(std)


def find_entry(std, os_name, bus, ident, driver=None):
    """The entry for a NIC (`bus` usb or pci, `ident` vendor:product in
    lowercase hex), else the one naming its kernel `driver`, or None."""
    entries = [e for e in std["adapters"] if e["os"] == os_name]
    for entry in entries:
        if ident in entry["match"].get(bus, []):
            return entry
    return next((e for e in entries if driver and driver in e["match"].get("driver", [])), None)


# ------------------------------------------------------- ethtool's output


def _colon_pairs(text):
    out = {}
    for line in text.splitlines():
        if ":" in line:
            k, v = line.split(":", 1)
            out[k.strip()] = v.strip()
    return out


def parse_driver_info(text):
    """`ethtool -i`: driver, version, firmware."""
    p = _colon_pairs(text)
    return {
        "driver": p.get("driver", ""),
        "driver:version": p.get("version", ""),
        "firmware": p.get("firmware-version", ""),
    }


def parse_features(text):
    """`ethtool -k`: every feature as `feature:<name>` -> on/off."""
    out = {}
    for line in text.splitlines():
        if ":" not in line or line.startswith("Features for"):
            continue
        k, v = line.split(":", 1)
        words = v.split()
        if words:
            out["feature:" + k.strip()] = words[0]
    return out


def parse_ring(text):
    """`ethtool -g`: the current RX and TX ring sizes (n/a dropped)."""
    out = {}
    current = False
    for line in text.splitlines():
        if line.startswith("Current hardware settings"):
            current = True
            continue
        if current and ":" in line:
            k, v = line.split(":", 1)
            k, v = k.strip(), v.strip()
            if k in ("RX", "TX") and v != "n/a":
                out["ring:" + k.lower()] = v
    return out


def parse_coalesce(text):
    """`ethtool -c`: the usecs values (n/a dropped)."""
    out = {}
    for k, v in _colon_pairs(text).items():
        if k in ("rx-usecs", "tx-usecs") and v != "n/a":
            out["coalesce:" + k] = v
    return out


def parse_tunable(text):
    """`ethtool --get-tunable`: its one `name: value` line."""
    return {"tunable:" + k: v for k, v in _colon_pairs(text).items()}


def parse_pause(text):
    """`ethtool -a`: autonegotiate, rx and tx pause."""
    p = _colon_pairs(text)
    names = {"Autonegotiate": "autonegotiate", "RX": "rx", "TX": "tx"}
    return {"pause:" + names[k]: v for k, v in p.items() if k in names}


def parse_eee(text):
    """`ethtool --show-eee`: the status as disabled, enabled or not supported
    ("enabled - inactive" is enabled: it applies once the partner offers it)."""
    m = re.search(r"EEE status:\s*(.+)", text)
    if not m:
        return {}
    status = m.group(1).strip()
    if status.startswith("enabled"):
        status = "enabled"
    return {"eee:status": status}


def parse_link(text):
    """`ethtool <iface>`: auto-negotiation, speed, duplex and whether a link
    is detected (`link:detected` yes/no: no carrier reads no), and the pause
    the NIC itself advertises (`pause:advertised`: `No`, `Symmetric`,
    `Transmit-only`, `Symmetric Receive-only`; dstack #465: on r8152 with
    auto-negotiation on, `ethtool -a` reports the negotiated result, so
    `pause:rx`/`pause:tx` read off while the NIC offers pause). The link
    partner's own line is not this."""
    p = _colon_pairs(text)
    out = {}
    for name, key in (
        ("Auto-negotiation", "link:autoneg"),
        ("Speed", "link:speed"),
        ("Duplex", "link:duplex"),
        ("Link detected", "link:detected"),
        ("Advertised pause frame use", "pause:advertised"),
    ):
        if name in p:
            out[key] = p[name]
    return out


def parse_no_lpm(quirks, ident):
    """Whether usbcore's `quirks` parameter (`vid:pid:flags,...`) gives the
    USB device `ident` the NO_LPM flag `k`: `usbcore:no_lpm` on/off."""
    for item in quirks.split(","):
        parts = item.strip().lower().split(":")
        if len(parts) == 3 and f"{parts[0]}:{parts[1]}" == ident and "k" in parts[2]:
            return {"usbcore:no_lpm": "on"}
    return {"usbcore:no_lpm": "off"}


# ------------------------------------------------------------- judging


def holds(spec, actual):
    """Whether `actual` (a string) holds the value `spec` asks for: equals
    and contains ignore case, bits takes decimal numbers."""
    compare = spec.get("compare", "equals")
    value = actual.strip()
    for want in as_list(spec["expected"]):
        if compare == "equals" and value.casefold() == want.casefold():
            return True
        if compare == "contains" and want.casefold() in value.casefold():
            return True
        if compare == "bits":
            if not is_number(value):
                return False
            if int(value) & int(want) == int(want):
                return True
    return False


def _lookup(facts, key):
    """A fact by key, its case ignored (registry keywords differ in case
    between drivers: `*PriorityVlanTag`, `*PriorityVLANTag`)."""
    if key in facts:
        return facts[key]
    folded = key.casefold()
    for k, v in facts.items():
        if k.casefold() == folded:
            return v
    return None


# The values a NIC has only with a link: without a carrier ethtool reads
# "Unknown!", so they get no verdict (camera-box's --all runs, 20.11.2026).
LINK_STATE_KEYS = ("link:speed", "link:duplex")
NO_LINK_NOTE = "no carrier: no speed or duplex verdict without a link; the driver and the other values are judged"
# Pause too is a live link's value: ixgbe reports hw->fc.current_mode, which
# takes a set pause only at link up (camera-box#1577, 7.12.2026).
NO_LINK_PAUSE_NOTE = "no carrier: ethtool -a shows the last link's pause; a set pause applies at link up, judged with a link"


def no_link(facts):
    """Whether ethtool read no link on the NIC ("Link detected: no")."""
    return (_lookup(facts, "link:detected") or "").strip().casefold() == "no"


def judge_value(spec, facts, profile):
    """One row (verdict, key, expected, actual, note) for a value."""
    key = spec["key"]
    status = spec.get("status", "settled")
    expected = "(no standard yet)" if status == "report" else "|".join(as_list(spec["expected"]))
    actual = _lookup(facts, key)
    shown = "(absent)" if actual is None else actual
    note = spec["evidence"]
    if spec.get("profile", "normal") != "normal" and spec["profile"] != profile:
        return ("SKIP", key, expected, shown, f"{spec['profile']} profile only")
    if key in LINK_STATE_KEYS and no_link(facts):
        return ("INFO", key, expected, "no link", NO_LINK_NOTE)
    if key in EVERY_NIC_LINUX_ROWS and actual is not None and no_link(facts):
        return ("INFO", key, expected, "no link", f"{NO_LINK_PAUSE_NOTE} (reads {actual})")
    if status == "report":
        return ("INFO", key, expected, shown, note)
    if status == "open":
        note = "open: " + spec["plan"]
    if actual is None:
        verdict = "PASS" if spec.get("absent", "fail") == "pass" else "FAIL"
        return (verdict, key, expected, shown, note)
    return ("PASS" if holds(spec, actual) else "FAIL", key, expected, actual, note)


def compare_versions(a, b):
    """-1, 0 or 1: dotted versions compared number by number, the shorter
    padded with zeros (10.79.20 equals 10.79.20.0)."""
    x = [int(n) for n in re.findall(r"\d+", a)]
    y = [int(n) for n in re.findall(r"\d+", b)]
    width = max(len(x), len(y))
    x += [0] * (width - len(x))
    y += [0] * (width - len(y))
    return (x > y) - (x < y)


def judge_driver(spec, facts):
    """The driver's rows: a bad driver, an allowed file or module, that
    file's own minimum version, the firmware."""
    rows = []
    name = facts.get("driver", "")
    version = facts.get("driver:version", "")
    files = spec.get("allowed", [])
    allowed = [a["file"] for a in files] or spec.get("modules") or []
    note = spec["evidence"]
    if spec.get("status") == "open":
        note = "open: " + spec["plan"]
    for bad in spec.get("bad", []):
        if bad.get("file", name).casefold() == name.casefold() and bad.get("version", version) == version:
            what = " ".join(filter(None, (bad.get("file"), bad.get("version"))))
            return [("FAIL", "driver", "not " + what, f"{name} {version}".strip(), bad["evidence"])]
    if name.casefold() not in [a.casefold() for a in allowed]:
        return [("FAIL", "driver", "|".join(allowed), name or "(none)", note)]
    rows.append(("PASS", "driver", "|".join(allowed), name, note))
    minimum = next((a.get("min_version") for a in files if a["file"].casefold() == name.casefold()), None)
    if minimum:
        ok = bool(version) and compare_versions(version, minimum) >= 0
        rows.append(("PASS" if ok else "FAIL", "driver:version", ">=" + minimum, version or "(none)", note))
    else:
        rows.append(("INFO", "driver:version", "(no standard yet)", version or "(none)", note))
    if "firmware" in spec:
        fw = facts.get("firmware", "")
        rows.append(("PASS" if fw == spec["firmware"] else "FAIL", "firmware", spec["firmware"], fw or "(none)", note))
    return rows


def check(entry, facts, profile):
    """Every row for one NIC against its entry."""
    rows = judge_driver(entry["driver"], facts)
    rows += [judge_value(v, facts, profile) for v in entry["values"]]
    return rows


# ------------------------------------------------ EEE on every wired NIC


def _eee_note(rule, driver):
    """A FAIL line names the NIC (its own column), its driver and the rule's
    evidence."""
    return f"driver {driver or '(unknown)'}; {rule['evidence']}"


# ethtool's own answer for a driver without EEE support (ixgbe): new ethtool
# over netlink, old over ioctl. Only this answer, and only with no status.
EEE_UNSUPPORTED = re.compile(
    r"^(netlink error|Cannot get EEE settings): Operation not supported", re.MULTILINE
)


def judge_eee_linux(rule, text, driver):
    """The EEE row of a Linux NIC from `ethtool --show-eee` (stdout and
    stderr together): "enabled - active" and "enabled - inactive" are
    enabled (the actual value shows which); ethtool's answer for a driver
    without EEE support is not supported; no answer is unreadable, a FAIL."""
    off = rule["linux"]["off"]
    m = re.search(r"EEE status:\s*(.+)", text)
    shown = m.group(1).strip() if m else None
    status = parse_eee(text).get("eee:status")
    if shown is None and EEE_UNSUPPORTED.search(text):
        shown = status = "not supported"
    expected = "|".join(off)
    note = _eee_note(rule, driver)
    if status is None:
        return ("FAIL", "eee:status", expected, "(unreadable)", note)
    ok = status.casefold() in [o.casefold() for o in off]
    return ("PASS" if ok else "FAIL", "eee:status", expected, shown, note)


def _display_verdict(win, value, display_value, off):
    """An unlisted keyword found by its display name (or a listed one with
    no registry value): its display value off passes, on fails; with no
    display value its value decides; else INFO."""
    if display_value and re.search(win["display_off"], display_value, re.IGNORECASE):
        return "PASS"
    if display_value and re.search(win["display_on"], display_value, re.IGNORECASE):
        return "FAIL"
    if not display_value and value.casefold() in off:
        return "PASS"
    return "INFO"


def judge_eee_windows(rule, props, driver):
    """The EEE rows of a Windows NIC from its advanced properties, each
    (keyword, value, display name, display value), the hidden ones (no
    display name) included. A listed keyword (any case) passes when its
    value is off. Another keyword whose display name matches is judged by
    its display value: off passes, on fails; with no display value its
    value decides; anything else (Realtek's EEEMaxSupportSpeed, a speed) is
    INFO. A NIC with no EEE keyword at all gives one INFO row: the
    driver's default holds and Windows shows no state for it."""
    win = rule["windows"]
    keywords = {k.casefold() for k in win["keywords"]}
    off = [o.casefold() for o in win["off"]]
    note = _eee_note(rule, driver)
    rows = []
    for keyword, value, display_name, display_value in props:
        value = "" if value is None else str(value).strip()
        display_value = (display_value or "").strip()
        shown = f"{value} ({display_value})" if display_value else value
        listed = keyword.casefold() in keywords
        if listed and value != "":
            rows.append(("PASS" if value.casefold() in off else "FAIL", keyword, "|".join(win["off"]), shown, note))
        elif (listed and display_value) or (
            not listed and display_name and re.search(win["display_name"], display_name, re.IGNORECASE)
        ):
            # A listed keyword with no registry value but a display value
            # (the driver's default shown) is judged as an unlisted one.
            rows.append((_display_verdict(win, value, display_value, off), keyword, "off", shown, note))
    if not rows:
        rows.append(("INFO", "eee", "(a keyword)", "(no EEE keyword)", "the driver's default holds, unread; " + note))
    return rows


# ------------------------------- flow control and power saving on every NIC


def judge_every_nic_windows(rule, props, driver, skip=()):
    """The every-wired-NIC rows of a Windows NIC (songplayer#346, dstack
    #465), from the same properties as the EEE rows. A listed keyword (any
    case) passes at a value in off and fails at another; one with no
    registry value goes by its display value, or is INFO "(no value)"
    without one; a listed keyword the driver does not offer passes as
    "(not offered)". Another keyword whose display name matches is judged
    by its display value, as in eee. A keyword in `skip` (casefolded: the
    ones the NIC's own entry judges) gets no row here, so a NIC is never
    reported twice for one keyword."""
    win = rule["windows"]
    keywords = {k.casefold() for k in win["keywords"]}
    off = [o.casefold() for o in win["off"]]
    expected = "|".join(win["off"])
    skip = {k.casefold() for k in skip}
    note = _eee_note(rule, driver)
    rows = []
    seen = set()
    for keyword, value, display_name, display_value in props:
        folded = keyword.casefold()
        if folded in skip:
            continue
        value = "" if value is None else str(value).strip()
        display_value = (display_value or "").strip()
        shown = f"{value} ({display_value})" if display_value else value
        if folded in keywords:
            seen.add(folded)
            if value != "":
                rows.append(("PASS" if value.casefold() in off else "FAIL", keyword, expected, shown, note))
            elif display_value:
                rows.append((_display_verdict(win, value, display_value, off), keyword, expected, shown, note))
            else:
                rows.append(("INFO", keyword, expected, "(no value)", "offered with no value: the driver's default holds, unread; " + note))
        elif display_name and re.search(win["display_name"], display_name, re.IGNORECASE):
            rows.append((_display_verdict(win, value, display_value, off), keyword, "off", shown, note))
    for keyword in win["keywords"]:
        if keyword.casefold() not in seen and keyword.casefold() not in skip:
            rows.append(("PASS", keyword, expected, "(not offered)", note))
    return rows


# ethtool's own answer for a driver without pause settings: new ethtool over
# netlink, old over ioctl.
PAUSE_UNSUPPORTED = re.compile(
    r"^(netlink error|Cannot get device pause settings): Operation not supported", re.MULTILINE
)


def judge_every_nic_linux(rule, text, driver, skip=(), linked=True):
    """The every-wired-NIC rows of a Linux NIC from `ethtool -a` (stdout and
    stderr together): each of the rule's keys (pause:rx, pause:tx) passes at
    a value in off; ethtool's answer for a driver without pause settings is
    "not supported"; no answer is unreadable, a FAIL. A key in `skip` (the
    NIC's own entry judges it) gets no row. Without a link (`linked` false)
    a value read is INFO "no link" (NO_LINK_PAUSE_NOTE)."""
    lin = rule["linux"]
    off = [o.casefold() for o in lin["off"]]
    expected = "|".join(lin["off"])
    note = _eee_note(rule, driver)
    facts = parse_pause(text)
    unsupported = not any(k in facts for k in lin["keys"]) and PAUSE_UNSUPPORTED.search(text) is not None
    rows = []
    for key in lin["keys"]:
        if key in skip:
            continue
        actual = "not supported" if unsupported else facts.get(key)
        if actual is None:
            rows.append(("FAIL", key, expected, "(unreadable)", note))
        elif not linked and not unsupported:
            rows.append(("INFO", key, expected, "no link", f"{NO_LINK_PAUSE_NOTE} (reads {actual})"))
        else:
            rows.append(("PASS" if actual.casefold() in off else "FAIL", key, expected, actual, note))
    return rows


NO_DANTE_NOTE = (
    "no Dante leg (--no-dante): a pause negotiated with the link partner is allowed there, "
    "a forced pause (Autonegotiate off) still fails"
)


def no_dante_pause(rule, row, facts):
    """A pause row of a NIC with no Dante leg (`--no-dante`, standard
    version 11): a FAIL of one of the rule's Linux keys whose value was read
    turns INFO when `ethtool -a` reads "Autonegotiate: on" (the link partner
    decides the pause, camera-box#1234). A forced pause (Autonegotiate off
    or unread), an unreadable value and every other row stay as they are."""
    verdict, key, expected, actual, _ = row
    if verdict != "FAIL" or key not in rule["linux"]["keys"] or actual.startswith("("):
        return row
    if (_lookup(facts, "pause:autonegotiate") or "").strip().casefold() != "on":
        return row
    return ("INFO", key, expected, actual, f"{NO_DANTE_NOTE}; {rule['evidence']}")


def format_row(iface, row):
    """One output line; the evidence or plan only where the reader acts on
    it (FAIL, INFO, SKIP), so a clean run stays short."""
    verdict, key, expected, actual, note = row
    line = f"{verdict:<4}  {iface}  {key}  expected={expected}  actual={actual}"
    return line if verdict == "PASS" else f"{line}  ({note})"


# ------------------------------------------------------------ this PC


def _read(path):
    try:
        with open(path, encoding="utf-8") as f:
            return f.read().strip()
    except OSError:
        return None


def nic_ids(iface, sysfs=SYSFS_NET):
    """(bus, vendor:product) of a NIC, or None for a virtual interface."""
    dev = os.path.join(sysfs, iface, "device")
    if not os.path.exists(dev):
        return None
    vendor = _read(os.path.join(dev, "vendor"))
    device = _read(os.path.join(dev, "device"))
    if vendor and device:
        return ("pci", f"{vendor.lower().replace('0x', '')}:{device.lower().replace('0x', '')}")
    usb = os.path.join(dev, "..")
    vendor = _read(os.path.join(usb, "idVendor"))
    product = _read(os.path.join(usb, "idProduct"))
    if vendor and product:
        return ("usb", f"{vendor.lower()}:{product.lower()}")
    return None


def run(args, with_stderr=False):
    """A read-only command's stdout ('' when it fails: its values then read
    as absent, which fails unless the standard allows it). `with_stderr`
    adds its stderr to the text (ethtool reports an unsupported EEE there)."""
    try:
        r = subprocess.run(args, capture_output=True, text=True, timeout=10, check=False)
    except (OSError, subprocess.TimeoutExpired) as e:
        print(f"INFO  {' '.join(args)} did not run: {e}", file=sys.stderr)
        return ""
    if with_stderr:
        return r.stdout + r.stderr
    if r.returncode != 0:
        print(f"INFO  {' '.join(args)} exited {r.returncode}: {r.stderr.strip()}", file=sys.stderr)
    return r.stdout


# PCI class 0x0280 ("network controller, other"): the WiFi cards' (RTL8852BE
# 10ec:b852, Intel's CNVi); every wired NIC in the fleet reads 0x020000.
PCI_CLASS_WIRELESS = "0x0280"


def is_wireless(iface, sysfs=SYSFS_NET):
    """Whether a NIC is wireless: its `wireless` or `phy80211` node (a
    cfg80211 or wext driver registers one), or its PCI class 0x0280, for a
    WiFi driver that registers neither (the dispatch's third test, #465)."""
    base = os.path.join(sysfs, iface)
    if os.path.exists(os.path.join(base, "wireless")) or os.path.exists(os.path.join(base, "phy80211")):
        return True
    pci_class = _read(os.path.join(base, "device", "class"))
    return pci_class is not None and pci_class.lower().startswith(PCI_CLASS_WIRELESS)


def wired_nics(sysfs=SYSFS_NET):
    """Every wired physical NIC: an interface with a device, no wireless
    one, of type 1 (Ethernet) where the type is readable."""
    out = []
    for iface in sorted(os.listdir(sysfs)):
        base = os.path.join(sysfs, iface)
        if not os.path.exists(os.path.join(base, "device")):
            continue
        if is_wireless(iface, sysfs):
            continue
        kind = _read(os.path.join(base, "type"))
        if kind is not None and kind != "1":
            continue
        out.append(iface)
    return out


def nic_driver(iface, sysfs=SYSFS_NET):
    """The kernel driver bound to the NIC's device (sysfs), or ''."""
    link = os.path.join(sysfs, iface, "device", "driver")
    return os.path.basename(os.path.realpath(link)) if os.path.exists(link) else ""


def check_eee(rule, sysfs=SYSFS_NET):
    """The EEE row of every wired NIC of this PC, up or down, any vendor."""
    return [
        (iface, judge_eee_linux(rule, run(["ethtool", "--show-eee", iface], with_stderr=True), nic_driver(iface, sysfs)))
        for iface in wired_nics(sysfs)
    ]


def entry_keys(entry, profile):
    """The keys (casefolded) an entry judges in this profile: its values
    with a verdict (not report, not another profile's). On Windows facts
    too. The every-NIC rule leaves these to the entry (one row per key)."""
    return {
        v["key"].casefold()
        for v in entry["values"]
        if v.get("status", "settled") != "report" and v.get("profile", "normal") in ("normal", profile)
    }


def realtek_plan(std, ifaces, include_down, sysfs=SYSFS_NET):
    """What the entry pass does with each interface (a Realtek NIC, or one
    an entry matches by its driver), decided once for it and for the
    every-NIC rule's skip sets: (iface, ids, state, verdict, entry), verdict
    `none` (neither: a FAIL when named), `down` (skipped), `entry` (judged
    with `entry`) or `no-entry` (a Realtek chip without one: a FAIL).
    `ifaces` are the named ones, else every interface."""
    named = bool(ifaces)
    plan = []
    for iface in ifaces or sorted(os.listdir(sysfs)):
        ids = nic_ids(iface, sysfs)
        # A Realtek WiFi (10ec:b852) is out of the wired scan.
        entry = None if ids is None else find_entry(std, "linux", *ids, nic_driver(iface, sysfs))
        realtek = ids is not None and ids[1].split(":")[0] in (REALTEK_USB, REALTEK_PCI)
        if not (realtek or entry) or is_wireless(iface, sysfs):
            plan.append((iface, ids, None, "none", None))
            continue
        state = _read(os.path.join(sysfs, iface, "operstate"))
        if state != "up" and not include_down and not named:
            plan.append((iface, ids, state, "down", None))
            continue
        plan.append((iface, ids, state, "entry" if entry else "no-entry", entry))
    return plan


def check_every_nic(rule, skip_by_iface, sysfs=SYSFS_NET, no_dante=()):
    """The every-NIC rows of every wired NIC of this PC, up or down, any
    vendor, but for the keys its own entry judges (`skip_by_iface`). A NIC
    in `no_dante` (no Dante leg) may autonegotiate pause (`no_dante_pause`);
    one with no carrier gets no verdict on a pause value it read."""
    out = []
    for iface in wired_nics(sysfs):
        skip = skip_by_iface.get(iface, set())
        # Nothing left to judge (the entry has every key): no ethtool read.
        if all(k.casefold() in skip for k in rule["linux"]["keys"]):
            continue
        text = run(["ethtool", "-a", iface], with_stderr=True)
        linked = not no_link(parse_link(run(["ethtool", iface])))
        for row in judge_every_nic_linux(rule, text, nic_driver(iface, sysfs), skip, linked):
            if iface in no_dante:
                row = no_dante_pause(rule, row, parse_pause(text))
            out.append((iface, row))
    return out


def power_node(iface, bus, sysfs=SYSFS_NET):
    """The NIC's own runtime-PM node: a USB NIC's is its USB device's (the
    interface's parent), a PCI NIC's its own (`device/..` would be the
    bridge). Never normalized: `device` is a symlink."""
    parts = ["device", ".."] if bus == "usb" else ["device"]
    return os.path.join(sysfs, iface, *parts, "power", "control")


def read_facts(iface, ids, sysfs=SYSFS_NET, quirks_path=USBCORE_QUIRKS):
    bus, ident = ids
    facts = {}
    facts.update(parse_driver_info(run(["ethtool", "-i", iface])))
    facts.update(parse_features(run(["ethtool", "-k", iface])))
    facts.update(parse_ring(run(["ethtool", "-g", iface])))
    facts.update(parse_coalesce(run(["ethtool", "-c", iface])))
    # Only asked of the driver whose entry has it: most others refuse.
    if facts.get("driver") == "r8152":
        facts.update(parse_tunable(run(["ethtool", "--get-tunable", iface, "rx-copybreak"])))
    facts.update(parse_pause(run(["ethtool", "-a", iface])))
    facts.update(parse_eee(run(["ethtool", "--show-eee", iface])))
    facts.update(parse_link(run(["ethtool", iface])))
    value = _read(power_node(iface, bus, sysfs))
    if value is not None:
        facts[f"{bus}:power/control"] = value
    if bus == "usb":
        quirks = _read(quirks_path)
        if quirks is not None:
            facts.update(parse_no_lpm(quirks, ident))
    return facts


def main(argv=None, sysfs=SYSFS_NET, quirks_path=USBCORE_QUIRKS):
    ap = argparse.ArgumentParser(description="Check this PC's NICs against dstack's NIC standard (read-only).")
    ap.add_argument("--standard", default=DEFAULT_STANDARD, help="the standard's path or URL")
    ap.add_argument("--profile", choices=PROFILES, default="normal")
    ap.add_argument("--all", action="store_true", help="also check NICs that are down")
    ap.add_argument(
        "--no-dante",
        action="append",
        default=[],
        metavar="IFACE",
        help="a NIC with no Dante leg: an autonegotiated pause reads INFO there (repeatable)",
    )
    ap.add_argument("ifaces", nargs="*")
    a = ap.parse_args(argv)
    try:
        std = load_standard(a.standard)
    except StandardError as e:
        print(f"FAIL  {e}")
        return 2
    print(f"nic-standard v{std['version']} ({a.standard}), profile {a.profile}")
    # EEE first: every wired NIC of the PC, whatever IFACEs name.
    print(f"--    every wired NIC: {std['eee'].get('name', 'EEE off')} (eee)")
    eee_rows = check_eee(std["eee"], sysfs)
    for iface, row in eee_rows:
        print(format_row(iface, row))
    eee_failed = sum(row[0] == "FAIL" for _, row in eee_rows)
    print(f"{len(eee_rows)} wired NIC(s) checked for EEE, {eee_failed} FAIL")
    # Flow control and power saving, the same NICs; a key the NIC's own
    # entry judges below is left to it.
    rule = std["every_nic"]
    print(f"--    every wired NIC: {rule.get('name', 'flow control and power saving off')} (every_nic)")
    wired = wired_nics(sysfs)
    for iface in a.no_dante:
        if iface not in wired:
            print(f"INFO  --no-dante {iface}: no such wired NIC")
    plan = realtek_plan(std, a.ifaces, a.all, sysfs)
    skip = {iface: entry_keys(entry, a.profile) for iface, _, _, verdict, entry in plan if verdict == "entry"}
    every_rows = check_every_nic(rule, skip, sysfs, set(a.no_dante))
    for iface, row in every_rows:
        print(format_row(iface, row))
    every_failed = sum(row[0] == "FAIL" for _, row in every_rows)
    print(f"{len(wired)} wired NIC(s) checked for flow control and power saving, {every_failed} FAIL")
    named = bool(a.ifaces)
    failed = checked = 0
    for iface, ids, state, verdict, entry in plan:
        if verdict == "none":
            if named:
                print(f"FAIL  {iface}: no such Realtek NIC")
                failed += 1
            continue
        if verdict == "down":
            print(f"SKIP  {iface}  {ids[0]} {ids[1]} is {state}")
            continue
        checked += 1
        if entry is None:
            print(f"FAIL  {iface}  {ids[0]} {ids[1]}: no standard for this Realtek chip on Linux")
            failed += 1
            continue
        print(f"--    {iface}  {entry['chip']} ({entry['id']})")
        facts = read_facts(iface, ids, sysfs, quirks_path)
        for row in check(entry, facts, a.profile):
            if iface in a.no_dante:
                row = no_dante_pause(rule, row, facts)
            print(format_row(iface, row))
            failed += row[0] == "FAIL"
    print(f"{checked} Realtek or driver-matched NIC(s) checked, {failed} FAIL")
    return 1 if failed or eee_failed or every_failed else 0


if __name__ == "__main__":
    sys.exit(main())
