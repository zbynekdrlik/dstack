#!/usr/bin/env bash
# dante-box against the real kernel, tc, nft, systemd and dpkg (dstack #741).
# As root on a throwaway computer (CI): the traffic limit and the mDNS cap are
# loaded for real in a network namespace of their own; the computer itself is
# only read (`check` and `setup --dry-run`, from the packed archive), unless
# it is given: dante-box.test.sh set-this-computer.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
"$root/scripts/pack-dante-box.sh" test "$work"
tar -xzf "$work/dante-box-test.tar.gz" -C "$work"

cat > "$work/net.py" << 'PY'
import subprocess, sys
sys.dont_write_bytecode = True
sys.path.insert(0, sys.argv[1])
import boot, steps
from box import Settings, System

pc, nic = System(), "dante0"
pc.run("ip", "link", "add", nic, "type", "dummy")
pc.run("ip", "link", "set", nic, "up")
assert not boot.shaped(pc, nic), "a fresh card reads as limited"
for turn in (1, 2):
    boot.shape(pc, nic)
    assert boot.shaped(pc, nic), pc.run("tc", "filter", "show", "dev", nic, "parent", "1:")
cap = steps.MdnsCap()
one, two = Settings(nic), Settings(nic, "other0")
assert not cap.loaded(pc, one)
for now, other in ((one, two), (two, one), (one, two)):
    subprocess.run(["nft", "-f", "-"], input=cap.rules(now), text=True, check=True)
    assert cap.loaded(pc, now) and not cap.loaded(pc, other), pc.run("nft", "list", "ruleset")
print("PASS  the traffic limit and the mDNS cap, loaded and read back by the real kernel")
PY
unshare --net python3 -B "$work/net.py" "$work/dante-box"

nic="$(ip -o route show default | awk '{ print $5; exit }')"
printf 'dante_nic = "%s"\n' "$nic" > "$work/box.toml"
# No transient unit: the system makes and drops those by itself.
state() { { systemctl list-unit-files --no-legend --state=enabled,disabled,masked,static; tc qdisc show; nft -s list ruleset; cat /etc/default/grub /etc/fstab; dpkg-query -W
  # Two of these folders are not there: their absence is part of the state.
  ls -lR /etc/dstack /usr/local/lib/dstack /etc/systemd/system /etc/udev || [ $? = 2 ]; } 2>&1; }
state > "$work/before.txt"
rc=0
(cd "$work" && python3 -I -B dante-box --settings box.toml check) > "$work/check.txt" || rc=$?
cat "$work/check.txt"
[ "$rc" = 1 ] || { echo "check of a computer that is not set up: exit $rc, not 1"; exit 1; }
[ "$(grep -cE '^(ok|FAIL) +[a-z-]+$' "$work/check.txt")" = 9 ] || { echo "not every step answered"; exit 1; }
# Without dsync the set-up is refused, with nothing changed.
rc=0
python3 -I -B "$work/dante-box" --settings "$work/box.toml" setup --dry-run > "$work/dry.txt" 2>&1 || rc=$?
cat "$work/dry.txt"
[ "$rc" = 1 ] || { echo "a refused dry run: exit $rc, not 1"; exit 1; }
grep -q 'REFUSED now: dsync is not installed' "$work/dry.txt"
state > "$work/after.txt"
diff "$work/before.txt" "$work/after.txt" || { echo "a read-only run changed the computer (above)"; exit 1; }
[ ! -e "$work/dante-box/__pycache__" ] || { echo "it left a __pycache__ behind"; exit 1; }
# The card's setter takes what dante-box gives it.
python3 -I -B "$work/dante-box/nic-standard-apply.py" --standard "$work/dante-box/nic-standard.json" --profile low_latency --all --dry-run
echo "PASS  check and the dry run read this computer and change nothing"

# Every step that needs no Dante card, for real, and each settles. Only when
# asked for by this name, on a computer that is thrown away after the run.
[ "${1:-}" = set-this-computer ] || exit 0
# The cloud image's grub file sets the kernel arguments over /etc/default/grub's.
rm -f /etc/default/grub.d/50-cloudimg-settings.cfg
printf '[Service]\nExecStart=/usr/bin/sleep infinity\n[Install]\nWantedBy=multi-user.target\n' > /etc/systemd/system/dsync.service
systemctl daemon-reload
swapoff -a
cat > "$work/steps.py" << 'PY'
import sys
sys.path.insert(0, sys.argv[1])
import steps
from box import Settings, System

pc, settings = System(), Settings(sys.argv[2])
for step in steps.STEPS:
    if step.name == "boot":
        continue
    print(step.name, step.problems(pc, settings), flush=True)
    step.act(pc, settings)
    left = step.problems(pc, settings)
    assert not left, f"{step.name}: after its change still {left}"
    step.act(pc, settings)
    assert not step.problems(pc, settings), f"{step.name}: a second run undid it"
assert steps.Realtime().restart_due(pc)
PY
python3 -B "$work/steps.py" "$work/dante-box" "$nic"
grep -E '^GRUB_(DEFAULT|CMDLINE)' /etc/default/grub
echo "PASS  every step but the card's own, set for real and settled"
