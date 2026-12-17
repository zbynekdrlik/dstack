#!/bin/bash
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# The generic Dante-leg filter (tools/linux/dante-leg.nft, dstack #264)
# loaded in a private network namespace (run as root, CI's linux-tools
# job): it loads, a second load replaces it (one table, the same rules), a
# load without the interface fails and leaves the loaded table as it was.
# The same for dante-leg-notrack.nft, which must also untrack every packet
# not on the leg and leave the leg's packets tracked. And dante-mdns-cap.nft
# (the one-leg PC's cap only, #288): it loads with no interface, reloads,
# sits beside dante-leg.nft, and caps mDNS out on any interface.
# The port sets themselves are checked by crates/dstack/tests/dante_leg.rs.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
rules="$here/../dante-leg.nft"
notrack="$here/../dante-leg-notrack.nft"
mdns_cap="$here/../dante-mdns-cap.nft"

if [ "${1:-}" != "--inside" ]; then
    exec unshare --net bash "$0" --inside
fi

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

nft -D dante_leg=lo -f "$rules"
first="$(nft list table inet dstack_dante_leg)"
nft -D dante_leg=lo -f "$rules"
second="$(nft list table inet dstack_dante_leg)"
[ "$first" = "$second" ] || fail "a second load changed the table"
tables="$(nft list tables | grep -cx 'table inet dstack_dante_leg' || true)"
[ "$tables" = "1" ] || fail "expected one dstack_dante_leg table, got $tables"
grep -q 'iifname != "lo" accept' <<<"$second" || fail "the interface did not reach the in chain"
grep -q '29800-31879' <<<"$second" || fail "the dstack flow range is not in the set"

if nft -f "$rules" 2>/dev/null; then
    fail "a load without -D dante_leg=<iface> succeeded"
fi
after="$(nft list table inet dstack_dante_leg)"
[ "$after" = "$second" ] || fail "a failed load changed the table"

echo "dante-leg.nft: loads, reloads idempotently, refuses a load without the interface"

# TCP on the leg (#239, #264): in only to 22 (ssh), 8092 (the remoteos MCP)
# and 8898 (dsync's status, read by dsync#179's node watch); out only to 22
# and 8092 (8898 is served here, never asked of another PC). Bome Network's
# MIDI 37000 both ways (owner 17.12.2026, #609), its neighbours 36999 and
# 37001 neither way. The leg is one
# end of a veth pair (TEST-NET-3), the other end in a peer namespace with no
# filter. A connect that gets no answer was dropped; a listener on every
# port tried tells a drop from a refusal. The reply to an accepted inbound
# connect leaves through chain out (established), so "open" proves it too.
dir="$(mktemp -d)"
cat >"$dir/listen.py" <<'PY'
import select, socket, sys, time
ready, addr, ports = sys.argv[1], sys.argv[2], [int(p) for p in sys.argv[3:]]
socks = []
for p in ports:
    s = socket.socket()
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind((addr, p))
    s.listen(8)
    socks.append(s)
open(ready, "w").close()
end = time.monotonic() + 60
while time.monotonic() < end:
    for s in select.select(socks, [], [], 0.1)[0]:
        s.accept()[0].close()
PY
cat >"$dir/connect.py" <<'PY'
import socket, sys
src, dst, port = sys.argv[1], sys.argv[2], int(sys.argv[3])
s = socket.socket()
s.bind((src, 0))
s.settimeout(1.0)
try:
    s.connect((dst, port))
    print("open")
except ConnectionRefusedError:
    print("refused")
except (TimeoutError, PermissionError):
    print("dropped")
except OSError as e:
    print(f"error {e.errno} {e.strerror}")
PY
unshare --net sleep 120 &
peer=$!
for _ in $(seq 100); do
    [ "$(readlink "/proc/$peer/ns/net")" != "$(readlink /proc/self/ns/net)" ] && break
    sleep 0.05
