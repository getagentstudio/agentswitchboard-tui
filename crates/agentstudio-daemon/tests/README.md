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

`tests/e2e/` (`--test e2e`) is V2 on a live link, one process per test: a fake `/mcp/session`
Router on loopback HTTP/1.1 and server-sent events that verifies every real ML-DSA-65 workspace
ticket itself, the real daemon (`DaemonBridgeServer`) over stock tokio-quiche, the real gateway
end and its `LinkSessionSource`, and Central's session list on plain HTTP (the named stand-in
for `sessions/DEL-22`).

- `central_ticket_fixture`, `central_list_fixture` — Central: tickets, the directory record, the
  authority fences and the Router's own copy of them; the session list with its call counter.
- `fake_router_sessions`, `fake_session_router` — the fake Router: sessions kept saved or by one
  in-memory run, replies built with the Router's published types, reader-scoped pins, held
  pages, live events and unsaved text pushed to open follows, a restart on the same port, and
  two wrong builds (whole-history pages, every restart starting again).
- `live_link_scene`, `row_oracles` — one run and the oracles rows are checked with.
- `v2_live_link` — the session list with nothing on the link; newest 20 then the live turn;
  384 KiB on a page and live, and past 512 KiB refused, never cut (R16); not admitted with no
  hint and no Router read; search and the page around a hit; a cancelled page aborting the
  Router's read (M10, R9); a pushed revocation ending the follow not admitted (R54).
- `v2_reconnect_baselines` — V2 cases 3, 13 (two wrong reconnect policies), 15 and 16.
- `v2_router_restarts` — a saved history resumes, an in-memory run starts again, and the
  every-restart-starts-again wrong build fails the resume oracle.
- `v2_addendum_cases` — R2, R7, and the whole-history and Router-only-revocation wrong builds.
- `paired_link_timing` — the R41 estimator run across the real link: estimator only, on
  loopback, timed in whole milliseconds; it closes no part of R41's bar.
- `v9_switching` — V9 (gw/DEL-04): one gateway bound for the far Mac's endpoint
  (`GatewayServer::bind_for_endpoint`) over its real Unix socket serves two sessions; each
  `session_focus` reaches the daemon's applied switch, a late switch is answered and not taken,
  a background read rides behind the screen's switch, switch 0 and another machine's session
  are refused; and R41's estimator for a switch plus its page, with a failed pair counted
  slower than any bar (estimator only; R41's bar stays unknown on one Mac). The offer order
  itself is read in link-quiche's `v9_switching`, where the source answers at once.
