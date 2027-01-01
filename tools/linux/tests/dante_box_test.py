# SPDX-License-Identifier: MIT OR Apache-2.0
"""dante-box on a fake computer (dstack #741): a folder for its files, and a
small model of systemd, dpkg, grub, tc and nft behind `System.status`.

    python3 -m unittest tools/linux/tests/dante_box_test.py
"""

import contextlib
import grp
import importlib.util
import io
import os
import re
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
BOX = os.path.join(HERE, "..", "dante-box")
sys.path.insert(0, BOX)
sys.dont_write_bytecode = True

import boot  # noqa: E402
import steps  # noqa: E402
from box import Cpus, Settings, SettingsError, System  # noqa: E402

spec = importlib.util.spec_from_file_location("dante_box_main", os.path.join(BOX, "__main__.py"))
dante_box = importlib.util.module_from_spec(spec)
spec.loader.exec_module(dante_box)

NIC, SECOND = "enp1s0", "enp2s0"
GROUP = grp.getgrgid(os.getgid()).gr_name
KERNEL = "7.0.0-14-realtime"
ARGS = "isolcpus=domain,managed_irq,1-3 nohz_full=1-3 rcu_nocbs=1-3 irqaffinity=0"
GRUB = 'GRUB_DEFAULT=0\nGRUB_TIMEOUT=0\n# a note\nGRUB_CMDLINE_LINUX_DEFAULT="quiet splash"\nGRUB_CMDLINE_LINUX=""\n'


