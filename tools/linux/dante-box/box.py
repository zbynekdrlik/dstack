# SPDX-License-Identifier: MIT OR Apache-2.0
"""dante-box's settings, and its one door to the computer (files, commands).

The tests replace `System` with one on a folder and with commands of their
own; nothing else here touches the computer.
"""

import os
import re
import subprocess
import tempfile
import time
import tomllib
from dataclasses import dataclass

IFACE = re.compile(r"[A-Za-z0-9_.-]{1,15}")
UNIT = re.compile(r"[A-Za-z0-9_.@-]+\.(service|slice|target)")
GROUP = re.compile(r"[a-z_][a-z0-9_-]{0,31}")


class Failed(Exception):
    """One line for the reader; the run ends."""


class SettingsError(Failed):
    """The settings cannot be used: nothing was looked at."""


@dataclass(frozen=True)
class Settings:
    """`/etc/dstack/box.toml`."""

    dante_nic: str
    second_nic: str | None = None
    program_group: str | None = None
    programs: tuple[str, ...] = ()

    @staticmethod
    def parse(text):
        try:
            raw = tomllib.loads(text)
        except tomllib.TOMLDecodeError as e:
            raise SettingsError(f"the settings are no TOML: {e}") from None
        unknown = sorted(set(raw) - {"dante_nic", "second_nic", "program_group", "programs"})
        if unknown:
            raise SettingsError(f"unknown setting: {', '.join(unknown)}")

        def word(key, shape, what):
            value = raw.get(key)
            if value is not None and not (isinstance(value, str) and shape.fullmatch(value)):
                raise SettingsError(f"{key} is not {what}")
            return value

        nic = word("dante_nic", IFACE, "an interface name")
        if nic is None:
            raise SettingsError("dante_nic is missing: the card that carries Dante")
        second = word("second_nic", IFACE, "an interface name")
        if second == nic:
            raise SettingsError("second_nic is the Dante card")
        programs = raw.get("programs", [])
        if not isinstance(programs, list) or not all(isinstance(p, str) and UNIT.fullmatch(p) for p in programs):
            raise SettingsError('programs is not a list of systemd units (["name.service"])')
        return Settings(nic, second, word("program_group", GROUP, "a group name"), tuple(programs))


class System:
    """The computer: every read, write and command goes through here."""

    def __init__(self, root="/"):
        self.root = root

    def path(self, path):
        return os.path.join(self.root, path.lstrip("/"))

    def is_root(self):
        return os.geteuid() == 0

    def sleep(self, seconds):
        time.sleep(seconds)

    # --- files ---

    def exists(self, path):
        return os.path.exists(self.path(path))

    def listdir(self, path):
        """The sorted names in a folder, none when it is not there."""
        try:
            return sorted(os.listdir(self.path(path)))
        except FileNotFoundError:
            return []

    def read(self, path):
        """A file's text, None when it is not there."""
        try:
            with open(self.path(path), encoding="utf-8", errors="replace") as f:
                return f.read()
        except (FileNotFoundError, ProcessLookupError):
            return None

    def write_node(self, path, value):
        """One value into a file of the kernel's (sysfs, procfs)."""
        try:
            with open(self.path(path), "w", encoding="utf-8") as f:
                f.write(value)
        except OSError as e:
            raise Failed(f"{path} does not take {value}: {e.strerror}") from None

    def file_is(self, path, text, mode=0o644):
        """Whether a plain file of ours has these bytes, this mode and owner."""
        full = self.path(path)
        if os.path.islink(full) or not os.path.isfile(full):
            return False
        st = os.stat(full)
        return st.st_mode & 0o7777 == mode and st.st_uid == os.geteuid() and self.read(path) == text

    def put_file(self, path, text, mode=0o644):
        """Writes a file whole or not at all: a power cut leaves the old one."""
        full = self.path(path)
        folder = os.path.dirname(full)
        os.makedirs(folder, mode=0o755, exist_ok=True)
        # A dot first: no folder that programs read whole takes it for one of its files.
        fd, tmp = tempfile.mkstemp(dir=folder, prefix=".dante-box-")
        try:
            with os.fdopen(fd, "w", encoding="utf-8") as f:
                f.write(text)
                f.flush()
                os.fchmod(f.fileno(), mode)
                os.fsync(f.fileno())
            os.replace(tmp, full)
        except BaseException:
            os.unlink(tmp)
            raise

    def overlay_root(self):
        """Whether the root is a read-only one under an overlay in memory
        (overlayroot): what is written there is gone at the next boot."""
        lines = (self.read("/proc/self/mountinfo") or "").splitlines()
        roots = [line.partition(" - ")[2].split()[0] for line in lines if line.split()[4:5] == ["/"]]
        return bool(roots) and roots[-1] == "overlay"

    # --- commands ---

    def status(self, *argv):
        """A command's exit status and its output (stderr when it failed)."""
        env = {**os.environ, "LC_ALL": "C", "DEBIAN_FRONTEND": "noninteractive"}
        try:
            r = subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True, text=True, env=env)
        except FileNotFoundError:
            return 127, f"{argv[0]} is not installed"
        return r.returncode, r.stdout if r.returncode == 0 else r.stderr + r.stdout

    def run(self, *argv):
        """A command that has to work: its output."""
        rc, out = self.status(*argv)
        if rc != 0:
            raise Failed(f"`{' '.join(argv)}` failed (exit {rc}): {out.strip()[-600:]}")
        return out

    # --- systemd and dpkg ---

    def unit(self, name):
        out = self.run("systemctl", "show", "--property=LoadState,UnitFileState,ActiveState", name)
        states = dict(line.split("=", 1) for line in out.splitlines() if "=" in line)
        return Unit(states.get("LoadState", ""), states.get("UnitFileState", ""), states.get("ActiveState", ""))

    def package(self, name):
        """A package's status word (`installed`, `config-files`, ...), `absent` without one."""
        rc, out = self.status("dpkg-query", "-W", "-f", "${Status}", name)
        if rc == 0:
            return out.split()[-1]
        if rc == 1:
            return "absent"
        raise Failed(f"dpkg-query of {name} failed (exit {rc})")

    def install(self, name):
        self.run("apt-get", "update")
        self.run("apt-get", "install", "-y", "--no-install-recommends", name)


