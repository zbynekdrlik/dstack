# SPDX-License-Identifier: MIT OR Apache-2.0
"""What is set once. Each step has one question, `problems` (read only: the
lines of what is not as it should be), and one act, `act`. The check asks;
the dry run prints the answers; the set-up acts on them and asks again, so
no value stands in two places.
"""

import os
import re

import boot
from box import DSYNC_NAMES, Cpus, Failed, dsync, resource

APT_UNITS = ("unattended-upgrades.service", "apt-daily.timer", "apt-daily-upgrade.timer")
SLEEP_UNITS = ("sleep.target", "suspend.target", "hibernate.target", "hybrid-sleep.target")
TIME_UNITS = ("systemd-timesyncd.service", "chrony.service", "ntp.service", "time-sync-coordinator.service")
GRUB_ARGS = ("isolcpus=", "nohz_full=", "rcu_nocbs=", "irqaffinity=")


class Step:
    """`name`, `problems(system, settings)`, `act(system, settings)`."""

    def notes(self, system, settings):
        """What differs and no set-up can change: said, never a failure."""
        return []


def other_file(system, path, text):
    """Only what the check read: another set-up may have set the same there."""
    return [] if system.file_is(path, text) else [f"{path} is missing or not dante-box's own file"]


def unmasked(system, units):
    return [f"{u} is not masked" for u in units if not system.unit(u).masked]


def mask(system, units, *extra):
    todo = [u for u in units if not system.unit(u).masked]
    if todo:
        system.run("systemctl", "mask", *extra, *todo)


class Journal(Step):
    name = "journal"
    CONF = "/etc/systemd/journald.conf.d/50-dstack-box.conf"
    TEXT = """# dstack's dante-box: the journal stays on the disk over a restart, at most
# 1 GiB and 30 days.
[Journal]
Storage=persistent
SystemMaxUse=1G
MaxRetentionSec=30day
"""

    def problems(self, system, _):
        out = other_file(system, self.CONF, self.TEXT)
        if not system.exists("/var/log/journal"):
            out.append("the journal is not kept on the disk (1 GiB, 30 days)")
        if system.package("rsyslog") not in ("absent", "not-installed"):
            out.append("rsyslog writes every line a second time")
        return out

    def act(self, system, _):
        if not system.file_is(self.CONF, self.TEXT) or not system.exists("/var/log/journal"):
            system.put_file(self.CONF, self.TEXT)
            system.run("install", "-d", "-m", "2755", "-g", "systemd-journal", system.path("/var/log/journal"))
            system.run("systemctl", "restart", "systemd-journald.service")
        if system.package("rsyslog") not in ("absent", "not-installed"):
            system.run("apt-get", "purge", "-y", "rsyslog")


