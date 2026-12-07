# dstack-far-trial: the SNV trial of resend on request

`dstack-far-trial` (crate `dstack-far`; release assets
`dstack-far-trial-<tag>-linux-x86_64` since v0.6.258 and
`dstack-far-trial-<tag>-windows-x86_64.exe` since v0.6.259, each with its
`.sha256`) measures what a resend on request (A, #524) recovers before a
fixed deadline on a real NIC. It runs the far transport's own resend
(`send::Packets`' history, `send::answer`'s NACK answers,
`receive::FarBuffer`'s NACK timing and counters)
at Dante's shape: 96 kHz, 32 frames a datagram (3000 a second), stereo
16-bit, unicast. It is not a Dante device: it joins no group, answers no
Dante request and touches no production flow. Each run is one process for a
bounded time, never a service.

```
dstack-far-trial tx --to <ip:port> [--bind <ip>] [--drop-every <N>] --seconds <S>
dstack-far-trial rx --listen <ip:port> --from <ip> --buffer-ms <D>
                    [--nack-grace-ms <G>] [--nack-retry-ms <R>] --seconds <S>
```

- **tx** sends a 1 kHz tone for S seconds (exactly S x 3000 datagrams on
  their own schedule), then answers NACKs 1 s more, and prints one JSON
  totals line: `packets` (new datagrams, the dropped ones included),
  `dropped`, `nacks`, `resent`, `unavailable` (asked but no longer kept),
  `send_errors`, `skipped`, `send_gaps`, `max_send_gap_ns` (since
  v0.6.260). `--drop-every N` (N >= 2) keeps every Nth new datagram for
  resends but does not send it (never the last one): a deterministic loss on
  the trial's own stream only. A thread of its own blocks in a read of
  the sender's socket with no timeout and answers each NACK the moment it
  arrives (since v0.6.259); the send thread sleeps only until its next
  datagram is due. So tx wakes about 3000 times a second (its datagrams)
  plus once per NACK, and not to look for NACKs: v0.6.258 looked every
  50 us (on dev1's loopback, 2 s + the 1 s tail: 27553 voluntary context
  switches against 6119 now). On Windows each wake of the send thread is a
  high-resolution timer, and every such timer on a PC expires on one CPU
  (`.claude/rules/windows-waits.md`). The reader is stopped by a datagram
  the sender sends to its own address (at loopback for an unspecified
  bind).
- **A held tx (since v0.6.260, #524).** When the send thread runs again
  after a stall it sends at most its history's worth (3000, 1 s) of the
  overdue datagrams, the newest, and skips the older ones (`skipped`: never
  made nor sent, so a NACK of one is `unavailable`); v0.6.259 sent the
  whole backlog at once (on dsg a ~6 s stall gave one burst of ~18600). Every
  gap above 5 ms between two wakes that sent is a WARN line `trial tx: the
  send thread was held` with `gap_ms`, `from_unix_ms`, `to_unix_ms` (UTC)
  and what was skipped and sent after it; `send_gaps` counts them and
  `max_send_gap_ns` is the longest. A gap is the tx's own thread: a gap the
  rx sees with none on the tx is the network's.
- **rx** receives from `--from` only, with the fixed deadline D (the receive
  buffer: the reserve the owner would approve). The first ask comes G after
  a gap is seen (default D/10), the asks repeat every R (default D/4). D, G
  and R are at most 1000 ms (the sender keeps a second for resends), G is
  under D and R at least 0.1 ms. It prints one JSON line a second (`second`,
  `counts` grown in it, `reply_ns`) and a totals line (`totals: true`). Its
  `--seconds` should cover tx's S + 1 s + D, or the totals end mid-stream.
  Listen on the Dante leg's own address, not `0.0.0.0`: on a host with
  several addresses a NACK from another source address is not the sender's
  bridge and tx ignores it.
- **Counts** are the far buffer's: `lost` (still missing at its first ask),
  `asked` (each ask of each datagram), `recovered` (came before its first
  sample was released), `too_late`, `concealed` (frames released as
  silence), `duplicates`, `refused` (another format, a datagram that does
  not follow its sequence, a replaced stream's within its 1 s, or more than
  the buffer + 1 s ahead of the release), `restarts`, `idles`. A refused datagram
  keeps no stream alive (since v0.6.260): a sender that jumped more than
  that ahead is refused until the stream goes idle (1 s) and then starts it
  again. Only `concealed`
  is audio that stayed missing. A lost datagram whose original came late
  (not its resend) counts `recovered` or `too_late` and `late_originals`
  (totals), and is never timed as a reply.
- **`reply_ns`** is the request-to-reply time: a datagram's FIRST ask to its
  resend's arrival (recovered or too late), so it holds both directions of
  the network, the sender's answer and every ask a lost resend cost: `count`,
  `min`, `p50`, `p99`, `max`, ns. Both ends are times in the receiver's
  process (the NACK's send, the resend's read), so the receiver's own wake
  delay is in it: at SCHED_IDLE on a busy box that is part of the number. A
  second keeps at most 8192 times (exact); the totals' quantiles are in 1 us
  steps up to 100 ms (a longer one counts at 100 ms; min and max exact).
- **The totals end with the stream:** a stopped stream plays on as silence
  until it is idle (1 s), which the far buffer counts concealed. The frames
  released past the newest new datagram's end are `concealed_after_end`,
  out of the totals' `concealed`; once a newer datagram comes they are a
  loss again (a silence inside the stream). A tx started again within one rx
  run is a new stream: the old one's tail stays in `concealed_after_end`.
  The seconds' lines carry the tail in their `concealed`.

The log goes to stderr (`RUST_LOG`, default `info`); exit 0 on a finished
run, 1 on a failure, 2 on a usage error. Every run on a rig box goes through
airuleset's `measure` gate; on an OBS box on the rig's background cores
(CPUs 0-1, nice 19, SCHED_IDLE, a memory cap; `.claude/rules/tests.md`, the
measurement-tool entry), the sender as much as the receiver.
