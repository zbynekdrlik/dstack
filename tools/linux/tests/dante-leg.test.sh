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
# The port sets themselves are checked by crates/dstack/tests/it/dante_leg.rs.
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
# and 8092 (8898 is served here, never asked of another PC). The leg is one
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
python3 "$dir/listen.py" "$dir/here.ready" 203.0.113.1 22 8092 8897 8898 8899 &
listen_here=$!
nsenter -t "$peer" -n python3 "$dir/listen.py" "$dir/peer.ready" 203.0.113.2 22 8092 8898 &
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
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.bind((addr, 8700))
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
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.bind((src, 0))
s.settimeout(2)
s.sendto(b"ask", (dst, 8700))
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
# An audio flow goes to the port its receiver names, whatever it is (a
# Yamaha card's passes 14591, dstack #744): from a flow port every port
# passes, from a control port none of these.
for from in 14336 14591 29832 29960 31847 31879; do
    for to in 14593 20000 1900 32767; do
        got="$(python3 "$dir/udpfrom.py" 203.0.113.1 "$from" 203.0.113.2 "$to")"
        [ "$got" = "sent" ] || fail "audio from $from to the receiver's $to on the leg: $got, not sent"
    done
done
for from in 4440 4455 5353 8700 8800 14335 14592 29799 31880; do
    got="$(python3 "$dir/udpfrom.py" 203.0.113.1 "$from" 203.0.113.2 14593)"
    [ "$got" = "dropped" ] || fail "UDP out from $from to 14593 on the leg: $got, not dropped"
done
# A group is no receiver: from a flow port SSDP stays off the leg too.
ip route add 224.0.0.0/4 dev tl0 2>/dev/null || true
got="$(python3 "$dir/udpfrom.py" 203.0.113.1 29832 239.255.255.250 1900)"
[ "$got" = "dropped" ] || fail "UDP out from 29832 to SSDP's group on the leg: $got, not dropped"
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
# The veth goes first: once the peer namespace's last process ends, the
# kernel removes its end, and tl0 with it, in the background.
trap - EXIT
ip link del tl0
kill "$listen_here" "$listen_peer" "$peer" 2>/dev/null || true
wait "$listen_here" 2>/dev/null || true
wait "$listen_peer" 2>/dev/null || true
wait "$peer" 2>/dev/null || true
rm -r "$dir"

echo "dante-leg.nft: TCP in to 22, 8092 and 8898 only, out to 22 and 8092 only; UDP out to Dante's ports, from an audio port to any receiver's, answers to an asker pass"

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

# Only approved programs send on the leg (dante-leg-allow.nft, dstack #629):
# a program in one of the two dleg.slice cgroups sends, any other is
# refused (EPERM) and counted, off the leg nobody is. The cgroups are made
# by hand under names of this test (systemd's own dleg.slice, if the PC has
# one, stays as it is), so the file's system slice name is replaced.
allow="$here/../dante-leg-allow.nft"
cg=/sys/fs/cgroup
[ -e "$cg/cgroup.procs" ] || fail "no cgroup v2 hierarchy at $cg"
sys_slice="dlegtest$$.slice"
user_slice="dlegtestu$$/a/user@1.service/dleg.slice"
self="$(cut -d: -f3 /proc/self/cgroup | tail -1)"
adir="$(mktemp -d)"
leave() {
    rmdir "$cg/$sys_slice/svc" "$cg/$sys_slice" "$cg/$user_slice/svc" "$cg/$user_slice" \
        "$cg/dlegtestu$$/a/user@1.service" "$cg/dlegtestu$$/a" "$cg/dlegtestu$$" 2>/dev/null || true
    rm -rf "$adir"
}
trap leave EXIT
sed "s/\"dleg.slice\"/\"$sys_slice\"/" "$allow" >"$adir/allow.nft"
grep -q "level 1 \"$sys_slice\"" "$adir/allow.nft" || fail "the allow table names no system dleg.slice"
load_allow() { nft -D dante_leg=dl0 -D "dleg_user=\"$user_slice\"" -f "$adir/allow.nft"; }
if load_allow 2>/dev/null; then
    fail "the allow table loaded though neither slice runs"
fi
mkdir -p "$cg/$sys_slice/svc"
if load_allow 2>/dev/null; then
    fail "the allow table loaded though the user's slice does not run"
fi
mkdir -p "$cg/$user_slice/svc"
load_allow
first="$(nft list table inet dstack_dante_allow)"
load_allow
[ "$(nft list table inet dstack_dante_allow)" = "$first" ] || fail "a second load changed the allow table"
[ "$(nft list tables | grep -cx 'table inet dstack_dante_allow')" = "1" ] || fail "expected one allow table"
if nft -D dante_leg=dl0 -f "$adir/allow.nft" 2>/dev/null; then
    fail "the allow table loaded without the user's slice named"
fi
cat >"$adir/send.py" <<'PY'
import socket, sys
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.bind((sys.argv[1], 0))
s.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_IF, socket.inet_aton(sys.argv[1]))
try:
    s.sendto(b"x", (sys.argv[2], 4321))
    print("sent")
