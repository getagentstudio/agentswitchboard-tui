# Hosted Central `wss://` staging cutover

Status: draft (not yet driven)

Hosted Central remains unverified. Isolated staging identity, release build
evidence and live red/green calibration are still open. Until they are
available, report each gap against the declared target. This recipe grants no
access to staging or production.

## Isolate staging before starting a broker

Supply the host and organization, person and machine IDs through private
external inputs. Check the destination against the private staging allowlist
before requesting a bearer. Keep identifiers, logs and screenshots outside Git.
Never record the bearer.

The gateway accepts a well-formed
`wss://<staging-central-host>/v1/organizations/<org>/ws/cli` URL without a
fixed host list. The broker credential provider rejects any URL that does
not match the pin (`&parsed != pinned` in
`crates/agentstudio-gateway/src/remote/broker_credential_provider.rs:78-79`,
checked alongside `PersonLinkUrl::parse` at
`crates/agentstudio-gateway/src/remote/person_link_settings.rs:41-80`).
The provider also checks the organization, person and machine on lines 80-87.

Choose the route before collecting evidence.

- Release-build staging requires a separate macOS user with a distinct `euid`,
  `pw_dir` and Login Keychain enrolled against staging, or a separately signed
  staging code identity with verified isolation of its sockets and Keychain
  access. Leave this route open until that isolation is demonstrated. Never
  start a second release-signed Router on the owner's account by changing only
  `$HOME`. Release broker paths ignore `$HOME`. The `broker_socket_paths`
  function (`crates/agentstudio-router-broker/src/peer_transport.rs:36-52`)
  calls `current_user_home` (`crates/local-peer-auth/src/lib.rs:58-72`),
  which reads the effective user's `pw_dir` through `libc::getpwuid_r`.
- Debug-broker staging uses a debug-signed Router with `--router-root` and a
  debug gateway with matching `router_root`. Both the field on
  `RouterBrokerGatewayConfig`
  (`crates/agentstudio-gateway/src/remote/remote_cli_config.rs:169-174`)
  and the `broker_socket_paths_for_router_root` override
  (`crates/agentstudio-router-broker/src/peer_transport.rs:49-52`)
  require `#[cfg(debug_assertions)]`.
  Label this evidence `debug-broker`. Release-build proof stays open.

## Identify the release binaries

Record the commit, target, package selection and exact build commands,
including `--release --locked --no-default-features` and any explicit features.
Capture both feature trees for each release binary's package, with the same
feature and target flags as its build. For the gateway:

```sh
cargo tree --locked --no-default-features -p agentstudio-gateway \
  -e features,normal,build
cargo tree --locked --no-default-features -p agentstudio-gateway \
  -e features,normal,build -i agentstudio-gateway
```

The first tree shows the dependency features a release build compiles. The
second, inverted tree shows the gateway's own selected features, which the
first never prints. Pass both outputs, joined, to
`assertReleaseFeatureTreeClean`. Do not use `-e features` alone: it includes
dev-dependencies, so a clean build is refused for the dev-only
`fixture-broker`. As a control, add `--features fixture-gateway` to both
commands and require the check to reject the result.

Check the actual build's resolved features alongside the trees. Require zero
`fixture-gateway`, zero `fixture-broker` and zero `staged-*` features across
the release binaries.

`staged=none` alone misses both independent fixture features
(`crates/agentstudio-gateway/Cargo.toml:11-17`); a `fixture-gateway` build can
still print `staged=none` (`crates/agentstudio-gateway/src/main.rs:162-170`).
`scripts/verification/tui/signed-binary-gate.ts` verifies release gateway
provenance (`assertReleaseFeatureTreeClean` and `probeFixtureModeRefused`)
directly on the release binary without building a fixture binary.

1. Before launch, run `codesign --verify --strict --verbose=2` and inspect
   `codesign -dvvv` for each artifact. Require Developer ID, team `974QD84WVC`
   and hardened runtime. Record each signed file's SHA-256 fingerprint with
   `shasum -a 256` for run identification. Recheck signatures and hashes at
   the end and reject any drift.
