# agentstudio-gateway tests

```sh
cargo gc nextest run -p agentstudio-gateway --no-default-features
cargo gc nextest run -p agentstudio-gateway --features fixture-gateway
```

`integration/main.rs` is the one integration target. It drives the crate's public API only:

- `peer_refusal` queues a request from a same-user process before the default
  server accepts it and requires a disconnect with no HTTP bytes. The page
  and driving suites explicitly select fixture authentication.
- `page_routes` — the page and search routes over a real Unix socket through `GatewayServer`:
  whole-message paging under one pin, the 384 KiB single item and the oversized group, scope and
  message-limit refusals, the 600-deep search-open limit, a reader going away cancelling its held
  source read, a search waiting for a shared read slot, unloaded live changes reaching the older
  page that carries them, dirty ranges starting again, and the copy dropped when the attachment
  closes. Held reads run on a tracked `ManualLinkClock`. Tests wait on the clock's held reads and the
  Gateway's counters, never on elapsed time.
- `sealed_info_plist` (macOS) — the built executable embeds the `build.rs` Info.plist
  (`CFBundleIdentifier` for this profile and `CFBundleShortVersionString` from the package
  version), and an ad-hoc signature of a copy binds it (`Info.plist entries=2`). The copy is
  only inspected. The Router broker reads this sealed version for its minimum-version check.

The portable Hegel campaigns moved with their owners to `agentstudio-gateway-core`. Desktop unit tests remain in `src/**/*_test.rs`. Among them, `remote/central_session_list_test` and
`unix_http/session_list_route_test` read the session list from a stand-in Central on a loopback
socket (R38; a named stand-in for sessions/DEL-22, A24): the title filter sent to Central encoded,
refusing and garbled answers named, a cancelled read ending cancelled, and a gateway with no
Central refusing the route as out of scope. `unix_http/session_focus_route_test` drives the
`session_focus` route over the real socket under each `GatewayScope` (one session, or every
session of an endpoint) and refuses switch 0 and malformed numbers; `agentstudio-gateway-core/src/remote/link_session_focus_test`
proves the link source takes only a newer switch, tells the link at once, and stamps the screen's
switch on every page ask and follow without ever moving it (R10). `remote/remote_cli_config_test`
checks the `--remote-link` launch config: a whole config mapped onto the record dialled, the
ticket and the readable sessions; a `central_person_link` config naming Central's Person-Link
with its bearer never printed; the ticket never in a debug print; and each refusal (unknown
field, relative path, a record that is not a daemon identity, an empty ticket, both ticket
sources or neither, a URL or bearer Central's gate would not read).

Central's Person-Link (`sessions/DEL-22`, `sessions/DEL-23`) is unit-tested against a real
loopback WebSocket speaking `central-link-protocol` frames (the fake Central lives in
`remote/central_person_link_test`): the bearer only inside `Sec-WebSocket-Protocol`, a 101 that
does not name `switchboard.v1` refused, a list call and an issued or refused ticket, and a socket
Central closed while idle costing no call. `remote/person_link_ticket_refresh_test` drives the
refresh on a manual clock: nothing asked until the refresh is due, then a fresh ticket presented,
and again at once when asked for. `agentstudio-gateway-core/src/remote/link_session_addresses_test` keeps the link's addresses
to the far Mac's sessions at the attachment generation Central lists; `agentstudio-gateway-core/src/remote/person_link_settings_test`
checks the URL and bearer. The `--remote-link` process itself is driven in `agentstudio-daemon`'s
`cli_live_link` and `cli_central_feeds` e2e.

`unix_gateway_server::tests::real_gateway_and_projection_report_pre_cut_gap_without_committing_history`
drives a Unix HTTP page read and SSE observation against the real gateway. A cursorless
oversize gap requires a fresh cut without committing a history snapshot.

The `fixture-broker` integration target exercises the gateway against private Unix sockets and a manual clock. Run `cargo gc nextest run -p agentstudio-gateway --features fixture-broker --test integration broker_sockets`.

`gateway_auto_launch_test` covers the command line of a gateway with no config, what the
Router's enrollment decides, each refused Person-Link, and what a reload may not change.
`remote/multi_machine_link_router_test` checks routing over several machines against a model,
with links that come and go and links that fail a switch after it was sent.
`remote/multi_machine_loopback_test` runs it for real: two daemons with their own keys on loopback
QUIC, linked by one `MultiMachineLinkPool` behind one Unix socket. It covers concurrent reads,
searches and prompts, switches across machines, one machine's ticket running out, one going away
and coming back, one withdrawn, a link replaced, and a pool dropped. `loopback_macs_test` holds the two Macs and
`loopback_ticket_desk_test` each one's Central. All stay beside their owner because no public API
binds a server for several machines yet.

The Unix limits tests compare actual socket replies with in-process dispatch and drive
header and body deadlines through the injected clock. Desktop transport tests check
URL and R60 compatibility, sensitive headers, diagnostic markers and refusal of a
superseded peer between pin selection and presentation on a loopback QUIC connection.