class Realtime(Step):
    """Ubuntu's PREEMPT_RT kernel as the saved default, the last three CPUs
    kept free for the program. The generic kernel stays in grub's menu, and
    every other kernel argument of the computer stays."""

    name = "realtime"
    PACKAGE = "linux-image-realtime"
    GRUB = "/etc/default/grub"
    GRUB_D = "/etc/default/grub.d"
    MENU = "/boot/grub/grub.cfg"
    ENV = "/boot/grub/grubenv"

    def newest(self, system):
        found = [m[1] for name in system.listdir("/boot") if (m := re.fullmatch(r"vmlinuz-(.+-realtime)", name))]
        # As `sort -V`: runs of digits are numbers.
        return max(found, key=lambda v: [(0, int(p), "") if p.isdigit() else (1, 0, p)
                                         for p in re.findall(r"\d+|\D+", v)], default=None)

    def grub_text(self, system, now):
        """/etc/default/grub with our two keys; its other lines byte for byte."""
        line = re.compile(r"\s*GRUB_CMDLINE_LINUX_DEFAULT=(['\"]?)([^'\"`$\\]*)\1\s*(#.*)?")
        theirs = ""
        for text in now.splitlines():
            if text.strip().startswith("GRUB_CMDLINE_LINUX_DEFAULT"):
                found = line.fullmatch(text)
                if not found:
                    raise Failed(f"{self.GRUB}: a GRUB_CMDLINE_LINUX_DEFAULT this set-up cannot read safely: {text.strip()}")
                theirs = found[2]
        args = " ".join([a for a in theirs.split() if not a.startswith(GRUB_ARGS)] + [Cpus.of(system).kernel_args])
        want = {"GRUB_DEFAULT": "GRUB_DEFAULT=saved", "GRUB_CMDLINE_LINUX_DEFAULT": f'GRUB_CMDLINE_LINUX_DEFAULT="{args}"'}
        out, placed = [], set()
        for line in now.splitlines():
            key = line.strip().partition("=")[0]
            if key not in want:
                out.append(line)
            elif key not in placed:
                out.append(want[key])
                placed.add(key)
            # A later line of the same key would win: dropped.
        out += [line for key, line in want.items() if key not in placed]
        return "\n".join(out) + "\n"

    def grub_now(self, system):
        text = system.read(self.GRUB)
        if text is None or os.path.islink(system.path(self.GRUB)):
            raise Failed(f"{self.GRUB} is no file: this set-up is for Ubuntu with grub")
        return text

    def overrides(self, system):
        """The files read after /etc/default/grub that set one of our keys
        anew (Ubuntu's cloud image has one); one that adds to the line stays."""
        anew = re.compile(r"^\s*(?:export\s+)?(GRUB_DEFAULT|GRUB_CMDLINE_LINUX_DEFAULT)=(?!.*\$\{?\1\b)", re.M)
        files = [f"{self.GRUB_D}/{name}" for name in system.listdir(self.GRUB_D) if name.endswith(".cfg")]
        return [(path, found[1]) for path in files if (found := anew.search(system.read(path) or ""))]

    def menu_holds(self, system, version):
        menu = system.read(self.MENU) or ""
        return (Cpus.of(system).kernel_args in menu and f"menuentry 'Ubuntu, with Linux {version}'" in menu
                and 'set default="${saved_entry}"' in menu)

    def saved(self, system):
        if not system.exists(self.ENV):
            return ""  # Asking grub-editenv would make the file.
        # Under an overlay grub-editenv cannot find the root's device: the file itself then.
        where = [system.path("/media/root-ro/boot/grub/grubenv")] if system.overlay_root() else []
        entries = [line.partition("=")[2] for line in system.run("grub-editenv", *where, "list").splitlines()
                   if line.startswith("saved_entry=")]
        return entries[-1] if entries else ""

    @staticmethod
    def entry(version):
        return f"Advanced options for Ubuntu>Ubuntu, with Linux {version}"

    def problems(self, system, _):
        out = []
        now = self.grub_now(system)
        if now != self.grub_text(system, now):
            out.append(f"CPUs {Cpus.of(system).free} are not kept free for the program ({self.GRUB})")
        version = self.newest(system)
        if system.package(self.PACKAGE) != "installed" or version is None:
            return out + [f"the real-time kernel is not installed ({self.PACKAGE})"]
        if not self.menu_holds(system, version):
            out.append("grub's menu lacks the real-time kernel or the free CPUs, or does not start the saved entry (update-grub)")
        if self.saved(system) != self.entry(version):
            out.append(f"grub does not start {version}")
        return out

    def act(self, system, _):
        if system.package(self.PACKAGE) != "installed":
            system.install(self.PACKAGE)
        version = self.newest(system)
        if version is None:
            raise Failed(f"{self.PACKAGE} is installed, yet /boot has no real-time kernel")
        now = self.grub_now(system)
        want = self.grub_text(system, now)
        if now != want:
            system.put_file(self.GRUB, want)
        if now != want or not self.menu_holds(system, version):
            system.run("update-grub")
            if not self.menu_holds(system, version):
                raise Failed("update-grub ran, yet grub's menu lacks the real-time kernel or the free CPUs: "
                             "look at it before a restart")
        if self.saved(system) != self.entry(version):
            system.run("grub-set-default", self.entry(version))

    def restart_due(self, system):
        """Whether the computer still runs without what is set up here."""
        running = system.run("uname", "-r").strip()
        return running != self.newest(system) or Cpus.of(system).kernel_args not in (system.read("/proc/cmdline") or "")


