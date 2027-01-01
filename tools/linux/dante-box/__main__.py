# SPDX-License-Identifier: MIT OR Apache-2.0
"""dante-box: the set-up of a Linux computer that carries Dante sound (dstack #741).

    sudo python3 -I -B dante-box setup --dry-run   what it would change; changes nothing
    sudo python3 -I -B dante-box setup             brings a fresh Ubuntu there; a second run changes nothing
    sudo python3 -I -B dante-box check             what is not as it should be; changes nothing

`boot` is for its own unit, dstack-box.service. The settings are in
/etc/dstack/box.toml (docs/linux-box.md). It never restarts the computer and
never stops a program: it says when a restart is due.

Exit status: 0 all is as it should be, 1 something is not (or was refused),
2 the settings or the command line cannot be used.
"""

import argparse
import os
import sys

# Run as root from any folder: it leaves no __pycache__ there. This line is
# too late for this file itself, hence `-B` above.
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


def ask(step, system, settings):
    """A step's problems; one that cannot be read is a problem too."""
    try:
        return step.problems(system, settings)
    except Failed as e:
        return [str(e)]


def check(system, settings):
    bad = 0
    for step in STEPS:
        found = ask(step, system, settings)
        print(f"{'ok' if not found else 'FAIL':<5} {step.name}")
        for line in found:
            print(f"      {line}")
        try:
            for line in step.notes(system, settings):
                print(f"      note: {line}")
        except Failed:
            pass  # What cannot be read is a problem already, said above.
        bad += bool(found)
    return 1 if restart_line(system) or bad else 0


def dry_run(system, settings):
    refused = None
    try:
        refuse(system, settings)
    except Failed as e:
        refused = str(e)
        print(f"REFUSED now: {refused}")
    for step in STEPS:
        found = ask(step, system, settings)
        for line in found:
            print(f"{step.name}: {line}")
        print(f"{step.name} {'would change' if found else 'unchanged'}")
    return 1 if refused else 0


def setup(system, settings):
    refuse(system, settings)
    for unit in settings.programs:
        if system.unit(unit).load == "not-found":
            print(f"note: {unit} is not on this computer yet: nothing could tell whether it runs")
    for step in STEPS:
        found = step.problems(system, settings)
        if not found:
            print(f"{step.name} unchanged")
            continue
        for line in found:
            print(f"{step.name}: {line}")
        step.act(system, settings)
        left = step.problems(system, settings)
        if left:
            raise Failed(f"{step.name}: after its change still: {'; '.join(left)}")
        print(f"{step.name} changed")
    restart_line(system)
    return 0


def main(argv=None, system=None):
    ap = argparse.ArgumentParser(prog="dante-box", description="Set up this Linux computer for Dante sound.")
    ap.add_argument("--settings", default=SETTINGS, help=f"another file than {SETTINGS}, for check and a dry run")
    commands = ap.add_subparsers(dest="command", required=True)
    commands.add_parser("setup", help="set everything").add_argument(
        "--dry-run", action="store_true", help="print what would change, change nothing")
    commands.add_parser("check", help="read only: what is not as it should be")
    commands.add_parser("boot", help="for dstack-box.service")
    a = ap.parse_args(argv)
    system = system or System()
    try:
        reading = a.command == "check" or (a.command == "setup" and a.dry_run)
        if a.settings != SETTINGS and not reading:
            raise SettingsError(f"the boot unit reads {SETTINGS}: put the settings there")
        text = system.read(os.path.abspath(a.settings))
        if text is None:
            raise SettingsError(f"{a.settings} is not there")
        settings = Settings.parse(text)
        if not system.is_root():
            raise Failed("not root: run it with sudo")
        if a.command == "check":
            return check(system, settings)
        if a.command == "setup":
            return dry_run(system, settings) if a.dry_run else setup(system, settings)
        left = boot.boot(system, settings)
        for line in left:
            print(f"FAIL  {line}")
        print(f"dante-box boot: {len(left)} value(s) not as they should be" if left else "dante-box boot: every value holds")
        return 1 if left else 0
    except SettingsError as e:
        print(f"dante-box: {e}", file=sys.stderr)
        return 2
    except (Failed, OSError) as e:
        print(f"dante-box: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
