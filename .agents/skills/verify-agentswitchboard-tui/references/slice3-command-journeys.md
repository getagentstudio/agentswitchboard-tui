# Slice 3 daily commands and `/btw`

Drives `/btw`, `/compact`, `/fork`, `/close`, `/archive` and the Wave 2 `Sessions` picker `All`/`Waiting`/`Archived` tabs on the signed native `agstui-ui`, through `fixture-relay` and the signed fixture gateway. It keeps one Chrome picture for each of 14 states at three grids: `120x36` (side chat docked, `[split]`), `76x30` and `48x24` (side chat full screen, `[full]`).

Expected outcomes come from the adopted Slice 3 design (`SLICE-3-DESIGN-AND-PLAN.md`, Part 2 and Part 3.2), its 42-cell picture matrix, and the Wave 2 `R68`/`R69`/`R70` rulings in `design.ts`, which the commission supplies. When a check fails, compare it with those sources before touching the check.

## Run

Needs macOS, the Developer ID Application identity for team `974QD84WVC`, Chrome (or `CHROME_BIN`), Bun with `@wterm 0.6.1`, Rust with `mbx` or `cargo gc`, the pinned `vendors/opencode` and `OPENTUI_LIB_DIR`. Run from the repository root. `--out` must not exist yet.

```sh
bun run scripts/verification/tui/verify-slice3-commands-wterm.ts --out <new-absolute-dir> [--grid 120x36|76x30|48x24]...
```

The default runs all three grids at once, each with its own gateway, UI process and home. `--grid` runs a subset, and its receipt says `scope: "subset"`. The driver refuses to run when `crates`, `ui-rs`, `vendors` or the root Cargo files differ from `HEAD`, because the picture names carry that commit.

## What it checks

The order matters: scripted live batches come before any "Session compacted" notice, and archiving comes last.

| Picture | What must be on screen or in `gateway.log` |
| --- | --- |
| `08-fork-success` | `/fork` from `Second daily session` opens the child under its own title, with `fixture-forked child=` logged |
| `14-core-transcript` | After search hit `#120` and tapping `Jump to latest`, the submitted prompt sits above live reply `#521` |
| `01-btw-empty` | Empty hint, placeholder and the badge for the grid |
| `03-btw-answered` | Second answer rendered as Markdown with every word whole |
| `05-btw-copy` | `Copied` shows while the typed draft stays, and the terminal received exactly the last answer |
| `02-btw-pending` | `Thinking...` while the main session gets a live update; at `120x36` both are in the picture |
| `07-compact-busy` | `/compact` during a running turn (`esc interrupt`) is refused, and the refusal says a turn is running |
| `10-close` | `Chat closed. Enter to reopen.`, and `Sessions` still lists the session |
| `06-compact-success` | One more `Session compacted` notice and no `Compaction queued` |
| `09-fork-refusal` | `/fork` from `Daily fixture` gives the reason in words, with the parent still open |
| `11-archive-dialog` | `Cancel` and `Archive permanently` both visible; `Cancel` sends no `archiveSession` |
| `12-picker-archived-hidden` | Under `All`, the archived row is hidden and the `Archived (1)` tab is shown |
| `13-picker-archived-shown` | After pressing `Tab` twice to `Archived (1)`, the row is highlighted and marked `Archived` on line 2 |
| `04-btw-error` | Opening the archived session shows `Chat archived. Read-only.`, and asking in `/btw` shows the reason while keeping the question in the input |

These checks have no picture of their own:

- Typing `concurrency now` one key at a time, with a live main-session update halfway, loses nothing, copies nothing and sends no side-chat command.
- `Ctrl+N` closes the thread. `Escape` then closes the panel without `interruptTurn`, and no side-chat text is in the visible main transcript.
- The refused fork's notice is not a raw HTTP status.
- `Ctrl+C` exits 0 with the alternate screen and terminal flags restored, no surviving process and no socket.

## Read the result

- `receipt.json` has the verdict, the commit, the binary digests, `cells.missing` and each failed step with its states. `PASS` with `scope: "all grids"` needs 42 captured cells and no failed step.
- `captures/<sha12>-<state>-<cols>x<rows>.png` are the pictures. Each `.original.json` beside one records its digests. Open every picture: the driver checks text, not looks.
- `<grid>/failures/` holds the screen at each failed step, as text and a picture. A failed step doesn't stop the run, so read the first failure at a grid before the later ones.
- `<grid>/gateway.log` and `<grid>/session.ansi` hold the whole run.

A missing cell means its state was not shown. Never fill it from a failure picture.

## Boundaries

- Local fixture gateway only. A real Router, Central, a real agent's side chat or compaction, and two Macs stay unverified.
- `sandbox-exec` denies the UI the macOS pasteboard, so `Ctrl+Y` cannot replace the clipboard of whoever runs this. Copying is read from the OSC 52 text the terminal receives; the write to the system clipboard stays unverified.
- The fixture's side chat echoes the question. The check that nothing joins the main transcript covers the visible screen, not the whole history.
- At `76x30` and `48x24` the live update behind the full-screen side chat is proven by the gateway log, then by the transcript after `Escape`.
