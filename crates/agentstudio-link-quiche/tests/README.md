# agentstudio-link-quiche tests

- Unit tests sit beside their code as `src/*_test.rs` (the settings receipt).
- `tests/integration/` is V6 (`turmoil_link`): the real `GatewayLink` and
  `DaemonLink` against each other on a Turmoil simulated network. Only the
  transport (`MuxTransport`, streams with a 64 KiB credit window over
  simulated TCP), the Router (a scripted source) and the plugin's witness
  answers are stand-ins (D17). Not native QUIC, the Router, admission or the
  plugin. The two forced wrong resumes need `--features test-support`.
- `tests/e2e/` is V8 and V13 on stock tokio-quiche 0.23.0 with BBR v2:
  - `v8_stock_sockets`, `v8_shaped_path`: both ends in one process over
    loopback UDP; the slowed path (256 KiB/s, 150 ms round trip) and the
    blackout go through `relay.rs`, a test-only UDP relay.
  - `v8_signed_peers`: `link-daemon-peer` and `link-gateway-peer` as two
    independently launched OS processes; native RSS is read with `ps` from
    outside each process, apart from the link's tracked memory.
  - `v13_negative_controls`: each wrong build fails its owning oracle while
    the product build passes the same run; the wrong builds need
    `--features test-support`, without it only the product half runs.
  - Every run prints its `EffectiveQuicheConfigReceipt`.

Run (every binary signed by the workspace runner, TeamIdentifier=974QD84WVC):

```
cargo nextest run -p agentstudio-link-quiche --test integration --features test-support
cargo nextest run -p agentstudio-link-quiche --test e2e --features test-support
```

`v8_a_follow_the_gateway_stops_reading_for_a_minute_is_cut_off_within_memory`
takes a minute of real time by design.
