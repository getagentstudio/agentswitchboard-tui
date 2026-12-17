# agentstudio-link-quiche tests

- Unit tests sit beside their code as `src/*_test.rs` (the settings receipt,
  the link clock).
- `tests/integration/` is V6 (`turmoil_harness`, `turmoil_pages`,
  `turmoil_follows`, `turmoil_fences`): the real `GatewayLink` and
  `DaemonLink` against each other on a Turmoil simulated network. Only the
  transport (`MuxTransport`, streams with a 64 KiB credit window over
  simulated TCP), the Router (a scripted source) and the plugin's witness
  answers are stand-ins (D17). Not native QUIC, the Router, admission or the
  plugin. The two forced wrong resumes need `--features test-support`.
  Every simulation prints `turmoil rng_seed=<n>`: it runs
  `LINK_TURMOIL_SEED` when set, else `DEFAULT_TURMOIL_SEED`, so a failure
  replays exactly with `LINK_TURMOIL_SEED=<n>`.
  The gateway's queue to the screen is driven turn by turn without a network
  through `gateway_harness` (`gateway_queue`, `remembered_requests`,
  `floor_refusal_delivery`). `follow_attempt_confirmation` drives the same
  harness for A20: an attempt is confirmed by the far end being heard only
  after its ask has left; attempts ended `continue` keep the opening limit,
  and a packet while the next ask is deferred confirms nothing.
  `turmoil_source_hooks` (gw/DEL-02, M10) runs the same harness with a source
  that answers every read later, as the daemon's Router bridge does: an
  answer is written once on the stream still waiting for it and never on
  another connection's read; a cancelled page, a replaced follow and a closed
  connection each reach the source as a cancel naming its connection.
- `tests/e2e/` is V8 and V13 on stock tokio-quiche 0.23.0 with BBR v2:
  - `v8_stock_sockets`, `v8_shaped_path`, `v8_socket_boundaries`: both ends
    in one process over loopback UDP (`socket_harness`); the slowed path
    (256 KiB/s, 150 ms round trip) and the blackout go through
    `shaped_relay.rs`, a test-only UDP relay.
  - `v8_signed_peers`: `link-daemon-peer` and `link-gateway-peer` as two
    independently launched OS processes; native RSS is read with `ps` from
    outside each process, apart from the link's tracked memory.
  - `v13_negative_controls`: each wrong build fails its owning oracle while
    the product build passes the same run; the wrong builds need
    `--features test-support`, without it only the product half runs.
  - Every run prints its `EffectiveQuicheConfigReceipt`.
- `tests/e2e/v9_switching` is V9's offer order (gw/DEL-04, R10, D14) on the
  same slowed path, read per page request in the daemon's record of what it
  offered after it applied a switch: a switch while the old page is half
  sent (with and without a switch message: the new page's request alone
  applies it), the new session's live text ahead of the rest of the old
  page, two switches in quick succession with a late switch and a late
  request after them, and a background fetch of another tab's first page.
  The `rank_streams_once_at_open` wrong build fails the same oracle the
  product passes; it needs `--features test-support`. The source answers
  each page at once; the daemon crate's `v9_switching` runs the same
  switches through its real Router bridge.
- `tests/e2e/` also holds V15 (gw/DEL-08, with pq-cryptography V3/R4/R5),
  the introduction, on the same stock stack over loopback UDP with both ends
  in one process:
  - `v15_harness`: Central's stand-in (real ML-DSA-65 signed tickets,
    directory records, authority fences) and the scripted Router, which
    verifies each admitted read's ticket again itself (R2) and counts
    attempted, verified and admitted reads. `v15_scene`: daemons with real
    ML-DSA-65 TLS identities, the gateway dialling through
    `connect_gateway_introduced`, and the shared steps. `raw_link_client`: a
    test-only QUIC peer, pinned like the gateway, that sends what an honest
    gateway never would. `hand_over_interposer`: the stock daemon side
    served behind a seam on its transport that, once armed, commits an
    authority change the moment the daemon asks for room with a write
    waiting, and keeps every byte the transport takes after it.
  - `v15_introduction_core` (pin, CertificateVerify, directory currency,
    stale and unintroduced addresses, no-hint refusals),
    `v15_negative_controls` (reads before any ticket, the 16 KiB frame
    bound, a ticket on a page or follow stream before and after the
    connection's ticket was accepted, an altered ticket, the
    `trust_gateway_claimed_identity` wrong build, which needs
    `--features test-support`), `v15_release_barriers` (each authority floor
    at admission and release, expiry on the clock's own wake, output held at
    a full window or mid-frame), `v15_release_interleaving` (a change
    committed between a turn's release sweep and a write's hand-over lets
    no byte leave), `v15_replacement_refresh` (live replacement, refresh
    semantics).
  - Stand-ins, named: the directory feed is applied in process (not Central's
    authenticated Person Link subscription), the Router is scripted (not
    mac-cutover/DEL-15's), and the link's time is one `ManualLinkClock` the
    case advances. Two physical Macs over Tailnet are not exercised here.
- `tests/e2e/v16_command_streams` is V16 (`gw/DEL-05`, M4, R42–R44, R49–R50) on stock tokio-quiche over loopback UDP (`socket_harness`, scripted Router): inline command round trip at the inline bound, staged command pieces numbered from 0, urgent-slot priority (interrupt ahead of prompt ahead of piece), retired call slot release with no late reply delivered, and lost-connection no-resend followed by a status call on the replacement connection.

Run (every binary signed by the workspace runner, TeamIdentifier=974QD84WVC):

```
cargo nextest run -p agentstudio-link-quiche --test integration --features test-support
cargo nextest run -p agentstudio-link-quiche --test e2e --features test-support
```

Each step waits on the event it needs, not on a stretch of time:
`v8_a_follow_the_gateway_stops_reading_for_a_minute_is_cut_off_within_memory`
sends a minute's additions (60 × 363) one second's worth at a time, each
taken by the daemon before the next; the 363-a-second runs send a second's
additions at once, each batch once the last reached the gateway; the
slowed-path switch lands once a 16 KiB piece of the old page is accepted;
a shim that stops reading is checked once the gateway is at rest (queue
full, a page waiting for it, nothing being read). Time is read only to
report a measurement (live-text latency, release and renewal times) or to
bound a wait so a hang fails, except
`v13_without_the_fence_a_late_old_completion_publishes_the_page_twice`,
which still watches 5 s for a late publication the fenced build never
makes.
`v8_eleven_hundred_pages_in_a_row_leave_each_end_holding_a_fixed_amount`
checks that each end holds exactly as much after page 1,100 as after page
1,050.
