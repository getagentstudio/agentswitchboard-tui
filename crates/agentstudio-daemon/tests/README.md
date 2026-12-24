# agentstudio-daemon tests

```sh
cargo gc nextest run -p agentstudio-daemon --locked
cargo gc nextest run -p agentstudio-daemon --features staged-bearer-file --locked
```

The signed picker driver runs the ignored `launcher_chain` case with
`staged-authority`. The first gateway uses launcher authentication. The
second pins the test relay and routes two sessions using the staged mapping.
Both use the real daemon, synthetic Central and the fixture Router.

With `staged-authority`, `cli_daemon_telemetry` reads a page and a live
item over the signed loopback chain. It checks the configured QUIC settings,
both processes' tracked memory peaks on SIGUSR2 and SIGTERM, a second session
read after the live dump, and zero ticket or live canary leaks. The daemon
budget is per connection. The configured reserve alone cannot prove A21.

The ignored `two_mac_far_runner::signed_two_mac_far_side` is the driver’s
far end. Run the signed staged e2e executable with `--ignored --exact
two_mac_far_runner::signed_two_mac_far_side --quiet --nocapture`. Set
`TWO_MAC_DAEMON_BIN` to the signed staged daemon on that host and
`TWO_MAC_BIND_ADDR` to its reachable UDP address with port zero.
Read only JSON lines from stdout and keep this pipe private. The `ready`
object includes the peer record, QUIC settings and a five-minute ticket.
Never retain ticket-bearing lines in evidence.

Send one JSON object per stdin line with a `cmd` field. Use `issue_ticket`
before each block, `hold_pages` with boolean `hold`, or `push_live` and
`append` with `session` and `text`. The sessions are `s-forty`, `s-quiet`
and `s-deep` (620 messages). A push targets the current follow and an
append saves the next item. Their epoch timestamps use microsecond units
with millisecond resolution. Check `snapshot` for page, follow, admission
and open follow state before timing. `stats_signal` returns live
`daemon_stats`. End with `quit` for final stats and `exit_status`.
The non-ignored codec test checks the commands and a renewed ticket
against the fake Router's authority.

The default CLI suite (`cli_production_refusals`) exercises the compiled daemon's
refusals and the passive Person-Link provider. The signed gateway presents a
fixture ticket while the daemon has no authenticated authority.

`staged-authority` enables only the synthetic workspace bindings, static ticket
authority and loopback plaintext WebSockets needed by the existing CLI fixtures.
`staged-bearer-file` includes that feature and adds a disposable, single-use
credential file for the six `cli_person_authority_*` journeys. Both features
must stay off in production. The session log is for discovery only until
authenticated Router bindings are available.

The Person-Link unit suites check scope and aggregate limits, passive states,
retry timing and one-use credentials. Hegel checks the 264 state/event pairs,
retry histories and ledger behavior. The signed process journeys exercise live
revocation and refresh, fencing on 1011, replay rejection, policy and scope
halts, reload refusals and a 503 followed by a 429 cooldown. They use synthetic
Central and Router fixtures on loopback.

Unit tests, including the Hegel campaigns, stay colocated with their implementations in
`src/**/*_test.rs`:

- `router_http_client_test` — the `/mcp/session` client against a stub Router on a real loopback
  socket: the `SwitchboardTicket` credential and `mcp-session-id` on every call, reply bytes kept
  as the Router sent them, a follow's frames and end, a dropped follow closing its connection
  (M10), and an unreachable Router named as such.
- `router_sse_events_test` — the event-stream decoder: events split across reads, comments and
  CRLF separators, and an event past its bound refused rather than grown (R14).