done
[ "$(readlink "/proc/$peer/ns/net")" != "$(readlink /proc/self/ns/net)" ] || fail "the peer namespace did not start"
ip link add tl0 type veth peer name tl1
ip link set tl1 netns "$peer"
ip addr add 203.0.113.1/24 dev tl0
ip link set tl0 up
nsenter -t "$peer" -n ip link set lo up
nsenter -t "$peer" -n ip addr add 203.0.113.2/24 dev tl1
nsenter -t "$peer" -n ip link set tl1 up
nft -D dante_leg=tl0 -f "$rules"
python3 "$dir/listen.py" "$dir/here.ready" 203.0.113.1 22 8092 8897 8898 8899 36999 37000 37001 &
listen_here=$!
nsenter -t "$peer" -n python3 "$dir/listen.py" "$dir/peer.ready" 203.0.113.2 22 8092 8898 36999 37000 37001 &
listen_peer=$!
# A failed check below leaves no process or veth behind.
trap 'ip link del tl0 2>/dev/null || true; kill "$listen_here" "$listen_peer" "$peer" 2>/dev/null || true' EXIT
for _ in $(seq 100); do
    [ -e "$dir/here.ready" ] && [ -e "$dir/peer.ready" ] && break
    sleep 0.05
done
if [ ! -e "$dir/here.ready" ] || [ ! -e "$dir/peer.ready" ]; then
    fail "the TCP listeners did not start"
fi
for port in 22 8092 8898; do
    got="$(nsenter -t "$peer" -n python3 "$dir/connect.py" 203.0.113.2 203.0.113.1 "$port")"
    [ "$got" = "open" ] || fail "TCP in to $port on the leg: $got, not open"
done
for port in 8897 8899; do
    got="$(nsenter -t "$peer" -n python3 "$dir/connect.py" 203.0.113.2 203.0.113.1 "$port")"
    [ "$got" = "dropped" ] || fail "TCP in to $port on the leg: $got, not dropped"
done
for port in 22 8092; do
    got="$(python3 "$dir/connect.py" 203.0.113.1 203.0.113.2 "$port")"
    [ "$got" = "open" ] || fail "TCP out to $port on the leg: $got, not open"
done
got="$(python3 "$dir/connect.py" 203.0.113.1 203.0.113.2 8898)"
[ "$got" = "dropped" ] || fail "TCP out to 8898 on the leg: $got, not dropped"
# Bome Network's MIDI: TCP 37000 in to this PC's listener (its SYN-ACK
# leaves as established) and out to the peer's; 36999 and 37001 neither.
got="$(nsenter -t "$peer" -n python3 "$dir/connect.py" 203.0.113.2 203.0.113.1 37000)"
[ "$got" = "open" ] || fail "TCP in to Bome Network's 37000 on the leg: $got, not open"
got="$(python3 "$dir/connect.py" 203.0.113.1 203.0.113.2 37000)"
[ "$got" = "open" ] || fail "TCP out to Bome Network's 37000 on the leg: $got, not open"
for port in 36999 37001; do
    got="$(nsenter -t "$peer" -n python3 "$dir/connect.py" 203.0.113.2 203.0.113.1 "$port")"
    [ "$got" = "dropped" ] || fail "TCP in to $port on the leg: $got, not dropped"
    got="$(python3 "$dir/connect.py" 203.0.113.1 203.0.113.2 "$port")"
    [ "$got" = "dropped" ] || fail "TCP out to $port on the leg: $got, not dropped"
done
# UDP out is an allow list too (dstack #609): a datagram to a Dante port
# leaves, one to any other port (NDI's 5960, 5354) is dropped in the output
# hook (the send fails with EPERM); a reply from 8700 to an asker's
# ephemeral port leaves (established), as an ARC/info answer to Dante
# Controller does.
cat >"$dir/udp.py" <<'PY'
import socket, sys
src, dst, port = sys.argv[1], sys.argv[2], int(sys.argv[3])
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.bind((src, 0))
try:
    s.sendto(b"x", (dst, port))
    print("sent")
except PermissionError:
    print("dropped")
PY
cat >"$dir/answer.py" <<'PY'
import socket, sys
ready, addr = sys.argv[1], sys.argv[2]
port = int(sys.argv[3]) if len(sys.argv) > 3 else 8700
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.bind((addr, port))
s.settimeout(10)
open(ready, "w").close()
data, peer = s.recvfrom(64)
try:
    s.sendto(b"answer", peer)
    print("answered")