2. Run the same signed gateway with `--fixture-socket <unused-absolute-path>`
   in an isolated private directory. Require a nonzero exit, the exact reason
   `fixture-socket requires a fixture-gateway build` and no socket bind
   (`crates/agentstudio-gateway/src/main.rs:185-188`). An unrelated startup
   failure leaves the refusal unproven.

## Drive the compiled screen

Use the active Bun native PTY driver
(`scripts/verification/tui/wterm-pty-session.ts`) to drive the compiled native
Rust `agstui` + `agstui-ui` binaries directly at the PTY byte boundary with
zero `tmux` anywhere. Neither `@xterm/headless` nor `kitty` qualifies.

Use `@wterm/core`, `@wterm/ghostty` and `@wterm/dom` at `0.6.1` for flush box
drawing (#311), dark/light theme queries (`CSI ? 996 n`, #277) and reflow
(#240). Have headless Chrome DevTools capture the original rendered DOM as
`original-wterm-dom-png`. Reject images reconstructed from terminal cells.
Exercise all six grids (`120×36`, `76×30`, `48×24`, `48×12`, `40×24`, `32×24`)
and resize the same child without restarting it. Record its PID across the resize.

## Observe one live run

Use a scoped staging machine known to have a session with a non-empty
transcript. Correlate the following observations in one private receipt.

1. Observe the Router broker accept the gateway and daemon by Apple Developer
   ID team `974QD84WVC`, exact identifier and their sealed `__info_plist`
   versions (`MIN_GATEWAY_VERSION`, `MIN_DAEMON_VERSION`), with the Router's
   isolated `DebugFileFleetCredentialStore`, then a successful bearer mint
   over `mint.sock` for the pinned target.
2. Observe the live `wss://` upgrade on `/ws/cli` with `rxbytes > 0` and
   `txbytes > 0`. Fail on a 10s `CONNECT_LIMIT` timeout. Confirm a successful
   `IssueMachineCapabilityTicket` response, then a `gateway.sock` bind with
   mode `0600`.
3. At each grid, count rendered live session rows for that machine. Require
   `>= 1` with a valid endpoint and zero `(endpoint unavailable)` or fallback
   errors. Checking only for errors lets an empty picker pass.
   For `GatewayScope::Machine`, `SessionRoutes::endpoint_for` maps the
   summary’s agent program to an admitted endpoint on the scoped machine.
   Detached sessions and sessions on another machine have no route.
   See `crates/agentstudio-gateway-core/src/session/gateway_scope.rs:125-149`.
4. Press `Enter` on a real row. Confirm the selected session opens and
   renders its non-empty transcript. Press `F6` and confirm the picker returns.
   Capture the picker, open transcript and return at each grid and after resize.
5. On success or failure, stop only the process group this run started and
   verify zero surviving PIDs from that group. Include the six-grid and resize
   captures in the handback so an independent 🔎 Reviewer (separate from the
   🐒 Implementer) can inspect them for clipped content, broken borders,
   theme errors and reflow. Keep the inspection result with the commands,
   exit codes, counts and artifact identities.

## Calibrate before promotion

Keep the journey `draft` until the checks reject known failures and pass on
the restored live staging path. Record separate reds for a fixture-enabled
binary, a zero-traffic timeout and an empty or unroutable picker. Check that
a missing transcript or failed `F6` return also fails its own step. Repeat
with the signed release build and keep the matching green observations before
marking the journey `operable`. A setup failure or an exit code alone cannot
calibrate a check.

## Read-only production fallback

While this journey is `draft`, or when staging cannot reproduce a defect
specific to the production edge, a read-only smoke requires an explicit
per-action owner grant naming the production target under the cross-repo
release procedure (`RELEASE.md` §0.1 in the `agent-collaboration` repository).
A staging grant never extends to production. Without that grant, stop before
contacting production.

Use the owner's existing production Router `mint.sock` and signed-in identity.
Limit the smoke to listing sessions and reading a single existing session.
Confirm from observed operations that there were zero mutations. Do not
create sessions, write admissions or approvals, edit the Keychain, change
key custody or restart Router. If the route cannot demonstrate zero mutation,
stop before running it. Report the smoke separately from the staging journey.