class Apt(Step):
    """The computer never gains a kernel or a package by itself."""

    name = "apt"
    CONF = "/etc/apt/apt.conf.d/20auto-upgrades"
    TEXT = """// dstack's dante-box: no unattended upgrades on a computer that carries sound.
APT::Periodic::Update-Package-Lists "0";
APT::Periodic::Unattended-Upgrade "0";
"""
    KERNELS = ("linux-generic*", "linux-image-generic*", "linux-headers-generic*", "linux-image-realtime*")

    def not_held(self, system):
        found = []
        for pattern in self.KERNELS:
            rc, out = system.status("dpkg-query", "-W", "-f", "${Package} ${Status}\n", pattern)
            if rc > 1:
                raise Failed(f"dpkg-query of the kernel's packages failed (exit {rc})")
            for line in out.splitlines() if rc == 0 else []:
                words = line.split()
                if len(words) == 4 and words[3] == "installed" and words[1] != "hold" and words[0] not in found:
                    found.append(words[0])
        return found

    def problems(self, system, _):
        out = other_file(system, self.CONF, self.TEXT)
        return out + [f"{p} is not held" for p in self.not_held(system)] + unmasked(system, APT_UNITS)

    def act(self, system, _):
        if not system.file_is(self.CONF, self.TEXT):
            system.put_file(self.CONF, self.TEXT)
        packages = self.not_held(system)
        if packages:
            system.run("apt-mark", "hold", *packages)
        mask(system, APT_UNITS)


class Sleep(Step):
    name = "sleep"

    def problems(self, system, _):
        return unmasked(system, SLEEP_UNITS)

    def act(self, system, _):
        mask(system, SLEEP_UNITS)


