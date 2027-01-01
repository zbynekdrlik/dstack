# SPDX-License-Identifier: MIT OR Apache-2.0
"""dante-box: the set-up of a Linux computer that carries Dante sound (dstack #741).

    sudo python3 -I dante-box setup --dry-run   what it would change; changes nothing
    sudo python3 -I dante-box setup             brings a fresh Ubuntu there; a second run changes nothing
    sudo python3 -I dante-box check             what is not as it should be; changes nothing

`boot` is for its own unit, dstack-box.service. The settings are in
/etc/dstack/box.toml (docs/linux-box.md). It never restarts the computer and
never stops a program: it says when a restart is due.

Exit status: 0 all is as it should be, 1 something is not (or was refused),
2 the settings or the command line cannot be used.
"""

import argparse
import os
import sys

# Run as root from any folder: it leaves no __pycache__ there.
sys.dont_write_bytecode = True

import boot  # noqa: E402
from box import Failed, Settings, SettingsError, System  # noqa: E402
from steps import STEPS, Realtime, refuse  # noqa: E402

SETTINGS = "/etc/dstack/box.toml"


def restart_line(system):
    if Realtime().restart_due(system):
        print("RESTART  the real-time kernel and the free CPUs run from the next restart of this computer")
        return True
    return False


def check(system, settings):
    bad = 0
    for step in STEPS:
        try:
            found = step.problems(system, settings)
        except Failed as e:
            found = [str(e)]
        print(f"{'ok' if not found else 'FAIL':<5} {step.name}")
        for line in found:
            print(f"      {line}")
        bad += bool(found)
    return 1 if restart_line(system) or bad else 0


def setup(system, settings, dry_run):
    refuse(system, settings)
    for step in STEPS:
        found = step.problems(system, settings)
        if not found:
            print(f"{step.name} unchanged")
            continue
        for line in found:
            print(f"{step.name}: {line}")
        if dry_run:
            print(f"{step.name} would change")
            continue
        step.act(system, settings)
        left = step.problems(system, settings)
        if left:
            raise Failed(f"{step.name}: after its change still: {'; '.join(left)}")
        print(f"{step.name} changed")
    if not dry_run:
        restart_line(system)
    return 0


def main(argv=None, system=None):
    ap = argparse.ArgumentParser(prog="dante-box", description="Set up this Linux computer for Dante sound.")
    ap.add_argument("--settings", default=SETTINGS, help=f"default {SETTINGS}")
    commands = ap.add_subparsers(dest="command", required=True)
    commands.add_parser("setup", help="set everything").add_argument(
        "--dry-run", action="store_true", help="print what would change, change nothing")
    commands.add_parser("check", help="read only: what is not as it should be")
    commands.add_parser("boot", help="for dstack-box.service")
    a = ap.parse_args(argv)
    system = system or System()
    try:
        text = system.read(os.path.abspath(a.settings))
        if text is None:
            raise SettingsError(f"{a.settings} is not there")
        settings = Settings.parse(text)
        if not system.is_root():
            raise Failed("not root: run it with sudo")
        if a.command == "check":
            return check(system, settings)
        if a.command == "setup":
            return setup(system, settings, a.dry_run)
        left = boot.boot(system, settings)
        for line in left:
            print(f"FAIL  {line}")
        print(f"dante-box boot: {len(left)} value(s) not as they should be" if left else "dante-box boot: every value holds")
        return 1 if left else 0
    except SettingsError as e:
        print(f"dante-box: {e}", file=sys.stderr)
        return 2
    except Failed as e:
        print(f"dante-box: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