class Fake(System):
    """A fresh Ubuntu on four CPUs, dsync installed, two network cards."""

    def __init__(self, root):
        super().__init__(root)
        self.slept, self.after = 0, {}
        self.ran, self.root_user, self.cpus = [], True, 4
        self.units = {
            "dsync.service": ["loaded", "disabled", "inactive"],
            "systemd-timesyncd.service": ["loaded", "enabled", "active"],
            "irqbalance.service": ["loaded", "enabled", "active"],
            "iem-engine.service": ["loaded", "enabled", "inactive"],
        }
        self.packages = {"rsyslog": "install ok installed", "linux-generic": "install ok installed"}
        self.ntp, self.saved, self.kernel = "yes", "0", "7.0.0-14-generic"
        self.qdisc, self.filters, self.table, self.nic_fails = "", [], None, ["FAIL  enp1s0  eee  expected=off actual=on"]
        self.boot_error = None
        for path, text in {
            "/etc/default/grub": GRUB,
            "/etc/fstab": "UUID=1 / ext4 defaults 0 1",
            "/proc/swaps": "Filename Type Size Used Priority\n",
            "/proc/meminfo": "MemTotal:       16123456 kB\n",
            "/proc/cmdline": "quiet splash\n",
            "/proc/self/mountinfo": "22 1 8:2 / / rw - ext4 /dev/sda2 rw\n",
            "/proc/interrupts": f"  CPU0 CPU1\n 9: 1 2 IO-APIC acpi\n 125: 4 5 PCI-MSI {NIC}\n 126: 4 5 PCI-MSI {SECOND}\n",
            "/proc/irq/125/smp_affinity_list": "0-3\n",
            "/proc/irq/126/smp_affinity_list": "0-3\n",
            f"/sys/class/net/{NIC}/threaded": "0\n",
            f"/sys/class/net/{SECOND}/threaded": "0\n",
            "/sys/devices/virtual/workqueue/cpumask": "f\n",
            "/sys/bus/pci/devices/0000:00:02.0/class": "0x030000\n",
            "/sys/bus/pci/devices/0000:00:02.0/power/control": "auto\n",
            "/sys/bus/pci/devices/0000:01:00.0/class": "0x020000\n",
            "/sys/bus/pci/devices/0000:01:00.0/power/control": "auto\n",
            "/dev/cpu_dma_latency": "",
            "/boot/vmlinuz-7.0.0-14-generic": "",
        }.items():
            self.plant(path, text)
        for cpu in range(4):
            for n, name in enumerate(("POLL", "C1E", "C6", "C8", "C10")):
                self.plant(f"/sys/devices/system/cpu/cpu{cpu}/cpuidle/state{n}/name", name + "\n")
                self.plant(f"/sys/devices/system/cpu/cpu{cpu}/cpuidle/state{n}/disable", "0\n")
        os.chmod(self.path("/dev/cpu_dma_latency"), 0o600)

    def plant(self, path, text):
        os.makedirs(os.path.dirname(self.path(path)), exist_ok=True)
        with open(self.path(path), "w", encoding="utf-8") as f:
            f.write(text)

    def is_root(self):
        return self.root_user

    def sleep(self, seconds):
        self.slept += 1
        for path, text in self.after.pop(self.slept, {}).items():
            self.plant(path, text)

    def write_node(self, path, value):
        super().write_node(path, value + "\n")
        if path == f"/sys/class/net/{NIC}/threaded":
            self.plant("/proc/77/comm", f"napi/{NIC}-8193\n")
            self.plant("/proc/78/comm", f"napi/{NIC}x-8193\n")
            self.thread("0 0", "0-3")

    def thread(self, sched, cpus):
        prio, policy = sched.split()
        self.plant("/proc/77/stat", f"77 (napi/{NIC}-8193) " + "S " + "0 " * 36 + f"{prio} {policy} 0\n")
        self.plant("/proc/77/status", f"Name:\tnapi\nCpus_allowed_list:\t{cpus}\n")

    def status(self, *argv):
        self.ran.append(" ".join(argv))
        return self.answer(list(argv))

    def answer(self, a):
        name = os.path.basename(a[0])
        if a[0] == sys.executable:
            return self.nic_tool(a)
        return getattr(self, name.replace("-", "_") + "_")(a[1:])

    def nic_tool(self, a):
        if a[3].endswith("nic-standard-apply.py"):
            self.nic_fails = [f for f in self.nic_fails if "firmware" in f]
            return 0, "1 change(s) made"
        return (1, "\n".join(self.nic_fails)) if self.nic_fails else (0, "OK")

    def systemctl_(self, a):
        verb, names = a[0], [w for w in a[1:] if not w.startswith("-")]
        for n in names:
            u = self.units.setdefault(n, ["not-found", "", "inactive"])
            if n.startswith("dstack-") and self.exists(f"/etc/systemd/system/{n}") and u[0] == "not-found":
                u[:] = ["loaded", "disabled", "inactive"]
            if verb == "show":
                return 0, f"LoadState={u[0]}\nUnitFileState={u[1]}\nActiveState={u[2]}\n"
            if verb == "mask":
                u[:] = ["masked", "masked", "inactive" if "--now" in a else u[2]]
            if verb == "disable":
                u[1:] = ["disabled", "inactive"]
            if verb == "enable":
                u[1:] = ["enabled", "active" if "--now" in a else u[2]]
            if verb == "restart":
                u[2] = "active"
                if n == "dstack-mdns-cap.service":
                    self.table = self.read("/etc/dstack/dante-mdns-cap.nft")
                if n == "dstack-box.service":
                    self.left = boot.boot(self, self.settings)
                    if self.left:
                        u[2] = "failed"
                        return 1, "\n".join(self.left)
        return 0, ""

    def dpkg_query_(self, a):
        pattern = a[-1].replace("*", ".*")
        hits = [(p, s) for p, s in self.packages.items() if re.fullmatch(pattern, p)]
        if not hits:
            return 1, "no packages"
        return 0, "".join((f"{p} {s}\n" if "Package" in a[2] else s) for p, s in hits)

    def apt_get_(self, a):
        package = a[-1]
        if a[0] == "install":
            self.packages[package] = "install ok installed"
            if package == "linux-image-realtime":
                for version in ("7.0.0-9-realtime", KERNEL):
                    self.plant(f"/boot/vmlinuz-{version}", "")
            if package == "ethtool":
                self.plant("/usr/sbin/ethtool", "")
            if package == "nftables":
                self.plant("/usr/sbin/nft", "")
        if a[0] == "purge":
            del self.packages[package]
        return 0, ""

    def apt_mark_(self, a):
        for p in a[1:]:
            self.packages[p] = "hold ok installed"
        return 0, ""

    def install_(self, a):
        self.made = a
        os.makedirs(a[-1], exist_ok=True)
        return 0, ""

    def update_grub_(self, _):
        line = re.search(r'GRUB_CMDLINE_LINUX_DEFAULT="(.*)"', self.read("/etc/default/grub"))[1]
        self.plant("/boot/grub/grub.cfg", "".join(
            f"menuentry 'Ubuntu, with Linux {k[8:]}' {{ linux {line} }}\n" for k in self.listdir("/boot") if k != "grub")
            + ('set default="${saved_entry}"\n' if "GRUB_DEFAULT=saved" in self.read("/etc/default/grub") else ""))
        return 0, ""

    def grub_editenv_(self, _):
        return 0, f"saved_entry={self.saved}\n"

    def grub_set_default_(self, a):
        self.plant("/boot/grub/grubenv", "")
        self.saved = a[0]
        return 0, ""

    def nproc_(self, _):
        return 0, f"{self.cpus}\n"

    def uname_(self, _):
        return 0, self.kernel + "\n"

    def timedatectl_(self, a):
        if a[0] == "set-ntp":
            self.ntp = "no"
        return 0, self.ntp + "\n"

    def fallocate_(self, a):
        self.swap_size = a[1]
        return 0, ""

    def mkswap_(self, _):
        return 0, ""

    def swapon_(self, a):
        name = a[0].removeprefix(self.root.rstrip("/"))
        self.plant("/proc/swaps", self.read("/proc/swaps") + f"{name} file 1 0 -2\n")
        return 0, ""

    def udevadm_(self, a):
        if a[0] == "trigger":
            self.plant("/sys/bus/pci/devices/0000:00:02.0/power/control", "on\n")
        return 0, ""

    def chrt_(self, a):
        self.sched = f"{a[2]} 1"
        self.thread(self.sched, "0-3")
        return 0, ""

    def taskset_(self, a):
        self.thread(self.sched, a[2])
        return 0, ""

    def nft_(self, _):
        return (0, self.table) if self.table else (1, "No such file or directory")

    def tc_(self, a):
        if a[1] == "show":
            return 0, self.qdisc if a[0] == "qdisc" else "".join(self.filters)
        if a[0] == "filter":
            self.filters.append(f"  match {int(a[a.index('dport') + 1]):08x}/0000ffff at 20\n")
        elif "noqueue" in a:
            self.qdisc, self.filters = "qdisc noqueue 0: root refcnt 2\n", []
        elif "prio" in a:
            self.qdisc = "qdisc prio 1: root refcnt 2 bands 3\n"
        else:
            parent, handle = a[a.index("parent") + 1], a[a.index("handle") + 1]
            kind = a[a.index(handle) + 1]
            self.qdisc += f"qdisc {kind} {handle} parent {parent} " + (f"rate 100Mbit burst {a[a.index('burst') + 1]}b\n" if kind == "tbf" else f"limit {a[-1]}p\n")
        return 0, ""


