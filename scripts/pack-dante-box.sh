#!/usr/bin/env bash
# Packs tools/linux/dante-box with what it applies (the NIC standard and its
# two tools, the mDNS cap) as one archive, the same bytes for the same commit:
#   scripts/pack-dante-box.sh <tag> <output folder>
# writes dante-box-<tag>.tar.gz: one folder, dante-box/ (dstack #741).
set -euo pipefail
[ $# -eq 2 ] || { echo "usage: $0 <tag> <output folder>" >&2; exit 2; }
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
out="$(cd "$2" && pwd)/dante-box-$1.tar.gz"
# The commit's time, not 0: Python takes a compiled file for the current one
# by time and size, and an unpacked update must never run the old code.
when="$(git -C "$root" log -1 --format=%ct)"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
mkdir "$work/dante-box"
install -m 0644 "$root"/tools/linux/dante-box/*.py "$root"/tools/linux/nic-standard-{check,apply}.py \
  "$root/tools/linux/dante-mdns-cap.nft" "$root/docs/nic-standard.json" "$work/dante-box/"
tar --sort=name "--mtime=@$when" --owner=0 --group=0 --numeric-owner -C "$work" -c dante-box | gzip -n > "$out"
echo "$out"
