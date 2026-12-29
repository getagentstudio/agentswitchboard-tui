# The working day

Status: draft (partial — steps 1–3, step 5 transcript switching, and steps 6, 7 and 9 have passed in recorded preview runs; steps 4, 5 unsent draft, 8, 10–12 and phone width have not yet been shown passing on the live preview).

## What it proves

Exercises the compiled, Developer-ID-signed native Rust `agstui-ui` binary against a real isolated Switchboard stack (Central, two test Routers, website and real Claude, Antigravity and Codex agents) through the Router repository's preview harness, covering the ordinary daily user path before the fixture-backed journeys run.

## Prerequisites

- A Router checkout on `main` (or the target commit) with one-time preview setup completed as documented in the [Router preview guide](https://github.com/agentswitchboard/agent-collaboration/blob/main/verification/preview/REVIEWER.md) (`node verification/preview/preview.ts setup --switchboard-dir <website> --tui-dir <app>`).
- Developer ID signing identity for team `974QD84WVC` and real test accounts configured for Claude, Antigravity and Codex.
- Isolated loopback ports and a fresh private evidence directory outside Git and outside `--state-dir`. The preview leaves the production Router, its ports and LaunchAgents untouched.

## Entry and driving route

- **Automated walk (steps 1–9, desktop width `120×36`):** run `node verification/preview/preview.ts run` from the Router checkout. It builds or loads the signed binaries, starts the isolated stack, runs the app walk (`verification/preview/preview-tui-walk.ts`) at `120×36`, writes `preview-report.md`, `app-walk.json` and `app-captures/`, and tears the stack down.
- **Manual walk (what the preview does not cover):** when the change touches steps 10–12, unsent-draft preservation in step 5, or narrow/phone-width layout, run the preview with `--keep-up` or attach to the preview's `gateway.sock` and walk those steps by hand at both phone and desktop widths, recording captures and observations in the private evidence directory.

## Steps and adopted sources

| Step | User action and observable result | Route | Adopted source / open expectation |
| --- | --- | --- | --- |
| 1 | Start the app and see the chat list. Note the time it took. | Automated (`preview.ts`) | [native-wterm-journeys.md](native-wterm-journeys.md) (Journey 1), [staging-wss-cutover.md](staging-wss-cutover.md) (non-empty picker). **Open expectation:** no adopted cold-start latency threshold in this repository; record elapsed seconds only. |
| 2 | Start a chat with Claude, send a prompt with Enter right after the last letter, read the answer. | Automated (`preview.ts`) | `crates/agentstudio-gateway-contract/contract/router-read-contract/session-read-contract.json`, [native-wterm-journeys.md](native-wterm-journeys.md) (Journey 5). **Open expectation:** fast-Enter submit timing has no adopted specification in this repository. |
| 3 | Repeat step 2 with Antigravity. | Automated (`preview.ts`) | Same as step 2 + [VERIFICATION.md](../../../../VERIFICATION.md#the-working-day-first) (real Antigravity). |
| 4 | Repeat step 2 with Codex. | Automated (`preview.ts`, currently `notRun`) | Same as step 2 + [VERIFICATION.md](../../../../VERIFICATION.md#the-working-day-first) (real Codex). **Unverified:** no recorded preview run has passed (the app does not yet offer starting a Codex chat). |
| 5 | Go to another chat and back. Both transcripts are complete, and text not yet sent is still there. | Automated (transcript switch only) + manual (unsent draft) | Switching & transcripts: [native-wterm-journeys.md](native-wterm-journeys.md) (Journey 7). Unsent in-memory draft: `crates/agstui-driving-core/src/writing_book.rs` (kept in memory while open, not written to disk). **Unverified in preview:** `preview-tui-walk.ts` does not test unsent draft preservation. |
| 6 | Attach a small picture (`< 100 KB`) and one of about `3 MB`, send them, and read the model's answer. | Automated (`preview.ts`) | [stage1-paging-journeys.md](stage1-paging-journeys.md) (Limit L3: Router `max_attachment_bytes` = `3,000,000`) and `ui-rs/crates/agstui-opencode-transport/src/attachment_upload.rs`. |
| 7 | Allow one command and refuse one. Confirm the allowed command ran and the refused one did not. | Automated (`preview.ts`) | [stage1-paging-journeys.md](stage1-paging-journeys.md) (`approval-spoof-*`, `separate-approvals`) and `WaitingApprovalsResponse.schema.json`. |
| 8 | Answer a question with two text fields and confirm both answers reach the model. | Automated (`preview.ts`, currently failing) | [native-wterm-journeys.md](native-wterm-journeys.md) (Journey 2) and `WaitingApprovalsResponse.schema.json`. **Unverified:** no recorded preview run has passed (free-text follow-up after choices times out). |
| 9 | Restart the Router in the middle of an answer; the chat reconnects and continues without user keys. | Automated (`preview.ts`) | `crates/agentstudio-daemon/tests/e2e/v2_router_restarts.rs` and `cli_gateway_redial` in [SKILL.md](../SKILL.md#journeys). |
| 10 | Stop a running answer; it stops and accepts the next prompt. | Manual | [native-wterm-journeys.md](native-wterm-journeys.md) (Journey 10, double `Escape` / `interruptTurn`). **Open expectation:** `"at once"` has no adopted latency bound in this repository. **Unverified in preview:** not automated. |
| 11 | Every command a person can type does what its adopted command list says; nothing silently does nothing. | Manual | **Open expectation (no adopted full command table in this repository):** only Slice 3 commands (`/btw`, `/compact`, `/fork`, `/close`, `/archive` in [slice3-command-journeys.md](slice3-command-journeys.md)) and `/rewind` refusal (`opencode_route_table.rs`) have adopted sources here. **Unverified in preview:** not automated. |
| 12 | Leave a chat open for half an hour, then continue without opening a new window. | Manual | **Open expectation (no adopted 30-minute threshold in this repository):** [native-wterm-journeys.md](native-wterm-journeys.md) (Journey 6) proves quiet SSE idle survival `> 45s` and `v2_idle_link` proves quiet follow past `FOLLOW_FIRST_FRAME_LIMIT`. **Unverified in preview:** not automated. |

## Failure criteria and reading the result

- A step fails when the person waits without a word on the screen, loses text, or sees something that is not true.
- Read `preview-report.md` (its first line under the heading lists everything untested), `app-walk.json` and `app-captures/` in the printed evidence directory. Exit `0` requires zero failed checks and zero missing required checks; a failed or missing required step sends the change back rather than passing as a named gap ([PROOF-GAP-01](../../../../REVIEW.md#proof-gap-01--missing-required-proof-blocks)).

## Cleanup

`node verification/preview/preview.ts run` stops every recorded child process and removes its state folder while keeping the evidence directory intact. When running with `--keep-up`, finish with `node verification/preview/preview.ts down --state-dir <dir>` and confirm zero preview processes remain and the production Router is untouched.

## Explicit boundaries

- **Desktop width only in automation:** `preview-tui-driver.ts` runs at `120×36`; phone width (`48×24` / `40×24` / `32×24`) is not driven by `preview.ts` and stays manual until the preview adds a narrow grid.
- **Steps not yet shown green in recorded preview runs:** step 4 (Codex — `notRun`), step 5 unsent draft (not driven), step 8 (two-field free-text question — failing), steps 10–12 (manual, not driven by preview) and phone width (manual).
- **Local loopback preview only:** the preview runs isolated local Central, website and two test Macs on loopback; it does not replace hosted staging or [RELEASE.md](../../../../RELEASE.md).
