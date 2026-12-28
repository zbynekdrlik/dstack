#!/usr/bin/env bash
# Names what kept a thread off its CPU (dstack #526): a ring in memory of the
# thread switches and interrupts of a few CPUs, saved when an application's
# log says that its Dante pump lost blocks. It changes no priority, core or
# interrupt; the ring is a trace instance of its own.
#
#   sudo UNITS="a.service user@1000.service" tools/linux/sched-ring.sh start
#   sudo tools/linux/sched-ring.sh status
#   sudo tools/linux/sched-ring.sh stop
#
# UNITS        whose journal is followed (needed by start)
# CPUS         the CPUs recorded, as a hex mask (default 3: CPUs 0 and 1)
# READER_CPUS  where the reader may run (default 4-15), in the idle class
# EVENTS       what is recorded (default: thread switches and interrupts). The
#              softirq pair cost 4 to 8 points of a CPU that receives video;
#              long softirq work shows without it, as a gap with no switch
# HOURS        it ends by itself after so long (default 168)
# Records: /var/lib/sched-ring/*.dat, read with `trace-cmd report -t <file>` on
# another PC. At most MAX_SAVES of them, then the ring is taken away.
set -euo pipefail

TRACEFS=${TRACEFS:-/sys/kernel/tracing}
OUT=${OUT:-/var/lib/sched-ring}
CPUS=${CPUS:-3}
READER_CPUS=${READER_CPUS:-4-15}
HOURS=${HOURS:-168}
RING_KB=${RING_KB:-8192}
MAX_SAVES=${MAX_SAVES:-4}
# Two devices report the same moment within a second or two: one record.
QUIET_S=${QUIET_S:-10}
PATTERN='engine pump lost or overran blocks.* missed=[1-9]'
NAME=sched-ring
RING=$TRACEFS/instances/$NAME
EVENTS=${EVENTS:-sched/sched_switch irq/irq_handler_entry irq/irq_handler_exit}

ring_on() {
    mkdir "$RING"
    echo 0 >"$RING/tracing_on"
    echo "$CPUS" >"$RING/tracing_cpumask"
    echo mono >"$RING/trace_clock"
    echo 1 >"$RING/options/overwrite"
    echo "$RING_KB" >"$RING/buffer_size_kb"
    local event
    for event in $EVENTS; do
        echo 1 >"$RING/events/$event/enable"
    done
    echo 1 >"$RING/tracing_on"
}

ring_off() {
    [ -d "$RING" ] || return 0
    echo 0 >"$RING/tracing_on"
    echo 0 >"$RING/events/enable"
    rmdir "$RING"
}

# The reader: one journal follower, no polling.
watch() {
    local saves=0 last=-$QUIET_S line file matches=() unit
    for unit in $UNITS; do matches+=("_SYSTEMD_UNIT=$unit"); done
    while read -r line; do
        ((SECONDS - last >= QUIET_S)) || continue
        file=$OUT/$(date +%Y%m%d-%H%M%S)
        echo 0 >"$RING/tracing_on"
        # The ring's clock beside the wall clock, to find the moment in it.
        echo "saved $(date +%FT%T.%N) monotonic $(cut -d' ' -f1 /proc/uptime) $line" >"$file.txt"
        trace-cmd extract -B "$NAME" -o "$file.dat" >>"$file.txt" 2>&1
        saves=$((saves + 1))
        last=$SECONDS
        echo "record $saves of $MAX_SAVES: $file.dat"
        ((saves < MAX_SAVES)) || break
        # `trace-cmd extract` leaves the instance with its events off.
        ring_off
        ring_on
    # Not `-n 0`: with it the first line that matches is passed over.
    done < <(exec journalctl -q -f --since now -o cat -g "$PATTERN" "${matches[@]}")
}

start() {
    : "${UNITS:?name the units whose journal is followed}"
    if [ -d "$RING" ]; then
        echo "already on" >&2
        exit 1
    fi
    command -v trace-cmd >/dev/null
    mkdir -p "$OUT"
    trap ring_off ERR
    ring_on
    systemd-run --quiet --collect --unit="$NAME" \
        -p CPUSchedulingPolicy=idle -p IOSchedulingClass=idle -p CPUAffinity="$READER_CPUS" \
        -p RuntimeMaxSec="${HOURS}h" -p ExecStopPost="$SELF _off" \
        -E EVENTS="$EVENTS" -E CPUS="$CPUS" -E RING_KB="$RING_KB" \
        -E UNITS="$UNITS" -E OUT="$OUT" -E MAX_SAVES="$MAX_SAVES" -E QUIET_S="$QUIET_S" \
        "$SELF" _watch
    trap - ERR
    status
}

status() {
    if [ ! -d "$RING" ]; then
        echo "off"
    else
        EVENTS_ON=$(tr '\n' ' ' <"$RING/set_event")
        echo "on: tracing $(cat "$RING/tracing_on"), CPUs $(cat "$RING/tracing_cpumask"), $(cat "$RING/buffer_size_kb") KB each, $EVENTS_ON"
        systemctl show "$NAME" -p ActiveState -p ActiveEnterTimestamp -p CPUUsageNSec -p MemoryCurrent
        # How far back the ring reaches, per CPU.
        grep -HE "^(oldest event ts|now ts|entries|dropped events)" "$RING"/per_cpu/cpu*/stats |
            sed "s|^$RING/per_cpu/||" | grep -v "entries: 0$" || true
    fi
    ls -l "$OUT" 2>/dev/null || true
}

SELF=$(readlink -f "$0")
case ${1:-} in
start) start ;;
stop)
    systemctl stop "$NAME" 2>/dev/null || true
    ring_off
    status
    ;;
status) status ;;
_watch) watch ;;
_off) ring_off ;;
*)
    sed -n '2,/^set -euo/{/^#/p}' "$0" >&2
    exit 2
    ;;
esac