except PermissionError:
    print("dropped")
PY
cat >"$dir/ask.py" <<'PY'
import socket, sys
src, dst = sys.argv[1], sys.argv[2]
port = int(sys.argv[3]) if len(sys.argv) > 3 else 8700
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.bind((src, 0))
s.settimeout(2)
s.sendto(b"ask", (dst, port))
try:
    print(s.recvfrom(64)[0].decode())
except TimeoutError:
    print("no answer")
PY
for port in 4440 8700 319 29800 14336; do
    got="$(python3 "$dir/udp.py" 203.0.113.1 203.0.113.2 "$port")"
    [ "$got" = "sent" ] || fail "UDP out to Dante's port $port on the leg: $got, not sent"
done
for port in 5960 5354 9999 1900; do
    got="$(python3 "$dir/udp.py" 203.0.113.1 203.0.113.2 "$port")"
    [ "$got" = "dropped" ] || fail "UDP out to $port on the leg: $got, not dropped"
done
# From a Dante port only to an asker's ephemeral port (32768-65535, both
# OSes' ranges): an answer leaves, any other datagram from a Dante port
# (5960, 1900) is dropped (#610's second review).
cat >"$dir/udpfrom.py" <<'PY'
import socket, sys
src, sport, dst, port = sys.argv[1], int(sys.argv[2]), sys.argv[3], int(sys.argv[4])
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind((src, sport))
try:
    s.sendto(b"x", (dst, port))
    print("sent")
except PermissionError:
    print("dropped")
PY
for to in 50000 64000 33000; do
    got="$(python3 "$dir/udpfrom.py" 203.0.113.1 8701 203.0.113.2 "$to")"
    [ "$got" = "sent" ] || fail "UDP out from 8701 to the ephemeral $to on the leg: $got, not sent"
done
for to in 5960 1900 9999 32767; do
    got="$(python3 "$dir/udpfrom.py" 203.0.113.1 8701 203.0.113.2 "$to")"
    [ "$got" = "dropped" ] || fail "UDP out from 8701 to $to on the leg: $got, not dropped"
done
for to in 32768 65535; do
    got="$(python3 "$dir/udpfrom.py" 203.0.113.1 8701 203.0.113.2 "$to")"
    [ "$got" = "sent" ] || fail "UDP out from 8701 to $to (the asker range's edge): $got, not sent"
