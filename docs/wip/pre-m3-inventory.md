# Pre-M3 Codebase Inventory (`origin/phase-2b/fixture-transport @ 2c09749b`)

This branch (`m3/gw-del-03`) starts from `origin/phase-2b/fixture-transport` (`2c09749b`). Uncommitted pre-M3 local experiments and notes (`tmp/` and `docs/`) in the primary checkout were moved untouched to `old-experiments-delete-later/` for later review/deletion.

## Superseded Pre-Fable Items & M3 Removal/Replacement Plan (Points 1–4)

1. **`crates/agentstudio-gateway-proof/` + `scripts/verification/tui/verify-quinn-fixture.ts` (Quinn proof)**
   - The Quinn fixture kept compiled-TUI checks running during the move to Fable's `tokio-quiche` + BBR v2 link (`D2`/`D3`).
   - **Retired in Phase 0B** per the Phase 0B working plan (`gw/DEL-02`). Note: no compiled-`agstui` `--remote-link` journey on `tokio-quiche` yet replaces the retired draft Quinn driver's five scenarios (two terminals with independent leases, held cut with marker-only release, admitted early loss, same-renderer late loss, untrusted peer); that compiled-TUI remote-link coverage remains an explicit open gap tracked in `.agents/skills/verify-agentswitchboard-tui/SKILL.md` for Phase 1B/2.
2. **`crates/agentstudio-gateway/src/fixture/fixture_session_source.rs` & `apps/agentswitchboard-tui/src/session/fixture-session.ts`**
   - Synthetic pre-Fable sample turns rather than Router-published v1 schema + recorded 3-provider turns.
   - **Disposition:** Replaced in `gw/DEL-01` (Router schema export + recorded Claude/Cursor/Antigravity turns) and `gw/DEL-07` (bounded gateway cache + Router search).
3. **`packages/agentstudio-gateway-client/src/contract/exact-u64.ts`, `src/transport/gateway-frames.ts`, and `crates/agentstudio-gateway/src/unix_http/unix_gateway_server_test.rs:161-164`**
   - Global JSON key rewrite in `exact-u64`, sparse-position rejection in `gateway-frames`, and pre-cut >512 KiB frame handling.
   - **Disposition:** Fixed directly in `gw/DEL-01` Steps 1 & 3.
4. **Shim in-memory session history store (`apps/agentswitchboard-tui/src/opencode/open-code-shim.ts`)**
   - Holds session history in shim memory instead of paging through the local gateway (`R20–R23`, `R52–R53`).
   - **Disposition:** Removed and replaced with gateway-backed paging + marker barrier in `gw/DEL-01` Step 4.
