# SPDX-License-Identifier: MIT OR Apache-2.0
"""What does not survive a restart: `dante-box boot` sets it at every boot.

Every value has one reader, `problems`, which the check, the set-up and the
boot run share. Measured on the first box (N100, r8169, 31.10. to 23.12.2026)
with a receiver's own latency records: docs/linux-box.md.
"""

import os
import re
import sys

from box import Cpus, Failed, resource_path

LIB = "/usr/local/lib/dstack/dante-box"
CPUIDLE = "/sys/devices/system/cpu"
WORKQUEUE = "/sys/devices/virtual/workqueue/cpumask"
WAKE = "/dev/cpu_dma_latency"
# Above dsync's 50 and every audio thread but a raised TX (docs/linux-box.md).
NAPI_PRIORITY = 60
SCHED_FIFO = 1
CORE = "0"
# The idle states that wake fast enough. Every other one is turned off, by
# name: their numbers differ from processor to processor.
SHALLOW = re.compile(r"POLL|C1(E|_ACPI)?")
# Tenths of a second: udev names the card, the kernel starts its threads,
# and its interrupts get their names when the network opens it.
WAIT_CARD, WAIT_THREADS, WAIT_IRQS = 300, 50, 200


# The longest line of the NIC standard's tool that is printed whole.
LINE = 160


def deep_states(system):
    """(path of `disable`, state's name) of each idle state that is too deep."""
    found = []
    for cpu in system.listdir(CPUIDLE):
        if not re.fullmatch(r"cpu\d+", cpu):
            continue
        for state in system.listdir(f"{CPUIDLE}/{cpu}/cpuidle"):
            at = f"{CPUIDLE}/{cpu}/cpuidle/{state}"
            name = (system.read(f"{at}/name") or "").strip()
            if name and not SHALLOW.fullmatch(name):
                found.append((f"{at}/disable", name))
    return found


def threads(system, nic):
    """The card's NAPI threads (`napi/<card>-<id>`)."""
    pids = []
    for pid in system.listdir("/proc"):
        if pid.isdigit() and re.fullmatch(rf"napi/{re.escape(nic)}-\d+", (system.read(f"/proc/{pid}/comm") or "").strip()):
            pids.append(pid)
    return pids


def irqs(system, nic):
    """The interrupts a line of /proc/interrupts names the card on."""
    found = []
    for line in (system.read("/proc/interrupts") or "").splitlines():
        words = line.split()
        if words and re.fullmatch(r"\d+:", words[0]):
            names = [w.rstrip(",") for w in words[1:]]
            if any(n == nic or n.startswith(f"{nic}-") for n in names):
                found.append(words[0][:-1])
    return found


def wake_mode(system):
    st = os.stat(system.path(WAKE))
    return st.st_gid, st.st_mode & 0o777


def group_id(name):
    import grp

    try:
        return grp.getgrnam(name).gr_gid
    except KeyError:
        raise Failed(f"program_group: the group {name} is not on this computer") from None


def nic_tool(system, tool, *args):
    """One of the NIC standard's two tools, of this version of dante-box."""
    return system.status(sys.executable, "-I", "-B", resource_path(tool), "--standard", resource_path("nic-standard.json"),
                         "--profile", "low_latency", *args)


def problems_kernel(system, settings):
    """The values that need no card."""
    out = []
    deep = sorted({name for path, name in deep_states(system) if (system.read(path) or "").strip() != "1"})
    if deep:
        out.append(f"CPU idle states {', '.join(deep)} are on: a packet waits for the processor to wake")
    mask = system.read(WORKQUEUE)
    want = Cpus.of(system).others_mask
    if mask is not None and int(mask.strip().replace(",", ""), 16) != want:
        out.append(f"kernel work may run on the free CPUs (mask {mask.strip()}, not {want:x})")
    if settings.program_group and system.exists(WAKE):
        gid = group_id(settings.program_group)
        if wake_mode(system) != (gid, 0o660):
            out.append(f"the group {settings.program_group} may not hold {WAKE}")
    return out


