#!/usr/bin/env bash
# sched-ring.sh on a real kernel (dstack #526): the first loss is saved, one
# moment makes one record, the ring records on after a save, the last record
# takes it away. Needs root, systemd and trace-cmd.
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=$(mktemp -d)
export EVENTS=sched/sched_switch
export OUT UNITS=sched-ring-say.service READER_CPUS=0 CPUS=1 HOURS=1 QUIET_S=2 MAX_SAVES=2
ring=/sys/kernel/tracing/instances/sched-ring
trap './sched-ring.sh stop >/dev/null; rm -rf "$OUT"' EXIT

fail() {
    echo "FAILED: $1" >&2
    ./sched-ring.sh status >&2
    journalctl -u sched-ring -n 20 --no-pager >&2
    exit 1
}
say() {
    # shellcheck disable=SC2016
    systemd-run --quiet --wait --collect --unit=sched-ring-say bash -c \
        'for m in "$@"; do echo "engine pump lost or overran blocks this second missed=$m"; done; sleep 0.5' say "$@"
}
saved() { find "$OUT" -name '*.dat' | wc -l; }
wait_saved() {
    local i
    for ((i = 0; i < 100; i++)); do
        [ "$(saved)" -ge "$1" ] && return
        sleep 0.2
    done
    fail "no record $1"
}

./sched-ring.sh start
if ./sched-ring.sh start 2>/dev/null; then fail "a second start was let through"; fi
sleep 2
say 0
sleep 2
[ "$(saved)" = 0 ] || fail "a line with nothing lost was saved"
say 11 12
wait_saved 1
sleep 4
[ "$(saved)" = 1 ] || fail "one moment made two records"
grep -q 'missed=11' "$OUT"/*.txt || fail "the first line was passed over"
[ -d "$ring" ] || fail "the ring is gone after the first record"
grep -q irq "$ring/set_event" && fail "the second ring records more than the first"
say 21
wait_saved 2
for ((i = 0; i < 50; i++)); do [ -d "$ring" ] || break; sleep 0.2; done
[ ! -d "$ring" ] || fail "the ring stayed after the last record"
for f in "$OUT"/*.dat; do
    [ "$(trace-cmd report "$f" 2>/dev/null | grep -c sched_switch)" -gt 100 ] || fail "$f holds no thread switches"
done
echo "ok"
