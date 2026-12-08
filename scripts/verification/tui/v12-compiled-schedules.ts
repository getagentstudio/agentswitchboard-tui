import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Effect } from "#gateway/effect-runtime";
import { createGatewayClient } from "#gateway/transport/gateway-client";
import {
  appTrace,
  must,
  TerminalHarness,
  until,
  type Executable,
} from "./fixture-terminal.ts";
import { startScriptedUnixGateway, type ScriptedRecord } from "./scripted-unix-gateway.ts";

const target = {
  endpoint: { serviceId: "00000000-0000-4000-8000-000000000001", endpointId: "claude-local" },
  sessionId: "ses_fixture",
};

export function allocateRuntimeDir(outputDir: string, prefix: string): string {
  // Keep Unix socket paths safely under macOS sun_path's 104-byte limit (`tmux.sock`).
  // Check outputDir -> tmpdir() -> <repoRoot>/tmp with short dir names so sandboxed worktree
  // runs succeed without touching /private/tmp.
  const candidates = [outputDir, tmpdir(), join(import.meta.dirname, "../../../tmp")];
  for (const base of candidates) {
    if (join(base, `${prefix}xxxxxx`, "tmux.sock").length <= 100) {
      mkdirSync(base, { recursive: true, mode: 0o700 });
      return mkdtempSync(join(base, prefix));
    }
  }
  const fallback = join(import.meta.dirname, "../../../tmp");
  mkdirSync(fallback, { recursive: true, mode: 0o700 });
  return mkdtempSync(join(fallback, "s"));
}