def problems_card(system, settings):
    """The Dante card's values."""
    nic = settings.dante_nic
    if not system.exists(f"/sys/class/net/{nic}"):
        return [f"{nic} is not there"]
    out = []
    threaded = (system.read(f"/sys/class/net/{nic}/threaded") or "").strip()
    if threaded != "1":
        out.append(f"{nic} has no packet threads (threaded {threaded or 'unknown'}, not 1)")
    pids = threads(system, nic)
    if threaded == "1" and not pids:
        out.append(f"{nic} has no NAPI thread")
    for pid in pids:
        # Fields 40 and 41 of /proc/<pid>/stat; those after the name start at 3.
        fields = (system.read(f"/proc/{pid}/stat") or "").rpartition(") ")[2].split()
        sched = (int(fields[38]), int(fields[37])) if len(fields) > 38 else None
        if sched != (SCHED_FIFO, NAPI_PRIORITY):
            out.append(f"{nic}'s NAPI thread {pid} is not SCHED_FIFO {NAPI_PRIORITY}")
        allowed = re.search(r"^Cpus_allowed_list:\s*(\S+)", system.read(f"/proc/{pid}/status") or "", re.M)
        if not allowed or allowed[1] != CORE:
            out.append(f"{nic}'s NAPI thread {pid} is not on CPU {CORE} alone")
    numbers = irqs(system, nic)
    if not numbers:
        out.append(f"no interrupt names {nic}")
    for irq in numbers:
        where = (system.read(f"/proc/irq/{irq}/smp_affinity_list") or "").strip()
        if where != CORE:
            out.append(f"{nic}'s interrupt {irq} runs on CPU {where or 'unknown'}, not {CORE} alone")
    if not shaped(system, nic):
        out.append(f"{nic} does not limit what is not Dante to 100 Mbit/s")
    return out


def shaped(system, nic):
    """Whether the limit `shape` sets is there: PTP free, all else 100 Mbit/s."""
    qdiscs = system.run("tc", "qdisc", "show", "dev", nic)
    filters = system.run("tc", "filter", "show", "dev", nic, "parent", "1:") if "prio 1:" in qdiscs else ""
    return all(re.search(p, qdiscs) for p in (r"qdisc prio 1: root\b", r"qdisc pfifo 10: parent 1:1 limit 1000p",
                                              r"qdisc tbf 20: parent 1:2 rate 100Mbit burst 3028b",
                                              r"qdisc tbf 30: parent 1:3 rate 100Mbit burst 3028b")) and all(
        len(re.findall(rf"match {port:08x}/0000ffff", filters)) == 1 for port in (319, 320))


def shape(system, nic):
    """Everything that is not Dante sound or PTP gets at most 100 Mbit/s.

    300 kB of TCP from the box queued in the switch and took audio to 650 us
    at a receiver. Dante sound goes past this queue (AF_PACKET, CAP_NET_RAW).
    The empty root first: a second run must not stack the filters.
    """
    def tc(*args):
        system.run("tc", *args)

    tc("qdisc", "replace", "dev", nic, "root", "noqueue")
    tc("qdisc", "replace", "dev", nic, "root", "handle", "1:", "prio", "bands", "3")
    tc("qdisc", "replace", "dev", nic, "parent", "1:1", "handle", "10:", "pfifo", "limit", "1000")
    for band, handle in (("1:2", "20:"), ("1:3", "30:")):
        tc("qdisc", "replace", "dev", nic, "parent", band, "handle", handle, "tbf", "rate", "100mbit", "burst", "3028",
           "limit", "100000")
    for port in ("319", "320"):
        tc("filter", "add", "dev", nic, "parent", "1:", "protocol", "ip", "prio", "1", "u32", "match", "ip", "protocol",
           "17", "0xff", "match", "ip", "dport", port, "0xffff", "flowid", "1:1")