except PermissionError:
    print("refused")
PY
in_cgroup() { # <cgroup> <from> <to>: a program started in that cgroup sends
    # shellcheck disable=SC2016
    bash -c 'echo $$ >"$1/cgroup.procs" && exec python3 "$2" "$3" "$4"' _ "$cg/$1" "$adir/send.py" "$2" "$3"
}
refused() { nft list chain inet dstack_dante_allow "${1:-out}" | sed -n 's/^\t*counter packets \([0-9]*\) .* drop$/\1/p'; }
for to in 239.69.1.2 192.0.2.9; do
    [ "$(in_cgroup "$sys_slice/svc" 192.0.2.1 "$to")" = "sent" ] || fail "an approved system service was refused to $to"
    [ "$(in_cgroup "$user_slice/svc" 192.0.2.1 "$to")" = "sent" ] || fail "an approved user service was refused to $to"
done
[ "$(refused)" = "0" ] || fail "the allow table counted a refusal before any foreign send: $(refused)"
for to in 239.69.1.2 192.0.2.9; do
    [ "$(in_cgroup "$self" 192.0.2.1 "$to")" = "refused" ] || fail "a program that is not approved sent on the leg to $to"
done
[ "$(refused)" = "2" ] || fail "expected 2 counted refusals, got $(refused)"
[ "$(in_cgroup "$self" 198.51.100.1 239.69.1.2)" = "sent" ] || fail "a program was refused off the leg"
# A service that ends and starts gets a new cgroup; its slice stays.
rmdir "$cg/$sys_slice/svc" "$cg/$user_slice/svc"
mkdir "$cg/$sys_slice/svc" "$cg/$user_slice/svc"
[ "$(in_cgroup "$sys_slice/svc" 192.0.2.1 239.69.1.2)" = "sent" ] || fail "a restarted system service was refused"
[ "$(in_cgroup "$user_slice/svc" 192.0.2.1 239.69.1.2)" = "sent" ] || fail "a restarted user service was refused"
# What an unapproved program and the kernel may still do on the leg, and a
# guest routed onto it: a second namespace is the PC at the other end (al1),
# a third the guest (gl1) behind this one.
unshare --net sleep 300 & far=$!
unshare --net sleep 300 & guest=$!
trap 'ip link del al0 2>/dev/null || true; ip link del gl0 2>/dev/null || true; kill "$far" "$guest" ${far_listen:-} 2>/dev/null || true; leave' EXIT
for p in "$far" "$guest"; do
    for _ in $(seq 100); do
        [ "$(readlink "/proc/$p/ns/net")" != "$(readlink /proc/self/ns/net)" ] && break
        sleep 0.05
    done
done
ip link add al0 type veth peer name al1
ip link set al1 netns "$far"
ip link add gl0 type veth peer name gl1
ip link set gl1 netns "$guest"
ip addr add 203.0.113.1/24 dev al0
ip link set al0 up
ip addr add 198.18.0.1/24 dev gl0
ip link set gl0 up
nsenter -t "$far" -n sh -ec 'ip link set lo up; ip addr add 203.0.113.2/24 dev al1; ip link set al1 up; ip route add 198.18.0.0/24 via 203.0.113.1'
nsenter -t "$guest" -n sh -ec 'ip link set lo up; ip addr add 198.18.0.2/24 dev gl1; ip link set gl1 up; ip route add 203.0.113.0/24 via 198.18.0.1'
echo 1 >/proc/sys/net/ipv4/ip_forward
# The notrack table of the checks above names another leg: al0 is untracked by it.
nft delete table inet dstack_dante_leg_notrack 2>/dev/null || true
nft -D dante_leg=al0 -D "dleg_user=\"$user_slice\"" -f "$adir/allow.nft"
cat >"$adir/net.py" <<'PY'
# serve <address> <port>..: answers each TCP connection with "hello";
# tcp <address> <port>, ping <address>, udp <address> <port>, join <address>: one try.
import socket, struct, sys, threading
what, addr, ports = sys.argv[1], sys.argv[2], [int(p) for p in sys.argv[3:]]
def serve(port):
    s = socket.create_server((addr, port))
    print("ready", flush=True)
    while True:
        c, _ = s.accept()
        c.sendall(b"hello")
        c.close()
if what == "serve":
    for p in ports:
        threading.Thread(target=serve, args=(p,)).start()
elif what == "tcp":
    try:
        c = socket.create_connection((addr, ports[0]), timeout=2)
        print("answered" if c.recv(9) == b"hello" else "no answer")
    except OSError:
        print("no answer")
elif what == "ping":
    s = socket.socket(socket.AF_INET, socket.SOCK_RAW, socket.IPPROTO_ICMP)
    s.settimeout(2)
    body = struct.pack("!BBHHH", 8, 0, 0, 1, 1)
    total = sum(struct.unpack("!4H", body))
    total = (total >> 16) + (total & 0xFFFF)
    try:
        s.sendto(struct.pack("!BBHHH", 8, 0, ~total & 0xFFFF, 1, 1), (addr, 0))
        s.recvfrom(100)
        print("answered")
    except OSError:
        print("no answer")
