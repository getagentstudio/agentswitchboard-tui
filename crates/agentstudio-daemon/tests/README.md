# agentstudio-daemon tests

```sh
cargo gc nextest run -p agentstudio-daemon
```

Unit tests, including the Hegel campaigns, stay colocated with their implementations in
`src/**/*_test.rs`:

- `router_http_client_test` — the `/mcp/session` client against a stub Router on a real loopback
  socket: the `SwitchboardTicket` credential and `mcp-session-id` on every call, reply bytes kept
  as the Router sent them, a follow's frames and end, a dropped follow closing its connection
  (M10), and an unreachable Router named as such.
- `router_sse_events_test` — the event-stream decoder: events split across reads, comments and
  CRLF separators, and an event past its bound refused rather than grown (R14).
- `paired_timing_test` — the paired local-versus-link estimator (R41, D19): quantiles of the
  per-pair added time, never a difference of quantiles; a failed or timed-out pair is slower
  than any bar; block-bootstrap intervals stay ordered and inside the data; the clock-skew bound
  makes every bar verdict more conservative. This is estimator proof only: it does not time
  anything to the screen's store, so it closes no part of R41's end-to-end bar.