done
# A non-Dante source port is no answer: to an ephemeral port it is dropped.
got="$(python3 "$dir/udpfrom.py" 203.0.113.1 9999 203.0.113.2 50000)"
[ "$got" = "dropped" ] || fail "UDP out from 9999 to 50000 on the leg: $got, not dropped"
# DHCP: the client's 68 to a server's 67 only; 67 from another port is
# no DHCP and is dropped.
got="$(python3 "$dir/udpfrom.py" 203.0.113.1 68 203.0.113.2 67)"
[ "$got" = "sent" ] || fail "UDP out from DHCP's 68 to 67 on the leg: $got, not sent"
got="$(python3 "$dir/udpfrom.py" 203.0.113.1 9998 203.0.113.2 67)"
[ "$got" = "dropped" ] || fail "UDP out from 9998 to 67 on the leg: $got, not dropped"
# A group address is no pass by itself: SSDP, LLMNR and WS-Discovery to
# their groups are dropped; Dante's ports to its groups leave (#609 review).
ip route add 224.0.0.0/4 dev tl0 2>/dev/null || true
for to in 239.255.255.250:1900 224.0.0.252:5355 239.255.255.250:3702 224.0.0.1:631 224.0.0.250:9; do
    got="$(python3 "$dir/udp.py" 203.0.113.1 "${to%:*}" "${to#*:}")"
    [ "$got" = "dropped" ] || fail "UDP out to the group $to on the leg: $got, not dropped"
done
for to in 224.0.1.129:319 224.0.0.231:8702 224.0.0.233:8708 239.69.1.2:4321 224.0.0.251:5353; do
    got="$(python3 "$dir/udp.py" 203.0.113.1 "${to%:*}" "${to#*:}")"
    [ "$got" = "sent" ] || fail "UDP out to Dante's group $to on the leg: $got, not sent"
done
python3 "$dir/answer.py" "$dir/answer.ready" 203.0.113.1 >"$dir/answer.out" &
answer=$!
for _ in $(seq 100); do [ -e "$dir/answer.ready" ] && break; sleep 0.05; done
got="$(nsenter -t "$peer" -n python3 "$dir/ask.py" 203.0.113.2 203.0.113.1)"
wait "$answer" || true
[ "$got" = "answer" ] || fail "an answer from 8700 to the asker's ephemeral port: $got ($(cat "$dir/answer.out"))"
# Bome Network's MIDI, UDP 37000 (owner 17.12.2026, #609): out to the
# peer's 37000 from any port; in to this PC's 37000, whose answer to the
# asker's ephemeral port leaves (established). 36999 and 37001 neither
# way, and 37000 is no Dante port: from it to an ephemeral port unasked
# is dropped.
got="$(python3 "$dir/udp.py" 203.0.113.1 203.0.113.2 37000)"
[ "$got" = "sent" ] || fail "UDP out to Bome Network's 37000 on the leg: $got, not sent"
got="$(python3 "$dir/udpfrom.py" 203.0.113.1 37000 203.0.113.2 37000)"
[ "$got" = "sent" ] || fail "UDP out from 37000 to Bome Network's 37000 on the leg: $got, not sent"
for port in 36999 37001; do
    got="$(python3 "$dir/udp.py" 203.0.113.1 203.0.113.2 "$port")"
    [ "$got" = "dropped" ] || fail "UDP out to $port on the leg: $got, not dropped"
done
got="$(python3 "$dir/udpfrom.py" 203.0.113.1 37000 203.0.113.2 50000)"
[ "$got" = "dropped" ] || fail "UDP out from 37000 to the ephemeral 50000 unasked: $got, not dropped"
rm -f "$dir/answer.ready"
python3 "$dir/answer.py" "$dir/answer.ready" 203.0.113.1 37000 >"$dir/answer.out" &
answer=$!
for _ in $(seq 100); do [ -e "$dir/answer.ready" ] && break; sleep 0.05; done
got="$(nsenter -t "$peer" -n python3 "$dir/ask.py" 203.0.113.2 203.0.113.1 37000)"
wait "$answer" || true
[ "$got" = "answer" ] || fail "UDP in to Bome Network's 37000 and its answer: $got ($(cat "$dir/answer.out"))"
cat >"$dir/udprecv.py" <<'PY'
import socket, sys
ready, addr, port = sys.argv[1], sys.argv[2], int(sys.argv[3])
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.bind((addr, port))
s.settimeout(2)
open(ready, "w").close()
try:
    s.recvfrom(64)
    print("got")
except TimeoutError:
    print("nothing")
PY
for port in 36999 37001; do
    rm -f "$dir/recv.ready"
    python3 "$dir/udprecv.py" "$dir/recv.ready" 203.0.113.1 "$port" >"$dir/recv.out" &
    recv=$!
    for _ in $(seq 100); do [ -e "$dir/recv.ready" ] && break; sleep 0.05; done
    sent="$(nsenter -t "$peer" -n python3 "$dir/udp.py" 203.0.113.2 203.0.113.1 "$port")"
    [ "$sent" = "sent" ] || fail "the peer could not send to $port: $sent"
    wait "$recv" || true
    [ "$(cat "$dir/recv.out")" = "nothing" ] || fail "UDP in to $port on the leg: $(cat "$dir/recv.out"), not dropped"
done
# The veth goes first: once the peer namespace's last process ends, the
# kernel removes its end, and tl0 with it, in the background.
trap - EXIT
ip link del tl0
kill "$listen_here" "$listen_peer" "$peer" 2>/dev/null || true
wait "$listen_here" 2>/dev/null || true
wait "$listen_peer" 2>/dev/null || true
wait "$peer" 2>/dev/null || true
rm -r "$dir"

echo "dante-leg.nft: TCP in to 22, 8092 and 8898 only, out to 22 and 8092 only; UDP out to Dante's ports only, answers to an asker pass; Bome Network's TCP and UDP 37000 both ways, 36999 and 37001 neither"

# The notrack table, with a dummy interface as the leg (192.0.2.0/24 is
# TEST-NET-1) and lo as the other NIC.
ip link set lo up
ip link add dl0 type dummy
ip addr add 192.0.2.1/24 dev dl0
ip link set dl0 up
nft -D dante_leg=dl0 -f "$rules"
nft -D dante_leg=dl0 -f "$notrack"
first="$(nft list table inet dstack_dante_leg_notrack)"
nft -D dante_leg=dl0 -f "$notrack"
second="$(nft list table inet dstack_dante_leg_notrack)"
[ "$first" = "$second" ] || fail "a second load changed the notrack table"
tables="$(nft list tables | grep -cx 'table inet dstack_dante_leg_notrack' || true)"
[ "$tables" = "1" ] || fail "expected one dstack_dante_leg_notrack table, got $tables"
grep -q 'iifname != "dl0" notrack' <<<"$second" || fail "the interface did not reach raw_pre"
grep -q 'oifname != "dl0" notrack' <<<"$second" || fail "the interface did not reach raw_out"
if nft -f "$notrack" 2>/dev/null; then
    fail "a load of the notrack table without -D dante_leg=<iface> succeeded"
fi
[ "$(nft list table inet dstack_dante_leg_notrack)" = "$second" ] ||
    fail "a failed load changed the notrack table"

# A test-only table counts what conntrack made of each packet, after it.
nft -f - <<'RULES'
table inet probe {
	counter lo_untracked {}
	counter lo_tracked {}
	counter leg_untracked {}
	counter leg_tracked {}
	chain out {
		type filter hook output priority filter + 10; policy accept;
		oifname "lo" ct state untracked counter name lo_untracked
		oifname "lo" ct state new,established counter name lo_tracked
		oifname "dl0" ct state untracked counter name leg_untracked
		oifname "dl0" ct state new,established counter name leg_tracked
	}
}
RULES
ping -c 2 -W 1 127.0.0.1 >/dev/null
# The dummy leg drops what it sends, so the ping gets no answer.
ping -c 2 -W 1 192.0.2.2 >/dev/null || true
packets() {
    nft list counter inet probe "$1" | sed -n 's/.*packets \([0-9]*\).*/\1/p'
}
[ "$(packets lo_untracked)" -ge 2 ] || fail "lo (not the leg) was not untracked"
[ "$(packets lo_tracked)" = "0" ] || fail "lo (not the leg) was tracked"
[ "$(packets leg_tracked)" -ge 2 ] || fail "the leg was not tracked"
[ "$(packets leg_untracked)" = "0" ] || fail "the leg was untracked"

echo "dante-leg-notrack.nft: loads, reloads idempotently, refuses a load without the interface, untracks only off the leg"

# The mDNS caps (dstack #288) on the dummy leg: the host's own mDNS
# answers to the group pass up to the burst (200) and 50/s, past that they
# are dropped and counted; queries (DNS QR bit 0) have a cap of their own,
# 10/s past a burst of 50, which never touches answers. Other UDP to the
# group and mDNS off the leg are never capped. A drop in the output hook
# fails the send (EPERM), so the sender counts what passed.
ip route add 224.0.0.0/4 dev dl0
nft -D dante_leg=dl0 -f "$rules"
send() { # <from address> <port> <datagrams> <query|answer> [per second; flat out without]: prints how many were sent
    python3 - "$@" <<'PY'
import socket, sys, time
src, port, n, kind = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
rate = float(sys.argv[5]) if len(sys.argv) > 5 else 0.0
# A DNS header (id 0, flags: QR=1 AA=1 for an answer, 0 for a query, no
# records), padded to 100 bytes.
flags = {"answer": b"\x84\x00", "query": b"\x00\x00"}[kind]
payload = (b"\0\0" + flags + b"\0" * 8).ljust(100, b"\0")
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.bind((src, 0))
s.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_IF, socket.inet_aton(src))
s.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_LOOP, 0)
sent = 0
start = time.monotonic()
for i in range(n):
    if rate > 0:
        wait = start + i / rate - time.monotonic()
        if wait > 0:
            time.sleep(wait)
    try:
        s.sendto(payload, ("224.0.0.251", port))
        sent += 1
    except PermissionError:
        pass
print(sent)
PY
}
cap_counter() { # <table> <rate>/<burst> text of the rule: prints its counter's packets
    nft list chain inet "$1" out |
        sed -n "s/.*limit rate over $2 packets counter packets \([0-9]*\).*/\1/p"
}
capped() { cap_counter dstack_dante_leg '50\/second burst 200'; }
queries_capped() { cap_counter dstack_dante_leg '10\/second burst 50'; }
[ "$(queries_capped)" = "0" ] || fail "the mDNS query cap rule is missing or counted before any send"
[ "$(capped)" = "0" ] || fail "the mDNS cap rule is missing or counted before any send"
[ "$(send 192.0.2.1 5353 20 answer)" = "20" ] || fail "normal mDNS announces on the leg were dropped"
[ "$(send 192.0.2.1 5353 5 query)" = "5" ] || fail "normal mDNS queries on the leg were dropped"
[ "$(queries_capped)" = "0" ] || fail "the mDNS query cap dropped normal queries"
[ "$(capped)" = "0" ] || fail "the mDNS cap dropped normal announces"

