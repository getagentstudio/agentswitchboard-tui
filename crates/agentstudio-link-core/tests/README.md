# agentstudio-link-core tests

- Unit tests sit beside their code as `src/*_test.rs`.
- `tests/integration/` is V5 (gw/DEL-03): the four pure machines driven by
  Hegel state-machine tests against an independent oracle written from the
  rules (R9–R19, R30, A29), checked after every step, plus one pinned
  sequence per wrong build the plan names (`v5_pinned_wrong_builds.rs`).

V5 needs no socket, screen or configuration; the clock is passed in. What it
does not prove (V5 `unverified`): anything quiche does and all real timing
(V6, V8), the wiring to sockets (V6, V8, V2), the real plugin (V12).

Run (signed by the workspace runner):

```
cargo nextest run -p agentstudio-link-core --test integration
```

Reach receipts: each rule records `tc.event("reach: …")`; set
`HEGEL_STATISTICS=1` to print them.
