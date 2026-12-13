# Compiled reliability journeys

From the declared checkout, follow the [signing and setup instructions](../SKILL.md#signed-binaries-only).
Choose a fresh private directory under an existing parent. The driver builds missing binaries and
signs them with the offline debug runner. To reuse signed builds, supply each absolute path and
post-signing digest together with `--app` and `--app-sha256` or `--gateway` and `--gateway-sha256`.
See `--help` for the full argument list.

```sh
bun scripts/verification/tui/verify-reliability-journeys.ts --mode all --output <new-absolute-directory>
```

Choose `j3`, `j5` or `j6` to isolate a case. Check `receipt.json` for `qualifiedSigned: true`,
exit zero, binary digests and each selected result. Keep the terminal captures, traces and fixture
logs private. Without `--output` the driver discards them. Each attach needs the expected running
image, a matched and accepted witness, no mismatch, frozen answer or TUI error, a zero exit and
a closed profile. A timeout or missing observation fails the journey.

## J3 Queue during a busy turn

The R47 and R48 alias and queue rules in `apps/agentswitchboard-tui/src/driving/session-driving-controller.ts`
and R24 in `apps/agentswitchboard-tui/src/opencode/publication-witness.ts` govern this scripted case.

1. Wait for the baseline, connected link and confirmed position 20. Send the busy prompt with Enter.
   The scripted gateway publishes the aliased user row before replying to the command.
   After position 30 is confirmed, the first assistant reply shows “Busy turn running...”.
2. While the first reply is running, send the follow-up with Ctrl+X then Enter. Look for the
   separate `1 queued` dock. The prompt marker alone proves nothing about the queue.
3. Update the first reply at 40, then publish the queued user row at 55 and its reply at 60.
   Both assistant replies must appear in order and the dock must disappear.
4. Inspect all witness answers. At least two must match and be accepted, positions must never
   regress or freeze, and the last must confirm 60. A refresh cannot erase an earlier mismatch.

The scripted Unix gateway emits only `sessionItem` records for saved transcript items, following
`crates/agentstudio-gateway/src/remote/link_follow_observations.rs`. Adding separate turn markers
would change the witness sequence. Real Router delivery and live Claude ACP remain unverified.

## J5 Decide permissions and answer the question

Use the isolated gateway's `--approvals-fixture` from
`crates/agentstudio-gateway/src/approvals/fixture_approval_source.rs` and the R51 mapping in
`apps/agentswitchboard-tui/src/approvals/central-approval-mapping.ts`. Leave `--approval-status` unset.

1. Choose Allow once with Enter, then reject the settings edit with Right and Enter.
   Wait for each saved decision before moving on.
2. Enter v2.0 and 7, confirming each. Select Yes and Red, then Red and Blue in the last field.
   Tab to submit and press Enter.
3. Check that the form and permissions clear while connected. Match three distinct saved decisions
   to gateway dispatches and at least three saved outcomes in `j5/gateway.log`.

The local fixture supplies the offers. Hosted Central storage and provider effects remain unverified.

## J6 Repeatedly attach and detach

Follow the observe lifecycle in `crates/agentstudio-gateway/src/fixture/fixture_session_source.rs`
and the exit checks in `scripts/verification/tui/fixture-terminal.ts`. Pair the run with
`cargo gc nextest run -p agentstudio-daemon router_read_bridge` and record its counts separately.

1. Attach to the same gateway, wait for the connected link and accepted witness, then detach with Ctrl+C.
2. Check the exit and profile closure before starting the next pane. Require a fresh fixture
   observation close per cycle. Eleven consecutive cycles are the default. A shorter
   `--j6-attaches N` run covers only N cycles.
3. For an authorized external target, add `--live-socket <absolute-socket> --session <id>
   --endpoint-service-id <service> --endpoint-id <endpoint>`. The driver leaves that gateway
   running. Its identity, close counts and daemon behavior need separate evidence.

For the Router's eight-pin limit, check the daemon's ten-page eviction case in
`crates/agentstudio-daemon/src/router_read_bridge_test.rs`. It checks that the daemon releases
superseded readers and retains the two newest per session on a link. The fixture attach count
alone cannot establish reader eviction or live Router enforcement. Single-Mac loopback leaves
two-Mac Tailnet behavior unverified.
