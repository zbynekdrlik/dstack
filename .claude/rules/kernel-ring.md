---
paths:
  - "crates/dstack/src/media/rx/kring.rs"
  - "crates/dstack/src/media/rx/kring/**"
  - "crates/dstack/src/media/rx/intake/ring.rs"
  - "crates/dstack/src/media/rx/intake/ring/**"
  - "crates/dstack/src/media/rx/tests/kring.rs"
  - "crates/dstack/src/media/late/kring.rs"
  - "crates/dstack/src/media/late/kring/**"
---

# The kernel RX ring (dasio's `dasiopacer` filter, #464)

- **The primary sources are dasio's**, never guessed: the layout is `drivers/ndis-pacer/core/rx_ring.h` (version 1, final after dasio's copy-mode proof on mbc 16.12.2026), the IOCTLs and their errors `driver/filteruser.h` and `driver/rxring.c`, a reader to compare with `scripts/rxring-reader.ps1` and `scripts/rxprobe.ps1` (`gh api repos/zbynekdrlik/dasio/contents/<path> --jq .content | base64 -d`). A layout change is a new version there; `layout::check_header` refuses any other, so the socket path stays (one WARN line).
- **The table belongs to the handle.** `IOCTL_DASIO_RX_MATCH` acts on the ring of the handle it is sent on, and the mapping lives in the opening process: dstack opens its own handle and programs its own table from `RxDestinations` (`kring::Shared::program`, from the publish and at the open). dasio programs nothing for dstack's devices.
- **The payload is the slot's offset and length** (bytes 20 and 22 of the metadata), never the copied IP/UDP headers: a NIC's UDP receive coalescing joins packets, and the filter gives each its own slot with the run's headers (lengths of the whole run). Packets of one joined frame share a receive time. `kring/fixture.rs::frame` builds such slots (`claimed` = the run's length); a reader that takes the UDP length fails `a_joined_frame_s_slots_give_each_packet_s_payload_whatever_their_headers_say` and `a_coalesced_frame_s_packets_each_place_their_own_payload` (checked with a temporary header-length reader, 16.12.2026).
- **Which slot reads the ring:** only one whose destination the filter's table holds now (the active set, a seqlocked `Cell` the program writes after the IOCTL, narrowed to the pairs both tables hold BEFORE it). Every other slot reads its socket; a second slot of the same pair reads its socket too. Packets of no ring slot are counted `unrouted` and dropped.
- **Copy mode duplicates:** the flow sockets get the same packets; a ring-read slot empties its socket at each drain and drops them as `copies` (never `stray`, never placed). In steal mode the socket simply holds nothing. dstack opens copy mode only (steal is dasio's next step).
- **Only a drain reads it** (the pump's or the app's, #326/#307): opened at that claim (`RxShared::open_kernel_ring`), never for the RX thread (it would need the ring's wake event). At most `PUMP_DRAIN` a slot a drain; the tail stops at the first packet past it, the rest waits for the next drain. The tail goes back only after every slot's read (`RingSide::finish`).
- **The arrival stamp:** the drain reads the head, then the ring's clock (`QueryInterruptTimePrecise`, 100 ns) and the wall clock; a packet's `at_ns` is the wall less its age on the interrupt clock (`intake::ring::arrival_ns`), so its wake delay is exactly that age. `RxShared::stamps()` is true while a ring is live, so the status's stamp keys show.
- **Losses are never silent:** a lap (`layout::window`: head more than a ring past the tail; dasio's filter never laps, it drops into its `Full`), a full read (every slot unread: the filter may have dropped since, the flows' holes show it), a slot that does not parse and a head behind the tail are counted (`KernelRing`), and the RX minute watch warns (`late/kring.rs`), the detach at once. The filter's own `Full` is in `IOCTL_DASIO_RX_STATUS`, one record per open ring of every process with no owner field, so dstack does not read it.
- **A detach** (the header's word at 256: a pause or NIC rebind) puts every slot back on its socket for the device's life; reopening needs the mapping gone first, which a running drain cannot know (not built; a restart of the app reopens).
- **Tests** build the ring in memory as the filter writes it (`kring/fixture.rs`: `TestRing`, `TestDevice` for the match IOCTL, a per-thread ring clock) and attach it with `RxShared::attach_kernel_ring` (cfg(test)) BEFORE the claim; declare the `TestRing` before the `RxShared` so the memory outlives the device. Off Windows `pump_intake` records `Fallback::NotWindows` (never logged); Windows CI's claims find no device (`NoDevice`, INFO).
- **The Windows glue** (`kring/windows.rs`: CreateFileW, RX_OPEN, RX_MATCH, the clock) is excluded from the mutation gate; every decision it needs is `kring::ioctl` (codes, bytes, error meaning) and `kring::layout`, tested on every OS. The live check is on mbc with dasio turning `RxRingEnable` on (it is read when the driver loads).
