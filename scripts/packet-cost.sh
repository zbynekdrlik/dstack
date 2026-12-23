#!/usr/bin/env bash
# The user instructions a received and a sent packet cost, against a budget
# (dstack #658): callgrind counts them, so the figure is the same on a loaded
# or a slow box, where a time is not. A list built for nothing in every pass
# raised RX by a fifth in v0.6.244, and nobody saw it for months.
#
# Over the budget: find the change (`callgrind_annotate` on the profile of
# this binary and of the last release's). Raise the budget only for a cost
# that is wanted, and name it in the commit.
#
# Usage: scripts/packet-cost.sh   (needs valgrind)
set -euo pipefail
cd "$(dirname "$0")/.."

# v0.6.325: rx 6380, tx 5800. The budget is 7 and 11 % above; the rise that
# was missed was 21 %.
RX_BUDGET=6800
TX_BUDGET=6450

cargo build --release --locked -q -p dstack --example packet_cost
bin=${CARGO_TARGET_DIR:-target}/release/examples/packet_cost
out=$(mktemp)
trap 'rm -f "$out"' EXIT

failed=0
for side in rx tx; do
    if ! valgrind --tool=callgrind --callgrind-out-file=/dev/null \
        --toggle-collect="packet_cost::measured_$side" "$bin" "$side" >"$out" 2>&1; then
        cat "$out" >&2
        exit 1
    fi
    packets=$(sed -n "s/^$side packets \([0-9]*\) .*/\1/p" "$out")
    count=$(sed -n 's/.*Collected : \([0-9]*\).*/\1/p' "$out")
    # Nothing counted means the function was renamed or inlined.
    if [ "${packets:-0}" -lt 50000 ] || [ "${count:-0}" -eq 0 ]; then
        cat "$out" >&2
        echo "packet-cost: $side measured nothing" >&2
        exit 1
    fi
    each=$((count / packets))
    budget=$RX_BUDGET
    [ "$side" = rx ] || budget=$TX_BUDGET
    echo "$side: $each user instructions a packet (budget $budget)"
    if [ "$each" -gt "$budget" ]; then
        echo "packet-cost: $side is over its budget; what changed on the $side path?" >&2
        failed=1
    fi
done
exit "$failed"