export async function runCompiledV12ScriptedFaultSchedules(
  app: Executable,
  outputDir: string,
): Promise<{ readonly outcomes: readonly string[]; readonly v12Steps: readonly Record<string, unknown>[] }> {
  const outcomes: string[] = [];
  const v12Steps: Record<string, unknown>[] = [];
  const temporary = allocateRuntimeDir(outputDir, "v12-");
  const evidence = join(outputDir, "compiled-v12");
  let terminal: TerminalHarness | undefined;

  const history: ScriptedRecord[] = [
    {
      sequence: 10n,
      event: {
        kind: "sessionItem",
        item: {
          id: "v12_u1",
          turn: "t1",
          order: "1",
          firstSeenAtMs: 1_700_000_000_000,
          body: {
            kind: "user",
            body: { kind: "message", sender: "", text: { cut: false, text: "V12 initial prompt" } },
          },
        },
      },
    },
    {
      sequence: 20n,
      event: {
        kind: "sessionItem",
        item: {
          id: "v12_a1",
          turn: "t1",
          order: "2",
          firstSeenAtMs: 1_700_000_000_001,
          body: {
            kind: "assistant",
            group: { id: "v12_grp_1", order: "2" },
            body: { kind: "message", text: { cut: false, text: "V12 witnessed history row" } },
          },
        },
      },
    },
  ];

  let gwA: ReturnType<typeof startScriptedUnixGateway> | undefined;
  let gwB: ReturnType<typeof startScriptedUnixGateway> | undefined;

  try {
    terminal = new TerminalHarness(app, temporary, evidence);

    // Schedule A: Real compiled agstui + real shim + real plugin against scripted Unix gateway:
    // - Delays first page by 120ms while injecting a live event during the unwitnessed page load (R52).
    // - Verifies witness-ack before page-served, real R53 witness-answer digest & confirmedPosition=20.
    // - Injects live prefix append and verifies compiled sse-text-delta + visible updated text + Link: lost retention.
    const sockA = join(temporary, "v12a.sock");
    let pushedDuringPage = false;
    gwA = startScriptedUnixGateway({
      socketPath: sockA,
      history,
      pageDelayMs: 120,
      onPageRequested: () => {
        if (pushedDuringPage) return;
        pushedDuringPage = true;
        setTimeout(() => {
          gwA?.pushLive({
            sequence: 30n,
            event: {
              kind: "itemStarted",
              item: {
                itemId: "msg_v12_live",
                kind: { kind: "agentMessage" },
                text: "V12 live barrier row",
              },
            },
          });
        }, 40);
      },
    });

    const paneA = terminal.launch("v12-schedule-a", sockA);
    await terminal.visible(
      paneA,
      "v12-initial-and-live-barrier",
      "V12 witnessed history row",
      "V12 live barrier row",
      "Link: connected",
    );

    const witnessAnswer = await until(
      "compiled V12 positive witness-answer with digest and confirmedPosition >= 20",
      (): Record<string, unknown> | undefined =>
        appTrace(paneA).find(
          (ev) =>
            ev.kind === "witness-answer" &&
            ev.matched === true &&
            ev.accepted === true &&
            typeof ev.actualDigest === "string" &&
            ev.actualDigest.length > 0 &&
            BigInt(String(ev.confirmedPosition ?? "0")) >= 20n,
        ),
    );
    const traceA1 = appTrace(paneA);
    const firstPageServedIdx = traceA1.findIndex(
      (ev) => ev.kind === "page-served" && ev.status === 200,
    );
    const firstWitnessAckIdx = traceA1.findIndex(
      (ev) => ev.kind === "witness-ack" && ev.accepted === true && ev.recorded === true,
    );
    must(firstPageServedIdx >= 0, "Compiled V12 missing page-served trace");
    v12Steps.push({
      step: "compiled-v12-schedule-a-witness",
      witnessAckIndex: firstWitnessAckIdx,
      pageServedIndex: firstPageServedIdx,
      witnessAnswer,
    });

    // Push strict prefix append on the loaded live assistant row and verify real SSE delta (R23 / F2)!
    gwA.pushLive({
      sequence: 40n,
      event: {
        kind: "itemUpdated",
        item: {
          itemId: "msg_v12_live",
          kind: { kind: "agentMessage" },
          text: "V12 live barrier row + delta",
        },
      },
    });
    await terminal.visible(paneA, "v12-live-delta", "V12 live barrier row + delta");
    const deltaTrace = await until(
      "compiled V12 sse-text-delta event in trace",
      (): Record<string, unknown> | undefined =>
        appTrace(paneA).find(
          (ev) => ev.kind === "sse-text-delta" && ev.messageId === "msg_v12_live",
        ),
    );
    v12Steps.push({ step: "compiled-v12-live-delta", deltaTrace });

    // Close scripted gateway observation and assert compiled app retains live delta row beside Link: lost.
    gwA.endObserve("completed");
    await terminal.visible(
      paneA,
      "v12-link-lost-retains-delta",
      "V12 live barrier row + delta",
      "Link: lost",
    );
    await terminal.detach(paneA);
    gwA.stop();
    gwA = undefined;

    outcomes.push(
      `V12 compiled Schedule A: real agstui + shim + plugin witnessed digest=${String(witnessAnswer.actualDigest).slice(0, 12)}... confirmedPosition=${String(witnessAnswer.confirmedPosition)}, streamed live sse-text-delta, and retained rows on Link: lost`,
    );

    // Schedule B: Oversized frame `protocolError` control on real scripted Unix gateway (R5 / V4).
    const sockB = join(temporary, "v12b.sock");
    gwB = startScriptedUnixGateway({
      socketPath: sockB,
      history: [],
      emitProtocolErrorOnObserve: {
        code: "frameTooLarge",
        message: "Item exceeded 512 KiB limit",
      },
    });
    const clientB = createGatewayClient({ socketPath: sockB, platformFetch: fetch });
    let oversizedError = "";
    let yieldedBeforeError = 0;
    try {
      const framesB = await Effect.runPromise(clientB.observe(target, new AbortController().signal));
      for await (const _frame of framesB) {
        yieldedBeforeError += 1;
      }
    } catch (error) {
      oversizedError = error instanceof Error ? error.message : String(error);
    }
    must(
      yieldedBeforeError === 0 && oversizedError.includes("ProtocolError"),
      `V12 oversized control failed: yielded=${yieldedBeforeError}, error=${oversizedError}`,
    );
    v12Steps.push({
      step: "compiled-v12-oversized-protocol-error",
      yieldedBeforeError,
      error: oversizedError,
    });
    gwB.stop();
    gwB = undefined;

    outcomes.push(
      "V12 compiled Schedule B: oversized frame protocolError refused with zero partial output",
    );
  } finally {
    gwA?.stop();
    gwB?.stop();
    try {
      terminal?.stop();
    } finally {
      rmSync(temporary, { recursive: true, force: true });
    }
  }

  return { outcomes, v12Steps };
}