# A querier at 40/s for 6 s (#285's rate): the 45 burst tokens left, then
# 10/s, so about 105 of 240 pass.
queries="$(send 192.0.2.1 5353 240 query 40)"
[ "$queries" -ge 80 ] || fail "the query flood passed $queries of 240, under the burst and 10/s"
[ "$queries" -le 130 ] || fail "the query flood passed $queries of 240: queries not capped at 10/s"
[ "$(queries_capped)" = "$((240 - queries))" ] ||
    fail "the query cap's counter $(queries_capped) is not the $((240 - queries)) dropped"
[ "$(capped)" = "0" ] || fail "the 50/s cap dropped queries under it"
# The query cap is spent now; an answer burst of 30 in 100 ms passes whole.
[ "$(send 192.0.2.1 5353 30 answer 300)" = "30" ] || fail "an answer burst was dropped"
[ "$(queries_capped)" = "$((240 - queries))" ] || fail "the query cap counted answers"
[ "$(capped)" = "0" ] || fail "the 50/s cap dropped an answer burst of 30"

echo "dante-leg.nft: mDNS queries capped at 10/s ($queries of 240 at 40/s passed), an answer burst of 30 in 100 ms passed"

# The answer cap, from a fresh load (full buckets).
nft -D dante_leg=dl0 -f "$rules"
flood="$(send 192.0.2.1 5353 3000 answer)"
[ "$flood" -ge 180 ] || fail "the flood passed $flood mDNS datagrams, under the burst"
[ "$flood" -le 1000 ] || fail "the flood passed $flood of 3000 mDNS datagrams: not capped"
[ "$(capped)" = "$((3000 - flood))" ] || fail "the cap's counter $(capped) is not the $((3000 - flood)) dropped"
[ "$(queries_capped)" = "0" ] || fail "the query cap counted answers"
# UDP to the group on another port is not the caps' (their counters stay)
# but no Dante port either: the leg's allow list drops it (#609).
before_caps="$(capped)"
[ "$(send 192.0.2.1 5354 3000 query)" = "0" ] || fail "UDP to the group on a non-Dante port left the leg"
[ "$(capped)" = "$before_caps" ] || fail "the mDNS cap counted UDP to another port"
# Another NIC (TEST-NET-2); the sender's IP_MULTICAST_IF picks it.
ip link add dl1 type dummy
ip addr add 198.51.100.1/24 dev dl1
ip link set dl1 up
[ "$(send 198.51.100.1 5353 3000 answer)" = "3000" ] || fail "mDNS answers off the leg were capped"
[ "$(send 198.51.100.1 5353 3000 query)" = "3000" ] || fail "mDNS queries off the leg were capped"
sleep 1
[ "$(send 192.0.2.1 5353 5 answer)" = "5" ] || fail "mDNS announces a second after a flood were dropped"