- `daemon_cli_config_test` — the `agentstudio-daemon` launch config: a whole config mapped field
  for field onto the authority fences, key set and session table; a `central_authority_link`
  config starting the daemon fenced with its Machine-Link named and its token never printed;
  and each refusal (unknown field, relative path, non-UUIDv7 id, a key that is not ML-DSA-65,
  both authority sources or neither, a URL or token Central's gate would not read).
- `authority_floor_ledger_test` — Central's ticket authority floors move forward only, a
  withdrawal wins a tie and leaves the fences, a revoked key never returns; a Hegel campaign
  checks any sequence of one person's floors against a plain forward-only fold.
- `central_authority_feed_test` — one sync session (`sessions/DEL-23`): nothing admitted before
  Ready, snapshot and catch-up landing together under the session's own epoch, a live push
  landing at once, and every break of the order (another session's frame, a refusal, a chunk
  out of order or over its cap, a push gap, a Ready naming a push never sent) ending it fenced.
- `central_machine_link_test`, `machine_link_settings_test` — the Machine-Link driver against a
  real loopback WebSocket speaking Central's frames: the bearer and no `Origin` on the upgrade,
  a whole session opening the daemon, a push landing, a lost socket fencing it until a new
  session. Token rotation wakes backoff, survives an in-flight refusal and leaves a healthy
  feed open until its next dial. The URL and token are checked as Central's gate reads them.
- `session_workspace_directory_test` — the table a `SIGHUP` reload replaces, seen by the bridge.
- `session_log_workspace_directory_test` — read-only Router log lookup across WAL commits,
  absent, invalid and duplicate bindings, missing files, corruption and inode replacement.
  The config tests check source conflicts, omitted session maps and absolute log paths.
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
  pages, live events and unsaved text pushed to open follows, a restart on the same listening
  socket (a call dialled mid-restart waits for the restarted Router, never refused), and two
  wrong builds (whole-history pages, every restart starting again).
- `live_link_scene`, `row_oracles` — one run and the oracles rows are checked with.
- `v2_live_link` — the session list with nothing on the link; newest 20 then the live turn;
  384 KiB on a page and live, and past 512 KiB refused, never cut (R16); not admitted with no
  hint and no Router read; search and the page around a hit; a cancelled page aborting the
  Router's read (M10, R9); a pushed revocation ending the follow not admitted (R54).
- `v2_reconnect_baselines` — V2 cases 3, 13 (two wrong reconnect policies), 15 and 16.
- `v2_router_restarts` — a saved history resumes, an in-memory run starts again, and the
  every-restart-starts-again wrong build fails the resume oracle.
- `v2_addendum_cases` — R2, R7, and the whole-history and Router-only-revocation wrong builds.
- `v2_idle_link` — a follow on a quiet session kept past the first-frame limit and its later
  event shown; a lost link failing the waiting read and every later read, inspect and search
  at once as unavailable.
- `paired_link_timing` — the R41 estimator run across the real link: estimator only, on
  loopback, timed in whole milliseconds; it closes no part of R41's bar.
- `v9_switching` — V9 (gw/DEL-04): one gateway bound for the far Mac's endpoint
  (`GatewayServer::bind_for_endpoint`) over its real Unix socket serves two sessions; each
  `session_focus` reaches the daemon's applied switch, a late switch is answered and not taken,
  a background read rides behind the screen's switch, switch 0 and another machine's session
  are refused; and R41's estimator for a switch plus its page, with a failed pair counted
  slower than any bar (estimator only; R41's bar stays unknown on one Mac). The offer order
  itself is read in link-quiche's `v9_switching`, where the source answers at once.
- `cli_process_scene`, `gateway_socket_client`, `cli_live_link` — the two shipped binaries as
  separate signed OS processes: `agentstudio-daemon --config` and
  `agentstudio-gateway --remote-link`, each from a config file the scene writes (both clocks
  start at Central's `UTC_START_MS`), with Central, the fake Router and Central's list in the
  test process. Locally the scene builds and signs the gateway binary itself before launching
  it, so a run never proves a stale build; under `CI` it takes the binary the workspace run
  already built and never runs Cargo. Cases: the session list from Central with no Router call
  (R38); newest and older pages, then a watch and its live turn over `/mcp` and SSE (V2); inspect
  telling a saved session from a running one and search with the page around a hit across the
  link (A1); the screen's switches and a late one refused (gw/DEL-04); a revocation the daemon
  reloads on `SIGHUP` ending the watch `notAdmitted` with no Router read after (R54); a refreshed
  ticket the gateway presents on `SIGHUP`; and a gateway pinned to another key ending before it
  binds, with nothing read (R40).
- `central_link_fixture`, `central_feeds_scene`, `cli_central_feeds` — the same two signed
  processes on Central's live WebSocket feeds (`sessions/DEL-22`, `sessions/DEL-23`), with no
  keys or fences in the daemon config and no ticket or sessions in the gateway config.
  The fixture serves Central's
  `/v1/organizations/{org}/link` (Machine-Link: `Authorization: Bearer`, no `Origin`; one
  snapshot, Ready, then pushed changes) and `/v1/organizations/{org}/ws/cli` (Person-Link:
  `switchboard.v1, bearer.<jwt>` echoed as `switchboard.v1`, no `Authorization` or `Origin`;
  `listPersonSessions` and `issueMachineCapabilityTicket` answered with real ML-DSA-65 tickets),
  refusing any other upgrade. Cases: bootstrap (the daemon's feed whole, the gateway's ticket
  and list from Central, inspect and pages across the link); a pushed membership change ending
  the watch `notAdmitted` and refusing the next read with no signal to the daemon; a refresh the
  gateway asks Central for on `SIGHUP` reading again; no machine token, bearer or issued ticket
  in either process's stdout or stderr (`TOTAL_LEAKS=0`); and a daemon whose feed is not whole
  refusing the ticket `AuthorityUnavailable`, the gateway ending before it binds. The rotation
  case closes the feed, observes a fenced read and a refused upgrade, then reloads both
  credentials on `SIGHUP`. It checks that reads and lists recover, that a different machine
  or Central URL is refused, and that neither credential generation nor any ticket is printed.
  The session log case walks Central pages, refuses a stale listing for a local-only session
  before any Router call, discovers a new committed binding without a signal, and keeps the
  original log on a refused path change. The reload case holds a Person-Link reply open
  and reads a page through a new gateway socket connection while the reload is queued.
- `zero_config_chain` (`staged-authority`, debug builds) — a Mac with no config files: the
  daemon's and the gateway's automatic launches each ask a fixture broker who the Mac is, find
  each other through it, and answer list, page, search and prompt, leaving nothing but sockets
  on disk. A reload waiting on the Router blocks neither a read nor a stop. Both launches run in
  the test process on same-UID authentication, so this case does not verify the compiled
  binaries against a signed Router.
- `cli_auto_refusals` (default build) — the compiled binaries refuse a non-loopback `--bind`,
  a staged flag and mixed launch modes before anything is served, and drop an unsigned process
  at the broker's path before asking it anything.
- `sealed_info_plist` (macOS) — the built daemon executable embeds the `build.rs` Info.plist
  (`CFBundleIdentifier` for this profile and `CFBundleShortVersionString` from the package
  version), and an ad-hoc signature of a copy binds it (`Info.plist entries=2`). The copy is
  only inspected. The Router broker reads this sealed version for its minimum-version check.
- `cli_gateway_redial` — the same signed gateway and Unix socket across two daemon
  processes on the loopback Central feeds. A new key and UDP port require a generation-2
  peer reload. A generation-1 rollback is refused. Restarting at the original address
  with the original key needs no signal to the gateway. Each case checks fresh ticket
  issuance, admitted page calls at the replacement daemon's own fake Router and both
  output streams of all three processes for leaked credentials.

The `fixture-broker` integration target exercises the daemon against private Unix sockets and a manual clock. Run `cargo gc nextest run -p agentstudio-daemon --features fixture-broker --test integration broker_sockets`.

The broker launch case parses both CLI configs, starts the registered daemon and reads the introduced address, key and generation through the gateway directory feed. Stopping must withdraw the pin and clear the fence. The test rebinds the UDP port after the CLI runtime exits. The fixture uses same-UID authentication, so this case does not verify code signing or hosted Central.