# dsync's service: today's name, and the one of its versions before 1.25.
DSYNC_NAMES = ("dsync.service", "dantesync.service")


def dsync(system):
    """The dsync service this computer has, None without one."""
    return next((name for name in DSYNC_NAMES if system.unit(name).load == "loaded"), None)


@dataclass(frozen=True)
class Unit:
    load: str
    file: str
    active: str

    @property
    def masked(self):
        return self.file == "masked"

    @property
    def enabled(self):
        return self.file in ("enabled", "enabled-runtime", "linked", "linked-runtime", "alias", "indirect")

    @property
    def running(self):
        return self.active in ("active", "activating", "deactivating", "reloading", "refreshing")


@dataclass(frozen=True)
class Cpus:
    """Who gets which CPU: the last three are kept free for the program (its
    pump, Dante's RX and TX thread, one each), the others are the system's;
    CPU 0 carries the Dante card."""

    count: int

    @staticmethod
    def of(system):
        text = system.run("nproc", "--all").strip()
        if not text.isdigit():
            raise Failed("the CPUs cannot be counted (nproc --all)")
        if not 4 <= int(text) <= 32:
            raise Failed(f"{text} CPUs: it takes 4 to 32 (three kept free for the program, one or more for the rest)")
        return Cpus(int(text))

    @property
    def free(self):
        return f"{self.count - 3}-{self.count - 1}"

    @property
    def others(self):
        return "0" if self.count == 4 else f"0-{self.count - 4}"

    @property
    def others_mask(self):
        return (1 << (self.count - 3)) - 1

    @property
    def kernel_args(self):
        return f"isolcpus=domain,managed_irq,{self.free} nohz_full={self.free} rcu_nocbs={self.free} irqaffinity={self.others}"


HERE = os.path.dirname(os.path.abspath(__file__))


def resource_path(name):
    """A file that comes with dante-box: beside it in the release's archive
    and on the computer, in its own place in the repository."""
    for folder in (HERE, os.path.join(HERE, ".."), os.path.join(HERE, "..", "..", "..", "docs")):
        path = os.path.join(folder, name)
        if os.path.isfile(path):
            return os.path.realpath(path)
    raise Failed(f"{name} is missing beside dante-box: take the whole archive of the release")


def resource(name):
    with open(resource_path(name), encoding="utf-8") as f:
        return f.read()
