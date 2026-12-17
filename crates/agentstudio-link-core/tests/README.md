# agentstudio-link-core tests

- Unit tests sit beside their code as `src/*_test.rs`.
- `tests/integration/` is V5 (gw/DEL-03): the four pure machines driven by
  Hegel state-machine tests against an independent oracle written from the
  rules (R9–R19, R30, A29), checked after every step, plus one pinned
  sequence per wrong build the plan names (`v5_pinned_wrong_builds.rs`).
  The gateway-pages campaign is `v5_gateway_pages.rs` (the state machine
  and connection rules), `v5_page_model.rs` (the oracle and required reach)
  and `v5_page_steps.rs` (the page steps); `v5_follow.rs` and `v5_offer.rs`
  hold the follow and offer campaigns.

V5 needs no socket, screen or configuration; the clock is passed in. What it
does not prove (V5 `unverified`): anything quiche does and all real timing
(V6, V8), the wiring to sockets (V6, V8, V2), the real plugin (V12).

- `tests/integration/v16_commands.rs` is V16's pure-machine part
  (gw/DEL-05): the command machine and the stage machine it owns, driven by
  a Hegel state machine through prompts (inline and in pieces), interrupts,
  status questions, sends, answers (late ones included), drops, reconnects
  and the clock, against a scripted Router (`v16_router_world.rs`, whose
  receipts name a state from session-stream R62's full list) and an
  independent oracle from R42–R44, R49, R50 and R62
  (`v16_command_oracle.rs`). It checks that no step is
  sent twice and the Router never saves a request twice, that an unknown
  never becomes a send, every status answer (late ones included), every
  receipt's Router state and the text it gives back, the per-call bound and the
  text coming back, rank 1 first and a stop cancelling open stages, pieces
  of at most 16 KiB in order before finalize, and every reservation
  released. It does not prove sockets, the daemon, the Router, the TUI, two
  screens or the measured sizes (V16 `unverified`, A33–A35).

Run (signed by the workspace runner):

```
cargo nextest run -p agentstudio-link-core --test integration
```

Reach: each campaign owns an `agentstudio_test_support::ReachTracker` across
every generated case, marks a label only after the assertion that decides
it, prints the counts and ends with `assert_all_reached()`, so a branch the
generators stop reaching fails the run. Standalone pinned cases never count
toward it.

Seeds: each campaign prints `hegel seed=<n>`; it runs `HEGEL_SEED` when set,
else `agentstudio_test_support::DEFAULT_CAMPAIGN_SEED`. Replay a failure, or
take a multi-seed receipt, with
`HEGEL_SEED=<n> cargo nextest run -p agentstudio-link-core --test integration`.