def standard(system):
    """The NIC standard's checker on every wired card: (what fails, notes).

    A card's firmware comes with the kernel and its chip's revision: no
    set-up can change it, so another one than the standard's is a note.
    """
    rc, out = nic_tool(system, "nic-standard-check.py", "--all")
    lines = [line.split() for line in out.splitlines() if line.startswith("FAIL")]
    if rc != 0 and not lines:
        return [f"the NIC standard's checker failed (exit {rc}): {out.strip()[-300:]}"], []
    said = [(words[2:3] == ["firmware"], f"NIC standard: {' '.join(words)}") for words in lines]
    return [text for firmware, text in said if not firmware], [text for firmware, text in said if firmware]


def problems(system, settings):
    """Every value that is not as it should be; one that cannot be read is
    one of them and hides no other."""
    out = []
    for part in (lambda: problems_kernel(system, settings), lambda: problems_card(system, settings), lambda: standard(system)[0]):
        try:
            out += part()
        except Failed as e:
            out.append(str(e))
    return out


def wait(system, tenths, ready):
    for _ in range(tenths):
        if ready():
            return True
        system.sleep(0.1)
    return bool(ready())


def set_idle(system):
    for path, _ in deep_states(system):
        system.write_node(path, "1")


def set_workqueue(system):
    if system.exists(WORKQUEUE):
        system.write_node(WORKQUEUE, f"{Cpus.of(system).others_mask:x}")


def set_wake(system, settings):
    if settings.program_group and system.exists(WAKE):
        os.chown(system.path(WAKE), -1, group_id(settings.program_group))
        os.chmod(system.path(WAKE), 0o660)


def set_standard(system):
    rc, out = nic_tool(system, "nic-standard-apply.py", "--all")
    # A line's evidence is in the standard: here it would hide the line.
    for line in out.rstrip().splitlines():
        print(line if len(line) <= LINE else f"{line[:LINE - 2].rstrip()} …")
    if rc != 0:
        raise Failed("the NIC standard could not be set whole (above)")


def set_threads(system, nic):
    system.write_node(f"/sys/class/net/{nic}/threaded", "1")
    if not wait(system, WAIT_THREADS, lambda: threads(system, nic)):
        raise Failed(f"{nic} has no NAPI thread {WAIT_THREADS // 10} s after they were turned on")
    for pid in threads(system, nic):
        system.run("chrt", "-f", "-p", str(NAPI_PRIORITY), pid)
        system.run("taskset", "-p", "-c", CORE, pid)


def set_irqs(system, nic):
    for irq in irqs(system, nic):
        system.write_node(f"/proc/irq/{irq}/smp_affinity_list", CORE)


def boot(system, settings):
    """Sets every value, then reads each back: the lines of what is left.

    One that cannot be set does not stop the others: a card the standard has
    no entry for must not cost the computer its packet priority.
    """
    nic = settings.dante_nic

    def attempt(*acts):
        said = []
        for act, *args in acts:
            try:
                act(system, *args)
            except Failed as e:
                said.append(str(e))
            except OSError as e:
                said.append(f"{e.filename}: {e.strerror}")
        return said

    left = attempt((set_idle,), (set_workqueue,), (set_wake, settings))
    if not wait(system, WAIT_CARD, lambda: system.exists(f"/sys/class/net/{nic}")):
        return left + [f"{nic} did not appear within {WAIT_CARD // 10} s"]
    # The network opens the card some seconds later, and an open may reset
    # what was set before it.
    wait(system, WAIT_IRQS, lambda: irqs(system, nic))
    # The priority first: a command of the standard may take long. Its ring
    # or coalescing change restarts the card: then the priority once more.
    card = ((set_threads, nic), (set_irqs, nic), (shape, nic))
    lost = attempt(*card)
    left += attempt((set_standard,))
    try:
        lost = lost or problems_card(system, settings)
    except Failed as e:
        lost = [str(e)]
    if lost:
        lost = attempt(*card)
    left += lost
    return left + [p for p in problems(system, settings) if p not in left]