echo "dante-leg.nft: the leg's own mDNS out is capped (flood dropped and counted), announces and other traffic pass"

# The one-leg PC's cap only (dante-mdns-cap.nft, #288): no interface to
# name, its own table (beside dante-leg.nft's), the same two caps on every
# interface. dante-leg.nft's table is removed after the side-by-side check,
# so only this table's caps count what follows.
nft -f "$mdns_cap"
first="$(nft list table inet dstack_mdns_cap)"
nft -f "$mdns_cap"
second="$(nft list table inet dstack_mdns_cap)"
[ "$first" = "$second" ] || fail "a second load changed the mDNS cap table"
tables="$(nft list tables | grep -cx 'table inet dstack_mdns_cap' || true)"
[ "$tables" = "1" ] || fail "expected one dstack_mdns_cap table, got $tables"
nft list tables | grep -qx 'table inet dstack_dante_leg' || fail "the mDNS cap load removed dante-leg.nft's table"
nft delete table inet dstack_dante_leg
nft -f "$mdns_cap"
[ "$(cap_counter dstack_mdns_cap '10\/second burst 50')" = "0" ] || fail "the one-leg query cap is missing or counted before any send"
[ "$(cap_counter dstack_mdns_cap '50\/second burst 200')" = "0" ] || fail "the one-leg cap is missing or counted before any send"
# On the second NIC (dl1): with no leg condition, the cap holds there too.
[ "$(send 198.51.100.1 5353 20 answer)" = "20" ] || fail "normal mDNS announces were dropped by the one-leg cap"
[ "$(send 198.51.100.1 5353 5 query)" = "5" ] || fail "normal mDNS queries were dropped by the one-leg cap"
queries="$(send 198.51.100.1 5353 240 query 40)"
[ "$queries" -ge 80 ] || fail "one-leg: the query flood passed $queries of 240, under the burst and 10/s"
[ "$queries" -le 130 ] || fail "one-leg: the query flood passed $queries of 240: queries not capped at 10/s"
[ "$(cap_counter dstack_mdns_cap '10\/second burst 50')" = "$((240 - queries))" ] ||
    fail "one-leg: the query cap's counter is not the $((240 - queries)) dropped"
