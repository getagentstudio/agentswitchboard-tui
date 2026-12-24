# Screen switching over the real link to another Mac

Measures the signed native `agstui-ui` switching, opening and paging sessions, and receiving text, with the daemon on another Mac. It runs the same steps against a second daemon on this Mac and reports what the far path adds, pair by pair.

**It measures. It never closes R41.** A default run is 300 pairs, and R41 asks for at least 1,000 in each condition. Its times end at the drawn frame, an upper bound on when the text reached the UI's store. The design sets the bar at the store and has the drawn frame reported beside it. The verdict is `MEASURED` or `FAIL`, and the D19 bars are printed beside the numbers without being enforced.

```text
agstui-ui -> fixture-relay (timing log) -> agentstudio-gateway --remote-link -> QUIC -> agentstudio-daemon -> scripted Router
[---------------------------- this Mac ----------------------------]                    [----- far Mac, or this Mac -----]
```

## Run

Needs what [stage1-paging-journeys.md](stage1-paging-journeys.md#run) needs, plus a far Mac of the same architecture that accepts `ssh` without a prompt and is reachable over UDP at the given address.

```sh
bun run scripts/verification/tui/verify-two-mac-screen-switching.ts --out <new-absolute-dir> --far-ssh <host> --far-address <IPv4>
```

- The default is 3 blocks of 100 pairs. `--blocks` and `--pairs-per-block` change that, up to 200 pairs so a block ends before its five-minute ticket does.
- `--smoke` runs one block of 4 pairs to check the apparatus. Without a far Mac it uses two daemons on this one. Its numbers are not a timing result.
- A timing run refuses to start when this Mac's load is over 0.5 per core or a compiler is running. `--allow-busy` runs anyway, and the receipt says so. Check the far Mac's load yourself: the driver doesn't.

## What it records

| Measurement | From | To |
| --- | --- | --- |
| `switches`, `firstOpens` | `Enter` in the picker | The chunk that draws the session's newest message, which was saved just before |
| `pageUp`, `pageDown` | The key | The last chunk that moves the rows, with message numbers unbroken |
| `olderPages` | The page request at FD 3 | Its last byte |
| `savedText` | The far Router saving a message | The chunk that draws it. It crosses two clocks |
| `unsavedTextToFd3` | The far Router pushing streamed text | Its arrival at the UI's observation stream. It crosses two clocks |
| `fd3Breakdown` | Each switch | Key to request, first byte, last byte and drawn |

- Each number is what one pair adds. The intervals for p50, p90 and p99 come from resampling runs of neighbouring pairs inside each block.
- A failed or timed-out action counts as slower than any threshold. A measurement with no completed pair fails the run.
- Any switch without its FD 3 breakdown, on either path, fails the run closed (exit `1`).
- The two clocks are compared once per block. `clock.errorMs` bounds the error, and an added text time smaller than it means nothing.
- `daemon-stats` and `gateway-stats` are checked live and at shutdown against 4,718,592 and 3,145,728 bytes. `daemon-quic-config` must show the 262,144-byte control reserve. Peaks are the largest over connections.

## Read the result

- `receipt.json` has the verdict, the limits of the run, the load before and after, the summaries, the telemetry and the binary digests.
- `samples.json` has every pair, so the summaries can be recomputed.
- `captures/` has `picker`, `session-a`, `session-b` and `live-text`, all from the far path.
- `block-<n>/<local|remote>/` has the gateway log, the FD 3 timing log and the UI session.

## Safety

- The far runner's output carries short-lived tickets. The driver parses it in memory, shows a ticket only as `[ticket]`, and writes one only into the private gateway configuration that it deletes. Never save the runner's raw output.
- On the far Mac it creates one directory under `/private/tmp`, runs one process and removes both. It checks the process by the PID it recorded and never touches another gateway or daemon. If it dies early, look for a leftover `two-mac-far.*` directory.

## Not covered

- **Streamed text on the screen.** The far runner's `push_live` never opens its item, while a real Router saves an empty item first. The UI draws streamed text only into an opened item, so this text stops at FD 3. Closing the gap needs the far runner to open an assistant item.
- R41's cold, agent-busy and loaded conditions, its 1,000 pairs, and the UI's store time.
- Reconnecting after the link drops, a real Router and hosted Central.