class BoxTest(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.pc = Fake(folder.name)
        self.settle(second=False)

    def settle(self, second, extra=""):
        text = f'dante_nic = "{NIC}"\nprogram_group = "{GROUP}"\nprograms = ["iem-engine.service"]\n' + extra
        if second:
            text += f'second_nic = "{SECOND}"\n'
        self.pc.plant("/etc/dstack/box.toml", text)
        self.pc.settings = Settings.parse(text)

    def cli(self, *argv):
        """(exit status, what it printed)"""
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            rc = dante_box.main(list(argv), self.pc)
        return rc, out.getvalue()

    def tree(self):
        found = {}
        for folder, _, names in os.walk(self.pc.root):
            for name in names:
                path = os.path.join(folder, name)
                with open(path, encoding="utf-8") as f:
                    found[path] = (os.stat(path).st_mode, f.read())
        return found

    def test_a_fresh_computer_is_set_up_and_a_second_run_changes_nothing(self):
        rc, out = self.cli("setup")
        self.assertEqual(rc, 0, out)
        for step in steps.STEPS:
            self.assertIn(f"{step.name} changed\n", out)
        self.assertIn("RESTART", out)
        before, self.pc.ran = self.tree(), []
        rc, out = self.cli("setup")
        self.assertEqual(rc, 0, out)
        self.assertEqual(out.count(" unchanged\n"), len(steps.STEPS), out)
        self.assertEqual(self.tree(), before)
        reading = r"systemctl show|dpkg-query|nproc|uname|timedatectl show|grub-editenv|tc \w+ show|nft list|.*nic-standard-check"
        self.assertEqual([c for c in self.pc.ran if not re.match(reading, c)], [])

    def test_a_dry_run_says_everything_and_changes_nothing(self):
        before = self.tree()
        rc, out = self.cli("setup", "--dry-run")
        self.assertEqual(rc, 0, out)
        self.assertEqual(out.count(" would change\n"), len(steps.STEPS), out)
        self.assertIn("CPU idle states C10, C6, C8 are on", out)
        self.assertIn("NIC standard: FAIL enp1s0 eee", out)
        self.assertEqual(self.tree(), before)
        self.assertEqual(self.pc.units["systemd-timesyncd.service"], ["loaded", "enabled", "active"])

    def test_the_check_is_green_only_once_the_computer_runs_it(self):
        self.assertEqual(self.cli("check")[0], 1)
        self.cli("setup")
        rc, out = self.cli("check")
        self.assertEqual(rc, 1, out)
        self.assertNotIn("FAIL", out)
        self.pc.kernel = KERNEL
        self.pc.plant("/proc/cmdline", f"ro {ARGS}\n")
        rc, out = self.cli("check")
        self.assertEqual((rc, out.count("ok    ")), (0, len(steps.STEPS)), out)

    def test_the_values(self):
        self.cli("setup")
        pc = self.pc
        self.assertEqual(pc.read("/etc/default/grub"), GRUB.replace("DEFAULT=0", "DEFAULT=saved").replace("quiet splash", "quiet splash " + ARGS))
        self.assertEqual(pc.saved, f"Advanced options for Ubuntu>Ubuntu, with Linux {KERNEL}")
        self.assertEqual(pc.swap_size, "8G")
        self.assertEqual(pc.read("/etc/fstab"), "UUID=1 / ext4 defaults 0 1\n/swapfile none swap sw 0 0\n")
        self.assertEqual(pc.packages, {"linux-generic": "hold ok installed", "linux-image-realtime": "hold ok installed",
                                       "nftables": "install ok installed", "ethtool": "install ok installed"})
        idle = [pc.read(f"/sys/devices/system/cpu/cpu3/cpuidle/state{n}/disable").strip() for n in range(5)]
        self.assertEqual(idle, ["0", "0", "1", "1", "1"])
        self.assertEqual(pc.read("/sys/devices/virtual/workqueue/cpumask").strip(), "1")
        self.assertEqual(os.stat(pc.path("/dev/cpu_dma_latency")).st_mode & 0o777, 0o660)
        self.assertIn(" 60 1 ", pc.read("/proc/77/stat"))
        self.assertEqual(pc.read("/proc/irq/125/smp_affinity_list").strip(), "0")
        self.assertEqual(pc.units["dsync.service"][1:], ["enabled", "active"])
        self.assertIn("Before=dsync.service dantesync.service iem-engine.service\n", pc.read("/etc/systemd/system/dstack-box.service"))
        self.assertEqual(pc.table, steps.resource("dante-mdns-cap.nft"))

    def test_the_second_card_gets_the_nic_standard_and_nothing_else(self):
        self.settle(second=True)
        rc, out = self.cli("setup")
        self.assertEqual(rc, 0, out)
        self.assertEqual(self.pc.table.count(f'\t\toifname "{NIC}" udp dport 5353 '), 2)
        self.assertEqual([c for c in self.pc.ran if SECOND in c], [])
        self.assertEqual(self.pc.read(f"/sys/class/net/{SECOND}/threaded").strip(), "0")
        self.assertEqual(self.pc.read("/proc/irq/126/smp_affinity_list").strip(), "0-3")
        self.assertTrue(all("--all" in c for c in self.pc.ran if "nic-standard-apply" in c))

    def test_naming_the_second_card_later_loads_the_cap_again(self):
        self.cli("setup")
        self.settle(second=True)
        _, out = self.cli("setup")
        self.assertIn("mdns-cap changed\n", out)
        self.assertIn("boot unchanged\n", out)

    def test_another_text_in_a_file_is_told_as_that_and_not_as_a_fault(self):
        """iemmixer's computer, set up by its own steps: the values were right (#741)."""
        self.cli("setup")
        for path in (steps.Journal.CONF, steps.Apt.CONF, steps.Display.RULE, steps.MdnsCap.FILE):
            self.pc.plant(path, "# by another hand\n" + self.pc.read(path))
        rc, out = self.cli("check")
        self.assertEqual(rc, 1, out)
        for path in (steps.Journal.CONF, steps.Apt.CONF, steps.Display.RULE, steps.MdnsCap.FILE):
            self.assertIn(f"{path} is missing or not dante-box's own file\n", out)
        for fault in ("not kept on the disk", "upgrade by themselves", "may sleep", "not capped"):
            self.assertNotIn(fault, out)

    def test_a_chip_that_sleeps_and_a_cap_that_is_not_loaded_are_faults(self):
        self.cli("setup")
        self.pc.table = ""
        for device in self.pc.listdir(steps.Display.PCI):
            if (self.pc.read(f"{steps.Display.PCI}/{device}/class") or "").startswith("0x03"):
                self.pc.plant(f"{steps.Display.PCI}/{device}/power/control", "auto\n")
        _, out = self.cli("check")
        self.assertIn("the graphics chip may sleep", out)
        self.assertIn("this computer's own mDNS is not capped", out)
        self.assertNotIn("dante-box's own file", out)

    def refused(self, why):
        before, self.pc.ran = self.tree(), []
        rc, out = self.cli("setup")
        self.assertEqual(rc, 1, out)
        self.assertIn(why, out)
        self.assertEqual(self.tree(), before)
        self.assertEqual([c for c in self.pc.ran if not re.match("systemctl show|nproc", c)], [])

    def test_the_lists_and_the_units_order(self):
        self.cli("setup")
        pc = self.pc
        masked = {u for u, state in pc.units.items() if state[1] == "masked"}
        self.assertEqual(masked, {
            "unattended-upgrades.service", "apt-daily.timer", "apt-daily-upgrade.timer", "sleep.target", "suspend.target",
            "hibernate.target", "hybrid-sleep.target", "irqbalance.service"})
        self.assertEqual(pc.units["irqbalance.service"][2], "inactive")
        self.assertEqual(set(steps.TIME_UNITS), {"systemd-timesyncd.service", "chrony.service", "ntp.service",
                                                 "time-sync-coordinator.service"})
        self.assertRegex(pc.read("/etc/systemd/journald.conf.d/50-dstack-box.conf"),
                         r"Storage=persistent\nSystemMaxUse=1G\nMaxRetentionSec=30day\n")
        unit = pc.read("/etc/systemd/system/dstack-box.service")
        self.assertEqual(re.findall(r"^(?:After|Before|Requires|Wants|ExecStart)=.*", unit, re.M), [
            "After=systemd-udev-trigger.service", "Before=dsync.service dantesync.service iem-engine.service",
            "ExecStart=/usr/bin/python3 -I -B /usr/local/lib/dstack/dante-box boot"])
        cap = pc.read("/etc/systemd/system/dstack-mdns-cap.service")
        for line in ("DefaultDependencies=no", "After=nftables.service", "PartOf=nftables.service",
                     "Before=network-pre.target shutdown.target"):
            self.assertIn(line + "\n", cap)
        tools = [c for c in pc.ran if "nic-standard-" in c]
        self.assertTrue(tools and all(" --profile low_latency --all" in c and " -I -B " in c for c in tools), tools)
        self.assertEqual(len([c for c in pc.ran if "tbf rate 100mbit burst 3028 limit 100000" in c]), 2)

    def test_dsync_by_its_old_name(self):
        self.pc.units["dantesync.service"] = self.pc.units.pop("dsync.service")
        rc, out = self.cli("setup")
        self.assertEqual(rc, 0, out)
        self.assertEqual(self.pc.units["dantesync.service"][1:], ["enabled", "active"])

    def test_the_computers_own_kernel_arguments_stay(self):
        pc = self.pc
        pc.plant("/etc/default/grub", 'GRUB_CMDLINE_LINUX_DEFAULT="pcie_aspm=off isolcpus=2 usbcore.quirks=0bda:8156:k"\n')
        self.assertEqual(self.cli("setup")[0], 0)
        self.assertIn(f'GRUB_CMDLINE_LINUX_DEFAULT="pcie_aspm=off usbcore.quirks=0bda:8156:k {ARGS}"\n', pc.read("/etc/default/grub"))
        pc.plant("/etc/default/grub", 'GRUB_CMDLINE_LINUX_DEFAULT="$GRUB_CMDLINE_LINUX_DEFAULT more"\n')
        self.refused("cannot read safely")

    def test_a_menu_that_does_not_start_the_saved_entry_is_made_again(self):
        self.cli("setup")
        menu = self.pc.read("/boot/grub/grub.cfg")
        self.pc.plant("/boot/grub/grub.cfg", menu.replace("${saved_entry}", "0"))
        _, out = self.cli("setup")
        self.assertIn("realtime changed\n", out)
        self.assertEqual(self.pc.read("/boot/grub/grub.cfg"), menu)

    def test_another_settings_file_is_for_reading_only(self):
        self.pc.plant("/other.toml", self.pc.read("/etc/dstack/box.toml"))
        before = self.tree()
        self.assertEqual(self.cli("--settings", "/other.toml", "setup")[0], 2)
        self.assertEqual(self.cli("--settings", "/other.toml", "boot")[0], 2)
        self.assertEqual(self.cli("--settings", "/other.toml", "setup", "--dry-run")[0], 0)
        self.assertEqual(self.tree(), before)

    def test_a_dry_run_beside_a_running_program_still_lists_everything(self):
        self.pc.units["iem-engine.service"][2] = "active"
        rc, out = self.cli("setup", "--dry-run")
        self.assertEqual((rc, out.count(" would change\n")), (1, len(steps.STEPS)), out)
        self.assertIn("REFUSED now: iem-engine.service runs", out)

    def test_another_firmware_is_a_note(self):
        self.pc.nic_fails.append("FAIL  enp1s0  firmware  expected=b-2  actual=a-3")
        rc, out = self.cli("setup")
        self.assertEqual(rc, 0, out)
        _, out = self.cli("check")
        self.assertIn("ok    boot\n      note: NIC standard: FAIL enp1s0 firmware expected=b-2 actual=a-3\n", out)

    def test_the_boot_run_waits_for_the_card_and_its_interrupts(self):
        self.cli("setup")
        pc = self.pc
        names, nic = pc.read("/proc/interrupts"), pc.path(f"/sys/class/net/{NIC}")
        pc.plant("/proc/interrupts", names.replace(NIC, "none"))
        pc.plant("/proc/irq/125/smp_affinity_list", "0-3\n")
        os.rename(nic, nic + ".away")
        pc.slept = 0
        pc.after = {200: {f"/sys/class/net/{NIC}/threaded": "0\n"}, 380: {"/proc/interrupts": names}}
        rc, out = self.cli("boot")
        self.assertEqual(rc, 0, out)
        self.assertEqual(pc.read("/proc/irq/125/smp_affinity_list").strip(), "0")

    def test_the_standards_link_restart_does_not_cost_the_priority(self):
        self.cli("setup")
        pc = self.pc
        tool = pc.nic_tool

        def restarts(a):
            if a[3].endswith("apply.py"):
                pc.thread("0 0", "0-3")
            return tool(a)

        pc.nic_tool = restarts
        rc, out = self.cli("boot")
        self.assertEqual(rc, 0, out)

    def test_swap_that_lost_its_line_in_fstab(self):
        self.cli("setup")
        self.pc.plant("/etc/fstab", "UUID=1 / ext4 defaults 0 1\n")
        _, out = self.cli("setup")
        self.assertIn("swap changed\n", out)
        self.assertEqual(self.pc.read("/proc/swaps").count("swapfile"), 1)
        # A file that is left over while the swap is elsewhere is nobody's business.
        self.pc.plant("/proc/swaps", "Filename\n/data/swapfile file 1 0 -2\n")
        self.pc.plant("/etc/fstab", "UUID=1 / ext4 defaults 0 1\n")
        _, out = self.cli("setup")
        self.assertIn("swap unchanged\n", out)

    def test_a_boot_run_that_cannot_read_a_value_says_all_the_others(self):
        self.cli("setup")
        self.pc.tc_ = lambda a: (127, "tc is not installed")
        self.pc.plant("/proc/irq/125/smp_affinity_list", "2\n")
        rc, out = self.cli("boot")
        self.assertEqual((rc, self.pc.read("/proc/irq/125/smp_affinity_list").strip()), (1, "0"))
        self.assertIn("tc is not installed", out)
        self.pc.tc_ = lambda a: (127, "tc is not installed")
        self.pc.nic_tool = lambda a: (1, "FAIL  enp1s0  link:speed  expected=1000 actual=100")
        _, out = self.cli("check")
        self.assertIn("tc is not installed", out)
        self.assertIn("link:speed", out)

    def test_it_refuses_before_any_change(self):
        pc = self.pc
        pc.units["iem-engine.service"][2] = "active"
        self.refused("iem-engine.service runs")
        pc.units["iem-engine.service"][2] = "inactive"
        pc.units["dantesync.service"] = ["loaded", "enabled", "active"]
        self.refused("dsync is here twice")
        self.assertRegex(self.cli("check")[1], r"FAIL  clock\n(      .*\n)*      dsync is here twice")
        del pc.units["dantesync.service"]
        pc.units["ptp4l.service"] = ["loaded", "enabled", "inactive"]
        self.refused("second PTP program")
        del pc.units["ptp4l.service"]
        pc.cpus = 2
        self.refused("2 CPUs")
        pc.cpus = 4
        pc.plant("/proc/self/mountinfo", "22 1 0:2 / / rw - overlay overlayroot rw\n")
        self.refused("overlay")
        pc.plant("/proc/self/mountinfo", "22 1 8:2 / / rw - ext4 /dev/sda2 rw\n")
        pc.units["dsync.service"] = ["not-found", "", "inactive"]
        self.refused("dsync is not installed")
        pc.root_user = False
        self.refused("not root")

    def test_settings_that_cannot_be_used(self):
        for text, why in (("", "dante_nic is missing"), ('dante_nic = "a b"', "interface name"), ("dante_nic", "no TOML"),
                          ('dante_nic = "a"\nsecond_nic = "a"', "is the Dante card"),
                          ('dante_nic = "a"\nnic = "b"', "unknown setting: nic"),
                          ('dante_nic = "a"\nprograms = "x.service"', "list of systemd units")):
            with self.assertRaisesRegex(SettingsError, why):
                Settings.parse(text)
        os.unlink(self.pc.path("/etc/dstack/box.toml"))
        self.assertEqual(self.cli("check")[0], 2)

    def test_a_lost_value_is_named_and_the_boot_run_sets_it_again(self):
        self.cli("setup")
        pc = self.pc
        pc.thread("50 1", "0")
        pc.plant("/proc/irq/125/smp_affinity_list", "2\n")
        pc.qdisc = "qdisc fq_codel 0: root\n"
        _, out = self.cli("check")
        for line in ("NAPI thread 77 is not SCHED_FIFO 60", "interrupt 125 runs on CPU 2, not 0 alone", "does not limit"):
            self.assertIn(line, out)
        rc, out = self.cli("boot")
        self.assertEqual(rc, 0, out)
        self.assertIn("every value holds", out)

    def test_a_card_the_standard_cannot_set_keeps_its_packet_priority(self):
        self.cli("setup")
        pc = self.pc
        pc.nic_tool = lambda a: (1, "FAIL  enp2s0  no standard for this chip")
        pc.thread("0 0", "0-3")
        rc, out = self.cli("boot")
        self.assertEqual(rc, 1)
        self.assertIn("NIC standard", out)
        self.assertEqual(boot.problems_card(pc, pc.settings), [])

    def test_a_step_that_does_not_hold_ends_the_run(self):
        self.pc.swapon_ = lambda a: (0, "")
        rc, out = self.cli("setup")
        self.assertEqual(rc, 1)
        self.assertIn("swap: after its change still: no swap is active", out)
        self.assertNotIn("clock", out)

    def test_the_cpus_of_larger_computers(self):
        for count, free, others, bits in ((6, "3-5", "0-2", 0b111), (16, "13-15", "0-12", 0x1FFF)):
            cpus = Cpus(count)
            self.assertEqual((cpus.free, cpus.others, cpus.others_mask), (free, others, bits))

    def test_the_check_goes_on_after_a_step_it_cannot_read_and_knows_an_overlay_root(self):
        self.cli("setup")
        pc = self.pc
        pc.plant("/proc/self/mountinfo", "22 1 0:2 / / rw - overlay overlayroot rw\n")
        pc.ran = []
        _, out = self.cli("check")
        self.assertNotIn("FAIL", out)
        self.assertIn(f"grub-editenv {pc.path('/media/root-ro/boot/grub/grubenv')} list", pc.ran)
        pc.grub_editenv_ = lambda a: (1, "no device")
        _, out = self.cli("check")
        self.assertRegex(out, r"FAIL  realtime\n      `grub-editenv .*no device")
        self.assertIn("ok    boot", out)

    def test_idle_states_by_name(self):
        for name in ("POLL", "C1", "C1E", "C1_ACPI"):
            self.assertTrue(boot.SHALLOW.fullmatch(name), name)
        for name in ("C10", "C2_ACPI", "C3", "C6", "C6S", "C1_DEEP"):
            self.assertFalse(boot.SHALLOW.fullmatch(name), name)

    def test_a_grub_file_that_takes_our_arguments_away_is_told_before_any_step(self):
        """dasio, 1.1.2027: Ubuntu's cloud image has one, and the set-up found
        it only after four minutes of installing the kernel."""
        pc = self.pc
        cloud = "/etc/default/grub.d/50-cloudimg-settings.cfg"
        for text in ('GRUB_CMDLINE_LINUX_DEFAULT="console=tty1 console=ttyS0"\n', " export GRUB_DEFAULT=0\n"):
            pc.plant(cloud, "# GRUB_DEFAULT\n" + text)
            rc, out = self.cli("setup", "--dry-run")
            self.assertEqual(rc, 1, out)
            self.assertRegex(out, rf"REFUSED now: {cloud}: ")
            self.assertRegex(out, r"apt would change", "the rest is listed")
            pc.ran.clear()
            self.assertEqual(self.cli("setup")[0], 1)
            self.assertFalse([c for c in pc.ran if "install" in c], pc.ran)
        # One that adds to the line, sets another key or is no .cfg stays.
        pc.plant(cloud, 'GRUB_CMDLINE_LINUX_DEFAULT="${GRUB_CMDLINE_LINUX_DEFAULT} console=ttyS0"\nGRUB_TIMEOUT=0\n')
        pc.plant("/etc/default/grub.d/old.cfg.dpkg-old", "GRUB_DEFAULT=0\n")
        rc, out = self.cli("setup")
        self.assertEqual(rc, 0, out)

    def test_the_standards_evidence_does_not_fill_the_set_ups_output(self):
        tool = self.pc.nic_tool
        long = "PASS  enp1s0  ring:rx  expected=4096  actual=4096  (" + "evidence " * 300 + ")"
        self.pc.nic_tool = lambda a: (0, f"{long}\n{tool(a)[1]}") if a[3].endswith("nic-standard-apply.py") else tool(a)
        rc, out = self.cli("setup")
        self.assertEqual(rc, 0, out)
        self.assertIn("PASS  enp1s0  ring:rx  expected=4096  actual=4096", out)
        self.assertLess(max(map(len, out.splitlines())), 200)

    def test_grub_lines_twice_become_one_with_the_last_ones_arguments(self):
        self.pc.plant("/etc/default/grub", GRUB + 'GRUB_CMDLINE_LINUX_DEFAULT="late"\n')
        text = steps.Realtime().grub_text(self.pc, self.pc.read("/etc/default/grub"))
        self.assertEqual(text.count("GRUB_CMDLINE_LINUX_DEFAULT="), 1)
        self.assertIn(f'"late {ARGS}"', text)
        self.assertNotIn("splash", text)


if __name__ == "__main__":
    unittest.main()
