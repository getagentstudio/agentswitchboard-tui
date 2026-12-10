# agentstudio-gateway tests

```sh
cargo gc nextest run -p agentstudio-gateway
```

`integration/main.rs` is the one integration target. It drives the crate's public API only:

- `page_routes` — the page and search routes over a real Unix socket through `GatewayServer`:
  whole-message paging under one pin, the 384 KiB single item and the oversized group, scope and
  message-limit refusals, the 600-deep search-open limit, a reader going away cancelling its held
  source read, a search waiting for a shared read slot, unloaded live changes reaching the older
  page that carries them, dirty ranges starting again, and the copy dropped when the attachment
  closes. Held reads run on a `ManualClock`; tests wait on the clock's held reads and the
  Gateway's counters, never on elapsed time.

Unit tests, including the Hegel campaigns, stay colocated with their implementations in
`src/**/*_test.rs`. Among them, `remote/central_session_list_test` and
`unix_http/session_list_route_test` read the session list from a stand-in Central on a loopback
socket (R38; a named stand-in for sessions/DEL-22, A24): the title filter sent to Central encoded,
refusing and garbled answers named, a cancelled read ending cancelled, and a gateway with no
Central refusing the route as out of scope. `unix_http/session_focus_route_test` drives the
`session_focus` route over the real socket under each `GatewayScope` (one session, or every
session of an endpoint) and refuses switch 0 and malformed numbers; `remote/link_session_focus_test`
proves the link source takes only a newer switch, tells the link at once, and stamps the screen's
switch on every page ask and follow without ever moving it (R10).

`unix_gateway_server::tests::real_gateway_and_effect_attachment_report_pre_cut_gap_without_committing_history`
runs the gateway client under Bun and needs the `vendors/opencode` submodule checked out with its
dependencies installed; without them it fails on the missing module, not on the gateway.