class Swap(Step):
    """Without swap an out-of-memory kill takes a service: as large as the
    memory, 2 to 8 GiB."""

    name = "swap"
    FILE = "/swapfile"

    def problems(self, system, _):
        if not self.active(system):
            return ["no swap is active"]
        lines = (system.read("/proc/swaps") or "").splitlines()
        ours = any(line.split()[0] == self.FILE for line in lines if line) and not self.in_fstab(system)
        return [f"{self.FILE} is not in /etc/fstab: no swap after a restart"] if ours else []

    @staticmethod
    def active(system):
        return len((system.read("/proc/swaps") or "").splitlines()) > 1

    def in_fstab(self, system):
        lines = (system.read("/etc/fstab") or "").splitlines()
        return any(line.split()[:3:2] == [self.FILE, "swap"] for line in lines)

    def act(self, system, _):
        full = system.path(self.FILE)
        if not os.path.lexists(full):
            total = re.search(r"^MemTotal:\s+(\d+) kB", system.read("/proc/meminfo") or "", re.M)
            if not total:
                raise Failed("the memory's size cannot be read (/proc/meminfo)")
            gib = min(8, max(2, -(-int(total[1]) // 1048576)))
            # Made under another name: a run that is cut short leaves no half swap file.
            part = f"{full}.new"
            if os.path.lexists(part):
                os.unlink(part)
            os.close(os.open(part, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600))
            system.run("fallocate", "-l", f"{gib}G", part)
            system.run("mkswap", part)
            os.replace(part, full)
        if os.path.islink(full) or os.stat(full).st_mode & 0o777 != 0o600:
            raise Failed(f"{self.FILE} is there and is no file of mode 600: look at it")
        if not self.active(system):
            system.run("swapon", full)
        fstab = system.read("/etc/fstab") or ""
        if not self.in_fstab(system):
            system.put_file("/etc/fstab", fstab + ("" if not fstab or fstab.endswith("\n") else "\n")
                            + f"{self.FILE} none swap sw 0 0\n")


class Clock(Step):
    """dsync is the computer's one time owner. It is never installed here."""

    name = "clock"
    TWICE = f"dsync is here twice ({', '.join(DSYNC_NAMES)}): its own set-up removes the old one"

    @staticmethod
    def twice(system):
        old = system.unit(DSYNC_NAMES[1])
        return dsync(system) == DSYNC_NAMES[0] and (old.enabled or old.running)

    def problems(self, system, _):
        out = []
        if system.run("timedatectl", "show", "--property=NTP", "--value").strip() != "no":
            out.append("timedatectl sets the time beside dsync")
        for unit in TIME_UNITS:
            state = system.unit(unit)
            if state.enabled or state.running:
                out.append(f"{unit} sets the time beside dsync")
        if self.twice(system):
            out.append(self.TWICE)
        name = dsync(system)
        if name is None or not enabled_and_active(system, name):
            out.append(f"dsync ({name or DSYNC_NAMES[0]}) is not enabled and running")
        return out

    def act(self, system, _):
        if system.run("timedatectl", "show", "--property=NTP", "--value").strip() != "no":
            system.run("timedatectl", "set-ntp", "false")
        for unit in TIME_UNITS:
            state = system.unit(unit)
            if state.enabled or state.running:
                system.run("systemctl", "disable", "--now", unit)
        name = dsync(system)
        if name is None:
            raise Failed("dsync is not installed")
        system.run("systemctl", "enable", "--now", name)


class Display(Step):
    """A screenless computer's graphics chip wakes at every poll of its
    outputs and holds CPU 0 for 0.4 to 2 ms: it is kept awake instead."""

    name = "display"
    RULE = "/etc/udev/rules.d/60-dstack-box-display.rules"
    TEXT = """# dstack's dante-box: the graphics chip never sleeps. Each wake reloads its
# firmware with preemption off (0.4 to 2 ms) on the Dante card's CPU.
ACTION=="add|bind", SUBSYSTEM=="pci", ATTR{class}=="0x03*", ATTR{power/control}="on"
"""
    PCI = "/sys/bus/pci/devices"

    def sleepy(self, system):
        return [d for d in system.listdir(self.PCI)
                if (system.read(f"{self.PCI}/{d}/class") or "").startswith("0x03")
                and (system.read(f"{self.PCI}/{d}/power/control") or "").strip() != "on"]

    def problems(self, system, _):
        out = other_file(system, self.RULE, self.TEXT)
        return out + (["the graphics chip may sleep: each wake holds CPU 0"] if self.sleepy(system) else [])

    def act(self, system, _):
        if not system.file_is(self.RULE, self.TEXT):
            system.put_file(self.RULE, self.TEXT)
        if self.sleepy(system):
            system.run("udevadm", "control", "--reload")
            system.run("udevadm", "trigger", "--settle", "--action=bind", "--subsystem-match=pci", "--attr-match=class=0x03*")


def enabled_and_active(system, unit):
    state = system.unit(unit)
    return state.enabled and state.active == "active"


def put_unit(system, unit, text):
    """Installs, enables and starts one of our oneshot units again."""
    path = f"/etc/systemd/system/{unit}"
    if not system.file_is(path, text):
        system.put_file(path, text)
        system.run("systemctl", "daemon-reload")
    system.run("systemctl", "enable", unit)
    rc, out = system.status("systemctl", "restart", unit)
    if rc != 0:
        raise Failed(f"{unit} did not start (journalctl -u {unit}): {out.strip()[-300:]}")


class MdnsCap(Step):
    """No program of this computer floods the Dante network with mDNS."""

    name = "mdns-cap"
    FILE = "/etc/dstack/dante-mdns-cap.nft"
    UNIT = "dstack-mdns-cap.service"
    TEXT = """# Installed by dstack's dante-box: this computer's own mDNS cap. After
# nftables.service, whose settings may begin with `flush ruleset`. Loading
# replaces its own table only; a stop leaves it.
[Unit]
Description=dstack: the cap on this computer's own mDNS
DefaultDependencies=no
Wants=network-pre.target
After=nftables.service
PartOf=nftables.service
Before=network-pre.target shutdown.target
Conflicts=shutdown.target

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/usr/sbin/nft -f /etc/dstack/dante-mdns-cap.nft
TimeoutStartSec=30

[Install]
WantedBy=multi-user.target
"""

    def rules(self, settings):
        text = resource("dante-mdns-cap.nft")
        if settings.second_nic is None:
            return text
        named, count = re.subn(r"(?m)^(\t\t)(udp dport 5353 )", rf'\1oifname "{settings.dante_nic}" \2', text)
        if count != 2:
            raise Failed("dante-mdns-cap.nft has not the two rules dante-box names the card in")
        return named

    def loaded(self, system, settings):
        rc, out = system.status("nft", "list", "table", "inet", "dstack_mdns_cap")
        rules = [line for line in out.splitlines() if "dport 5353" in line] if rc == 0 else []
        named = f'oifname "{settings.dante_nic}"'
        return len(rules) == 2 and all((named in r) == (settings.second_nic is not None) for r in rules)

    def problems(self, system, settings):
        out = other_file(system, self.FILE, self.rules(settings))
        out += other_file(system, f"/etc/systemd/system/{self.UNIT}", self.TEXT)
        if not enabled_and_active(system, self.UNIT):
            out.append(f"{self.UNIT} is not enabled and running")
        if not self.loaded(system, settings):
            out.append("this computer's own mDNS is not capped")
        return out

    def act(self, system, settings):
        if not system.exists("/usr/sbin/nft"):
            system.install("nftables")
        if not system.file_is(self.FILE, self.rules(settings)):
            system.put_file(self.FILE, self.rules(settings))
        put_unit(system, self.UNIT, self.TEXT)


class Boot(Step):
    """The program itself on the computer, and the unit that runs its `boot`."""

    name = "boot"
    UNIT = "dstack-box.service"
    OWN = ("__main__.py", "box.py", "steps.py", "boot.py")
    WITH = ("nic-standard.json", "nic-standard-check.py", "nic-standard-apply.py", "dante-mdns-cap.nft")

    def files(self):
        return {f"{boot.LIB}/{name}": resource(name) for name in self.OWN + self.WITH}

    def unit_text(self, settings):
        before = " ".join((*DSYNC_NAMES, *settings.programs))
        return f"""# Installed by dstack's dante-box: what does not survive a restart (the Dante
# card's packet priority, its traffic limit, the NIC standard, idle states),
# set and read back before the clock and the programs. They do not need it
# to succeed: a value that cannot be set is heard as late packets, not as
# silence. `dante-box check` says what is missing.
[Unit]
Description=dstack: this computer's settings for Dante sound
Documentation=https://github.com/zbynekdrlik/dstack/blob/main/docs/linux-box.md
After=systemd-udev-trigger.service
Before={before}

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/usr/bin/python3 -I -B {boot.LIB} boot
# It waits up to 30 s for the card, 20 s for its interrupts, 5 s for its threads.
TimeoutStartSec=120

[Install]
WantedBy=multi-user.target
"""

    def problems(self, system, settings):
        out = []
        if not all(system.file_is(path, text) for path, text in self.files().items()):
            out.append(f"this version of dante-box is not in {boot.LIB}")
        if not system.file_is(f"/etc/systemd/system/{self.UNIT}", self.unit_text(settings)) or not enabled_and_active(
                system, self.UNIT):
            out.append(f"{self.UNIT} does not set the values at every boot")
        balance = system.unit("irqbalance.service")
        if balance.load != "not-found" and not balance.masked:
            out.append("irqbalance may move the card's interrupts")
        return out + boot.problems(system, settings)

    def notes(self, system, settings):
        return boot.standard(system)[1]

    def act(self, system, settings):
        if not system.exists("/usr/sbin/ethtool"):
            system.install("ethtool")
        for path, text in self.files().items():
            if not system.file_is(path, text):
                system.put_file(path, text)
        if system.unit("irqbalance.service").load != "not-found":
            mask(system, ("irqbalance.service",), "--now")
        put_unit(system, self.UNIT, self.unit_text(settings))


STEPS = (Journal(), Realtime(), Apt(), Sleep(), Swap(), Clock(), Display(), MdnsCap(), Boot())
PTP_UNITS = ("ptp4l.service", "phc2sys.service", "statime.service")


def refuse(system, settings):
    """Why this computer is not touched at all, before any step: raises."""
    if system.overlay_root():
        raise Failed("the root is a read-only overlay: a change here is gone at the next boot. Start it writable first")
    for nic in filter(None, (settings.dante_nic, settings.second_nic)):
        if not system.exists(f"/sys/class/net/{nic}"):
            raise Failed(f"{nic} is no network card of this computer")
    if dsync(system) is None:
        raise Failed(f"dsync is not installed ({DSYNC_NAMES[0]}): it is the computer's one clock and comes from its own project")
    if Clock.twice(system):
        raise Failed(Clock.TWICE)
    for unit in PTP_UNITS:
        state = system.unit(unit)
        if state.enabled or state.running:
            raise Failed(f"{unit} is a second PTP program beside dsync: remove it first")
    for unit in settings.programs:
        if system.unit(unit).running:
            raise Failed(f"{unit} runs: stop it first, a card's change would be heard")
    if settings.program_group:
        boot.group_id(settings.program_group)
    Cpus.of(system)
    realtime = Realtime()
    realtime.grub_text(system, realtime.grub_now(system))
    for path, key in realtime.overrides(system):
        raise Failed(f"{path}: it sets {key} after {realtime.GRUB} and would take our value away. Move its value "
                     f"into {realtime.GRUB} and remove that line")
