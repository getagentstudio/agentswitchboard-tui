# Stage 1, paging, search, approvals, queues and Wave 2 client journeys on the signed UI

Drives the signed native `agstui-ui` through `fixture-relay` against the signed fixture gateway across six groups (`stage1`, `paging`, `daily`, `client`, `watched-turn`, `live-claude`). Each scenario has its own gateway, socket and home. It covers Stage 1 (V1, V3, V4, V10, V11, V12), gw/DEL-07 (V7, V14), the P2-2 approval and size bounds (DEL-11, DEL-05), J3, J5 and J6, attachments/mentions/workspace/agent controls (`client`), live watched-turn transitions (`watched-turn`), and recorded Claude tool playback (`live-claude`) under the Wave 2 `R68`/`R69`/`R70` surface budget.

Everything is on one Mac with scripted history. The real link and a second Mac are in [two-mac-screen-switching.md](two-mac-screen-switching.md).

Expected outcomes come from the adopted design rows (`design.ts` of the daemon, gateway and TUI project, including Wave 2 `R68`–`R70` and `V24`), narrowed by the Lead rulings in [Limits the Lead set](#limits-the-lead-set). The commission supplies both.

## Run

Needs macOS, the Developer ID Application identity for team `974QD84WVC`, Chrome (or `CHROME_BIN`), Bun with `@wterm 0.6.1`, Rust with `mbx` or `cargo gc`, the pinned `vendors/opencode` and `OPENTUI_LIB_DIR`. Run from the repository root. `--out` must not exist yet.

```sh
bun run scripts/verification/tui/verify-stage1-and-paging-wterm.ts --out <new-absolute-dir> [--only <stage1|paging|daily|client|watched-turn|live-claude|scenario>]...
```

`--help` lists the scenarios. The driver refuses to run when `crates`, `ui-rs`, `vendors` or the root Cargo files differ from `HEAD`.

| Exit | Verdict | Meaning |
| --- | --- | --- |
| 0 | `PASS` | Every adopted outcome was observed |
| 2 | `FINDINGS` | The product was observed and differs from an adopted outcome |
| 1 | `FAIL` | An observation could not be made, so its outcome is unknown |

Send a `FINDING` to the Implementer or the Lead with its evidence. Never edit the check to match the screen: only a changed adopted source changes a check.

## What it checks

`receipt.json` prints each check's full outcome beside its id.

| Scenarios | What decides them |
| --- | --- |
| `recorded-turns` | Recorded Claude, Cursor and Antigravity turns in order. The driver pages from the first turn to the last. Tool rows with command, output, exit code and changes, both diffs of a two-file change, the plan entry in progress and the sub-agent's description |
| `item-at-limit`, `item-over-limit`, `closed-mid-read` | A 384 KiB item drawn whole from one page. A larger one refused with nothing half drawn. Closing the UI cancels the source read |
| `history-reset`, `changed-while-away`, `lost-gateway` | The screen shows the single muted recovery line (`Connection lost. Coming back by itself.`) when its gateway drops, keeps its rows without inventing a turn outcome, and reconnecting or returning shows only the replacement rows |
| `refused-actions`, `live-races-pages` | `/fork`, `/rewind` and an archived `/btw` (`Archived (1)` tab, `Chat archived. Read-only.`) refused in words. Live text that races a page drawn once, in order |
| `newest-page`, `oldest-jump`, `unloaded-changes`, `grouped-short-pages`, `abandoned-page` | Page, source-read and copy counters from `gateway_stats`, compared with the message numbers on screen |
| `edited-search`, `hit-in-context`, `depth-600`, `depth-601` | The newer search wins and the older one is cancelled. A hit opens in context with `Jump to latest`, which restores the live tail on tap. The depth limit holds, with a reason and a transcript still on screen |
| `approval-spoof-<grid>` at `120x36`, `76x30`, `48x24` | Announced only by Switchboard-authored `DEL-11`-fenced `<Agent> asks: approval needed` / `<Agent> asks: input needed` (zero untrusted agent title outside F7) and opened/answered in the Approvals dialog. The driver pages to its end: Allow does nothing before that, every row is drawn whole behind the agent's bar or is one of the dialog's own labels, and the exact option is decided. No control, bidi or zero-width character in the terminal's bytes |
| `prompt-bounds` | An image prompt refused before the gateway. The 4 MiB + 64 KiB command cap and the 256 KiB cap on other requests, each at the limit and one byte over |
| `queued-prompts`, `separate-approvals`, `repeated-attaches` | Single-line `N waiting` / `3 waiting · held: the Router was restarted` above composer with ordered prompts verified inside `Send now`. Allow and Decline via `C-p` `Approvals` / `asks:` and `Ctrl+X l` picker switching change only their own session. Eleven attaches that leave no process, socket, observation or growing copy |
| `client` (`file-*`, `mention-*`, `one-workspace`, `many-workspaces`, `attached-*`, `home-*`, `codex-catalog`) | Attachments, `C-p` `Remove attachments`, `@` mentions, Home submit folder picker (`Workspace`/`Folder`), agent/model/effort controls without retired `on another Mac` chrome across `48x24`, `80x30`, `120x36` |
| `watched-turn`, `live-claude` | Quiet idle state (`0` Switchboard idle chrome) vs OpenCode `esc interrupt` while running, live `<Agent> asks:` arrival/remote resolution, `Connection lost. Coming back by itself.` recovery, background-tab `Running` / `Needs approval` + `Waiting (1)` in `Sessions` without stealing focus, and recorded Claude tool calls across `120x36`, `80x30`, `48x24` |

## Read the result

- `receipt.json` has the verdict, the commit, the binary digests and every check with what was observed.
- `captures/` has 23 Chrome pictures. Open them: the driver checks text, not looks.
- `<scenario>/` has `cases.json`, `gateway.log`, the fixture and the screen at each step under `ui/`.
- `scope` says `all scenarios` only for a run without `--only`.

## Limits the Lead set

- **L2.** Depth 600 and 601 are both driven, as is a search edited while the first one runs. The receipt says what the screen did.
- **L3.** This repository enforces the 384 KiB inline prompt, the request caps and the text-only refusal. A real agent's `max_attachment_bytes` (3,000,000), `max_prompt_bytes` and `allowed_media_types` are enforced by `codex-router`, and stay unverified here.
- **L4.** The UI follows only the focused session and has no stale-tab marker. The check is that returning to a changed session reloads it.
- **L5.** The refusals are the current ones: `/fork`, `/rewind` and an archived `/btw`. The history-replaced and lost-gateway notices are driven. No journey injects a dropped link between gateway and daemon, `Connection uncertain`, `Status unknown` or a refused ticket, so their notices stay unverified on the signed UI.

## Not covered

- A real Router, Central, a real agent or a second Mac.
- Text that streams into an open reply. The fixture gateway sends finished items only.
- The macOS pasteboard, which the sandbox denies to the UI.
