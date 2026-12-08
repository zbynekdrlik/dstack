---
paths:
  - "crates/dstack/src/resend.rs"
  - "crates/dstack/src/resend/**"
  - "crates/dstack/src/daemon/media/tests/resend.rs"
  - "crates/dstack/src/media/tx/tests/resend.rs"
  - "crates/dstack/src/device/ports.rs"
---

# Resend on request between dstack devices (dstack #524)

- **The sender's half is v0.6.261** (`dstack::resend`); the receiver's half (dlink RX asking, the per-link switch, the counters) is #524's next lines. Design: issuecomment-7276026719 (rules 1-7), the build note issuecomment-7509451721 and its update after review.
- **One port per device, both roles:** `31848 + k` (`ports::resend_port`), right after the flow range; the leg filters' dstack range is 29800-31879. The ports live in three places that change together: `device/ports.rs`, `tools/linux/dante-leg.nft` + `tools/windows/dante-leg.ps1` (and its Pester test's complement list), `tests/dante_leg.rs`. A receiver asks FROM its own resend port, and the server replies FROM its own (one socket, a 1 MB send buffer; on Windows `recv::within` leaves it non-blocking, so a send that would block is counted, never waited for). Neither side then depends on conntrack.
- **Served by default only on the `normal` profile** (`ports::resend_serving`): a `low_latency` device (dasio, gen3) serves only with `resend_serve = true`, since its thread runs at the RX thread's priority (above the pump on Linux, equal on Windows). The 8.12.2026 mbc-snv trial measured reply time with a separate trial process; it is not proof for the server inside dasio.
- **The server sends only replies, only to an address one of our flows goes to**: a HELLO from any other address gets nothing (`strangers`), a NoFlow WELCOME only goes to one of our receivers, only the lease's asker renews it (`held` otherwise), and every datagram first ends the leases that are over (`Server::expire` inside `on_datagram`), so a replaced lease always logs its end.
- **The TX pass's part is `keep_for_resend`, on all three send paths** (the host batch's and the relay queue's closures before their send, the direct/socket path after its send); the ring is made by the server at the slot's first lease (`History::lease`), never by the TX thread. `media/tx/host/tests.rs::a_leased_flow_is_kept_on_the_host_sender_s_paths` bites when either closure's keep is removed; the socket path is `media/tx/tests/resend.rs`.
- **A NACK's walk stops when the budget is empty** (`Budget::ready` before every lookup, the rest `capped`); a range past the ring walks its NEWEST 256. A missing packet spends no budget.
- **Tests:** the seqlock stress test waits for the writer's first write and reads to a count or a deadline (a bare loop of reads was 3/13 flaky at load 30-39). A daemon test that wants a WELCOME needs a TX flow to 127.0.0.1 first (strangers are unanswered); the test config is `low_latency`, so set `resend_serve = Some(true)`. `resend/run.rs` is out of the mutation gate (glue); `flows_of` lives in `server.rs` so its mutants are in it. A narrowed local gate on the resend files ran about 3 mutants a minute at -j 2 and load 30: push and let CI's shards do the rest.