[ "$(send 198.51.100.1 5353 30 answer 300)" = "30" ] || fail "one-leg: an answer burst was dropped"
[ "$(cap_counter dstack_mdns_cap '50\/second burst 200')" = "0" ] || fail "one-leg: the 50/s cap dropped queries or an answer burst under it"
nft -f "$mdns_cap"
flood="$(send 198.51.100.1 5353 3000 answer)"
[ "$flood" -ge 180 ] || fail "one-leg: the flood passed $flood mDNS datagrams, under the burst"
[ "$flood" -le 1000 ] || fail "one-leg: the flood passed $flood of 3000 mDNS datagrams: not capped"
[ "$(cap_counter dstack_mdns_cap '50\/second burst 200')" = "$((3000 - flood))" ] ||
    fail "one-leg: the cap's counter is not the $((3000 - flood)) dropped"
[ "$(send 198.51.100.1 5354 3000 query)" = "3000" ] || fail "one-leg: UDP to the group on another port was capped"
# And on the other NIC (dl0) the same caps, from a fresh load.
nft -f "$mdns_cap"
leg_flood="$(send 192.0.2.1 5353 3000 answer)"
[ "$leg_flood" -ge 180 ] || fail "one-leg: the flood on dl0 passed $leg_flood mDNS datagrams, under the burst"
[ "$leg_flood" -le 1000 ] || fail "one-leg: the flood on dl0 passed $leg_flood of 3000: not capped"

echo "dante-mdns-cap.nft: loads with no interface, reloads idempotently, sits beside dante-leg.nft, caps queries ($queries of 240 at 40/s passed) and all mDNS ($flood of 3000 passed) on every interface, other UDP passes"
