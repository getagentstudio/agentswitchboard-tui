import { rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { Effect } from "#gateway/effect-runtime";
import { createGatewayClient, PAGE_MAX_BYTES } from "#gateway/transport/gateway-client";
import {
  appTrace,
  completeLines,
  must,
  startProcess,
  stopProcess,
  TerminalHarness,
  until,
  verifySocket,
  type Executable,
  type Terminal,
} from "./fixture-terminal.ts";
import { allocateRuntimeDir } from "./v12-compiled-schedules.ts";

const ITEM_LIMIT_BYTES = 384 * 1024;
const UNSAFE_INT_LITERAL = "9007199254740993";
const ROUNDED_SAFE_LITERAL = "9007199254740992";

const target = {
  endpoint: { serviceId: "00000000-0000-4000-8000-000000000001", endpointId: "claude-local" },
  sessionId: "ses_fixture",
};

async function cycleVerbosityToMedium(
  terminal: TerminalHarness,
  pane: Terminal,
  labelPrefix: string,
): Promise<void> {
  terminal.sendKeys(pane, "C-p");
  await Bun.sleep(250);
  terminal.sendKeys(pane, "-l", "Verbosity");
  await terminal.visible(pane, `${labelPrefix}-palette-verbosity`, "Verbosity: Low");
  terminal.sendKeys(pane, "Enter");
  await Bun.sleep(250);
}

async function captureTranscriptSlices(
  terminal: TerminalHarness,
  pane: Terminal,
  labelPrefix: string,
): Promise<string> {
  const bottom = terminal.screen(pane);
  terminal.save(`${pane.name}-${labelPrefix}-bottom.txt`, bottom);

  terminal.sendKeys(pane, "PageUp");
  await Bun.sleep(200);
  const mid = terminal.screen(pane);
  terminal.save(`${pane.name}-${labelPrefix}-mid.txt`, mid);

  terminal.sendKeys(pane, "Home");
  await Bun.sleep(200);
  const top = terminal.screen(pane);
  terminal.save(`${pane.name}-${labelPrefix}-top.txt`, top);

  terminal.sendKeys(pane, "End");
  await Bun.sleep(200);

  return [top, mid, bottom].join("\n---SLICE---\n");
}

/**
 * Lasting compiled V1 check (Opus F2): expands recorded-turns tool rows in the real
 * compiled agstui screen and reads shell command, output, exit code, two-file diffs,
 * and custom tool row directly from the terminal pane.
 */
export async function expandAndVerifyRecordedToolRows(
  terminal: TerminalHarness,
  pane: Terminal,
): Promise<Record<string, unknown>> {
  await cycleVerbosityToMedium(terminal, pane, "v1-recorded");
  await terminal.visible(
    pane,
    "v1-recorded-expanded-bottom",
    "custom_probe",
    "9007199254740991",
  );
  const combined = await captureTranscriptSlices(terminal, pane, "v1-recorded-tools");

  const requiredTokens = [
    "cargo test -p agentstudio-gateway",
    "test result: ok. 14 passed; 0 failed",
    "Exit code: 0",
    "Patched src/alpha.ts",
    "const v = 1;",
    "const v = 2;",
    "Created src/beta.ts",
    "export const beta = true;",
    "custom_probe [epoch=7, sequence=9007199254740991, afterSequence=42]",
  ] as const;

  const missing = requiredTokens.filter((token) => !combined.includes(token));
  must(
    missing.length === 0,
    `V1 compiled expanded tool rows missing tokens on screen: ${missing.join(", ")}`,
  );

  return {
    step: "compiled-v1-recorded-tool-rows-on-screen",
    verifiedTokens: requiredTokens,
  };
}

function buildExact384KibItemFixture(): {
  readonly fixtureJson: string;
  readonly expectedItemCompact: string;
  readonly expectedItem: unknown;
} {
  const prefix =
    '{"id":"item_v4_384k","turn":"t_v4_384k","order":"1","firstSeenAtMs":1700000000000,"body":{"kind":"user","body":{"kind":"message","sender":"","text":{"cut":false,"text":"';
  const suffix = '"}}}}';
  const fillerLen = ITEM_LIMIT_BYTES - Buffer.byteLength(prefix, "utf8") - Buffer.byteLength(suffix, "utf8");
  must(fillerLen > 0, "384 KiB item template overflowed target size");
  const expectedItemCompact = `${prefix}${"a".repeat(fillerLen)}${suffix}`;
  must(
    Buffer.byteLength(expectedItemCompact, "utf8") === ITEM_LIMIT_BYTES,
    `Expected exact ${ITEM_LIMIT_BYTES}-byte item, got ${Buffer.byteLength(expectedItemCompact, "utf8")}`,
  );
  const expectedItem: unknown = JSON.parse(expectedItemCompact);
  const fixtureJson = `{"turns":[{"sequence":10,"item":${expectedItemCompact}}]}\n`;
  return { fixtureJson, expectedItemCompact, expectedItem };
}

function buildUnsafeIntegerToolFixtureJson(): string {
  return `{
  "turns": [
    {
      "sequence": 10,
      "item": {
        "id": "item_v1_unsafe_user",
        "turn": "t_unsafe",
        "order": "1",
        "firstSeenAtMs": 1700000001000,
        "body": {
          "kind": "user",
          "body": {
            "kind": "message",
            "sender": "",
            "text": { "cut": false, "text": "Verify unsafe tool input integer on compiled screen" }
          }
        }
      }
    },
    {
      "sequence": 20,
      "item": {
        "id": "item_v1_unsafe_shell",
        "turn": "t_unsafe",
        "order": "2",
        "firstSeenAtMs": 1700000001100,
        "body": {
          "kind": "assistant",
          "group": { "id": "grp_v1_unsafe", "order": "2" },
          "body": {
            "kind": "toolCall",
            "call": {
              "sourceName": { "cut": false, "text": "Bash" },
              "kind": "execute",
              "action": {
                "kind": "shell",
                "command": { "cut": false, "text": "echo v1-unsafe-check" }
              },
              "state": {
                "kind": "completed",
                "exitCode": 0,
                "output": { "cut": false, "text": "shell-output-ok" }
              },
              "locations": []
            }
          }
        }
      }
    },
    {
      "sequence": 30,
      "item": {
        "id": "item_v1_unsafe_probe",
        "turn": "t_unsafe",
        "order": "3",
        "firstSeenAtMs": 1700000001200,
        "body": {
          "kind": "assistant",
          "group": { "id": "grp_v1_unsafe", "order": "2" },
          "body": {
            "kind": "toolCall",
            "call": {
              "sourceName": { "cut": false, "text": "custom_probe" },
              "kind": "other",
              "action": {
                "kind": "other",
                "input": {
                  "kind": "value",
                  "value": {
                    "epoch": 7,
                    "sequence": ${UNSAFE_INT_LITERAL},
                    "afterSequence": 42
                  }
                }
              },
              "state": {
                "kind": "completed",
                "output": { "cut": false, "text": "probe-completed-ok" }
              },
              "locations": []
            }
          }
        }
      }
    },
    {
      "sequence": 40,
      "item": {
        "id": "item_v1_unsafe_msg",
        "turn": "t_unsafe",
        "order": "4",
        "firstSeenAtMs": 1700000001300,
        "body": {
          "kind": "assistant",
          "group": { "id": "grp_v1_unsafe", "order": "2" },
          "body": {
            "kind": "message",
            "text": { "cut": false, "text": "Unsafe integer turn rendered." }
          }
        }
      }
    }
  ]
}
`;
}

/**
 * Lasting compiled V4 384 KiB boundary proof (Opus F3) and V1 unsafe-integer
 * (`9007199254740993`) compiled screen proof (Opus F2), both driven through
 * the real compiled Rust `agentstudio-gateway` binary via `--fixture-file`.
 */
export async function runCompiledV1UnsafeIntAndV4LimitChecks(
  app: Executable,
  gateway: Executable,
  outputDir: string,
): Promise<{
  readonly outcomes: readonly string[];
  readonly steps: readonly Record<string, unknown>[];
}> {
  const outcomes: string[] = [];
  const steps: Record<string, unknown>[] = [];
  const temporary = allocateRuntimeDir(outputDir, "v14-");
  const evidence = join(outputDir, "compiled-v1-v4");
  let terminal: TerminalHarness | undefined;
  let gwProcess: Bun.Subprocess | undefined;

  try {
    terminal = new TerminalHarness(app, temporary, evidence);

    // 1. V4 (Opus F3): Exact 384 KiB item through real compiled Rust agentstudio-gateway.
    const built384 = buildExact384KibItemFixture();
    const fixture384Path = join(temporary, "v4-384k.json");
    writeFileSync(fixture384Path, built384.fixtureJson, { mode: 0o600 });
    const sock384 = join(temporary, "v4-384k.sock");
    const gw384Log = join(evidence, "gateway-v4-384k.log");
    gwProcess = startProcess(
      gateway,
      ["--fixture-socket", sock384, "--fixture-file", fixture384Path],
      gw384Log,
    );
    await until("V4 384 KiB Rust gateway ready", (): true | undefined =>
      completeLines(gw384Log).includes(`gateway-ready socket=${sock384}`) ? true : undefined,
    );
    verifySocket(sock384);
    terminal.verifyImage(gwProcess.pid, gateway);

    const client384 = createGatewayClient({ socketPath: sock384, platformFetch: fetch });
    const abort384 = new AbortController();
    const stream384 = await Effect.runPromise(client384.observe(target, abort384.signal));
    const receivedHistory: { readonly rawData: string; readonly item: unknown }[] = [];
    let sawSnapshotEnd = false;
    try {
      for await (const frame of stream384) {
        if (frame.kind === "history" && frame.record.event.kind === "sessionItem") {
          receivedHistory.push({ rawData: frame.rawData, item: frame.record.event.item });
        } else if (frame.kind === "snapshotEnd") {
          sawSnapshotEnd = true;
          break;
        }
      }
    } finally {
      abort384.abort();
    }
    must(
      sawSnapshotEnd && receivedHistory.length === 1,
      `V4 384 KiB expected exactly 1 item frame before snapshotEnd, got frames=${receivedHistory.length} snapshotEnd=${sawSnapshotEnd}`,
    );
    const singleFrame = receivedHistory[0];
    must(
      singleFrame !== undefined &&
        singleFrame.rawData.includes(built384.expectedItemCompact) &&
        isDeepStrictEqual(singleFrame.item, built384.expectedItem),
      "V4 384 KiB single SSE frame did not match exact 393216-byte item payload",
    );

    const page384 = await Effect.runPromise(
      client384.readPage(
        target,
        { selector: { kind: "newest" }, messageLimit: 5, maxBytes: PAGE_MAX_BYTES },
        new AbortController().signal,
      ),
    );
    const pageItems = page384.kind === "ok" ? page384.page.messages.flatMap((message) => message.items) : [];
    const pageItem = pageItems[0];
    must(
      pageItems.length === 1 && pageItem !== undefined && isDeepStrictEqual(pageItem, built384.expectedItem),
      "V4 384 KiB session_read_page did not return the exact 393216-byte item intact",
    );
    await stopProcess(gwProcess);
    gwProcess = undefined;
    steps.push({
      step: "compiled-v4-384kib-single-frame",
      itemBytes: ITEM_LIMIT_BYTES,
      sseFrames: receivedHistory.length,
      pageItems: pageItems.length,
    });
    outcomes.push(
      `V4 compiled 384 KiB boundary (Opus F3): exact ${ITEM_LIMIT_BYTES}-byte item arrived intact in 1 SSE frame + session_read_page with 0 splitting and 0 protocolError`,
    );

    // 2. V1 (Opus F2): Unsafe integer 9007199254740993 in position-named tool input on compiled screen.
    const fixtureUnsafePath = join(temporary, "v1-unsafe-int.json");
    writeFileSync(fixtureUnsafePath, buildUnsafeIntegerToolFixtureJson(), { mode: 0o600 });
    const sockUnsafe = join(temporary, "v1-unsafe.sock");
    const gwUnsafeLog = join(evidence, "gateway-v1-unsafe.log");
    gwProcess = startProcess(
      gateway,
      ["--fixture-socket", sockUnsafe, "--fixture-file", fixtureUnsafePath],
      gwUnsafeLog,
    );
    await until("V1 unsafe-int Rust gateway ready", (): true | undefined =>
      completeLines(gwUnsafeLog).includes(`gateway-ready socket=${sockUnsafe}`) ? true : undefined,
    );
    verifySocket(sockUnsafe);
    terminal.verifyImage(gwProcess.pid, gateway);

    const paneUnsafe = terminal.launch("v1-unsafe-int", sockUnsafe);
    await terminal.visible(
      paneUnsafe,
      "v1-unsafe-initial",
      "Unsafe integer turn rendered.",
      "Link: connected",
    );
    await cycleVerbosityToMedium(terminal, paneUnsafe, "v1-unsafe");
    const unsafeScreen = await terminal.visible(
      paneUnsafe,
      "v1-unsafe-expanded",
      "echo v1-unsafe-check",
      "shell-output-ok",
      "Exit code: 0",
      `custom_probe [epoch=7, sequence=${UNSAFE_INT_LITERAL}, afterSequence=42]`,
    );
    must(
      !unsafeScreen.includes(ROUNDED_SAFE_LITERAL),
      `V1 unsafe-int check detected rounded JS number ${ROUNDED_SAFE_LITERAL} on compiled screen`,
    );
    terminal.verifyRunning(paneUnsafe);
    await terminal.detach(paneUnsafe);
    const unsafeErrors = appTrace(paneUnsafe).filter((ev) => ev.kind === "tui-error");
    must(
      unsafeErrors.length === 0,
      `V1 unsafe-int check emitted unexpected tui-error(s): ${JSON.stringify(unsafeErrors)}`,
    );
    await stopProcess(gwProcess);
    gwProcess = undefined;
    steps.push({
      step: "compiled-v1-unsafe-integer-on-screen",
      verifiedLiteral: UNSAFE_INT_LITERAL,
      rejectedRoundedLiteral: ROUNDED_SAFE_LITERAL,
    });
    outcomes.push(
      `V1 compiled unsafe-int (Opus F2): expanded shell (command/output/exit) + custom_probe rendered exact ${UNSAFE_INT_LITERAL} (never ${ROUNDED_SAFE_LITERAL}) via real Rust gateway`,
    );
  } finally {
    try {
      terminal?.stop();
    } finally {
      try {
        if (gwProcess) await stopProcess(gwProcess);
      } finally {
        rmSync(temporary, { recursive: true, force: true });
      }
    }
  }

  return { outcomes, steps };
}