elif what == "udp":
    socket.socket(socket.AF_INET, socket.SOCK_DGRAM).sendto(b"x", (addr, ports[0]))
elif what == "join":
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.IPPROTO_IP, socket.IP_ADD_MEMBERSHIP, socket.inet_aton("239.69.7.7") + socket.inet_aton(addr))
    threading.Event().wait(2)
PY
ready() { # <file> <lines>
    for _ in $(seq 100); do
        [ "$(grep -c ready "$1")" = "$2" ] && return
        sleep 0.05
    done
    fail "the listeners of $1 did not start"
}
nsenter -t "$far" -n python3 "$adir/net.py" serve 203.0.113.2 22 8092 5000 >"$adir/far.ready" &
far_listen="$!"
python3 "$adir/net.py" serve 203.0.113.1 8898 >"$adir/here.ready" &
far_listen="$far_listen $!"
nsenter -t "$guest" -n python3 "$adir/net.py" serve 198.18.0.2 8080 >"$adir/guest.ready" &
far_listen="$far_listen $!"
ready "$adir/far.ready" 3
ready "$adir/here.ready" 1
ready "$adir/guest.ready" 1
[ "$(nsenter -t "$far" -n python3 "$adir/net.py" tcp 203.0.113.1 8898)" = "answered" ] || fail "an answer on accepted TCP was refused"
[ "$(python3 "$adir/net.py" ping 203.0.113.2)" = "answered" ] || fail "a ping was refused"
for port in 22 8092; do
    [ "$(python3 "$adir/net.py" tcp 203.0.113.2 "$port")" = "answered" ] || fail "an admin's TCP $port out was refused"
done
python3 "$adir/net.py" join 203.0.113.1
[ "$(refused)" = "0" ] || fail "an IGMP join, a ping or an accepted connection's answer was refused: $(refused)"
[ "$(python3 "$adir/net.py" tcp 203.0.113.2 5000)" = "no answer" ] || fail "an unapproved program opened TCP on the leg"
[ "$(refused)" -ge 1 ] || fail "the refused TCP was not counted"
python3 - <<'PY' || fail "a DHCP request was refused"
import socket
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.bind(("203.0.113.1", 68))
s.sendto(b"x", ("203.0.113.2", 67))
PY
# The guest: what it sends to the leg is dropped, its answer passes.
[ "$(nsenter -t "$far" -n python3 "$adir/net.py" tcp 198.18.0.2 8080)" = "answered" ] || fail "a guest's answer was dropped"
[ "$(refused forward)" = "0" ] || fail "the forward chain counted before any foreign packet"
nsenter -t "$guest" -n python3 "$adir/net.py" udp 203.0.113.2 4321
[ "$(refused forward)" = "1" ] || fail "a guest's packet left on the leg"
[ "$(nsenter -t "$guest" -n python3 "$adir/net.py" tcp 203.0.113.2 22)" = "no answer" ] || fail "a guest opened TCP on the leg"
# The PC as the tailnet's relay to the Dante network (dstack #629): from
# tailscale0 an admin's ssh, the remoteos MCP and a ping pass; nothing else.
ip link set gl0 down
ip link set gl0 name tailscale0
ip link set tailscale0 up
trap 'ip link del al0 2>/dev/null || true; ip link del tailscale0 2>/dev/null || true; kill "$far" "$guest" ${far_listen:-} 2>/dev/null || true; leave' EXIT
before="$(refused forward)"
for port in 22 8092; do
    [ "$(nsenter -t "$guest" -n python3 "$adir/net.py" tcp 203.0.113.2 "$port")" = "answered" ] || fail "an admin's TCP $port through the relay was dropped"
done
[ "$(nsenter -t "$guest" -n python3 "$adir/net.py" ping 203.0.113.2)" = "answered" ] || fail "an admin's ping through the relay was dropped"
[ "$(refused forward)" = "$before" ] || fail "an admin's packet through the relay was counted as refused"
[ "$(nsenter -t "$guest" -n python3 "$adir/net.py" tcp 203.0.113.2 5000)" = "no answer" ] || fail "the relay passed another TCP port"
before="$(refused forward)"
nsenter -t "$guest" -n python3 "$adir/net.py" udp 203.0.113.2 4321
[ "$(refused forward)" = "$((before + 1))" ] || fail "the relay passed a tailnet program's UDP to the leg"
ip link del al0
ip link del tailscale0
# The port filter is another table: it stays when this one goes.
nft -D dante_leg=dl0 -f "$rules"
nft delete table inet dstack_dante_allow
nft list tables | grep -qx 'table inet dstack_dante_leg' || fail "the allow table's removal took the port filter"

echo "dante-leg-allow.nft: only programs in the two slices send on the leg, over a service's restart; others and a routed guest are refused and counted"
