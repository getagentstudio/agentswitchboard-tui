import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Effect } from "#gateway/effect-runtime";
import { createGatewayClient } from "#gateway/transport/gateway-client";
import {
  appTrace,
  completeLines,
  must,
  startProcess,
  stopProcess,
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

function makeSimpleHistory(): ScriptedRecord[] {
  return [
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
}

function makeMultiPartHistory(): ScriptedRecord[] {
  return [
    {
      sequence: 10n,
      event: {
        kind: "sessionItem",
        item: {
          id: "mp_u1",
          turn: "t_mp",
          order: "1",
          firstSeenAtMs: 1_700_000_000_000,
          body: {
            kind: "user",
            body: { kind: "message", sender: "", text: { cut: false, text: "Run multipart check" } },
          },
        },
      },
    },
    {
      sequence: 20n,
      event: {
        kind: "sessionItem",
        item: {
          id: "mp_text_1",
          turn: "t_mp",
          order: "2",
          firstSeenAtMs: 1_700_000_000_001,
          body: {
            kind: "assistant",
            group: { id: "grp_mp", order: "2" },
            body: { kind: "message", text: { cut: false, text: "Multipart first paragraph" } },
          },
        },
      },
    },
    {
      sequence: 30n,
      event: {
        kind: "sessionItem",
        item: {
          id: "mp_tool_1",
          turn: "t_mp",
          order: "3",
          firstSeenAtMs: 1_700_000_000_002,
          body: {
            kind: "assistant",
            group: { id: "grp_mp", order: "2" },
            body: {
              kind: "toolCall",
              call: {
                kind: "execute",
                action: { kind: "shell", command: { cut: false, text: "echo multipart-ok" } },
                locations: [],
                state: { kind: "completed", output: { cut: false, text: "multipart-ok" }, exitCode: 0 },
              },
            },
          },
        },
      },
    },
    {
      sequence: 40n,
      event: {
        kind: "sessionItem",
        item: {
          id: "mp_text_2",
          turn: "t_mp",
          order: "4",
          firstSeenAtMs: 1_700_000_000_003,
          body: {
            kind: "assistant",
            group: { id: "grp_mp", order: "2" },
            body: { kind: "message", text: { cut: false, text: "Multipart second paragraph" } },
          },
        },
      },
    },
  ];
}

function writeFaultPlugin(dir: string, code: string): string {
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  writeFileSync(join(dir, "tui.tsx"), code, { mode: 0o600 });
  return dir;
}

export async function runCompiledV12ScriptedFaultSchedules(
  app: Executable,
  gateway: Executable,
  outputDir: string,
): Promise<{ readonly outcomes: readonly string[]; readonly v12Steps: readonly Record<string, unknown>[] }> {
  const outcomes: string[] = [];
  const v12Steps: Record<string, unknown>[] = [];
  const temporary = allocateRuntimeDir(outputDir, "v12-");
  const evidence = join(outputDir, "compiled-v12");
  let terminal: TerminalHarness | undefined;
  let gwA: ReturnType<typeof startScriptedUnixGateway> | undefined;
  let gwB: ReturnType<typeof startScriptedUnixGateway> | undefined;
  let gwC: ReturnType<typeof startScriptedUnixGateway> | undefined;
  let rustOversizedGw: Bun.Subprocess | undefined;

  try {
    terminal = new TerminalHarness(app, temporary, evidence);

    // Schedule A (F2 + F4): Multi-part Router group (2 text parts + 1 tool) at cut 40:
    // - Explicitly asserts witnessAckIndex >= 0 && witnessAckIndex < pageServedIndex.
    // - Live update to 2nd text part at seq 50 confirms matched=true, positionFrozen=false,
    //   confirmedPosition=50 with ZERO repair page (pageRequests === 1)!
    // - Live prefix append at seq 55 emits real sse-text-delta at ordinal=1 and advances to 55.
    const sockA = join(temporary, "v12a.sock");
    gwA = startScriptedUnixGateway({
      socketPath: sockA,
      history: makeMultiPartHistory(),
      pageDelayMs: 80,
    });
    const paneA = terminal.launch("v12-schedule-a", sockA);
    await terminal.visible(
      paneA,
      "v12-multipart-initial",
      "Multipart first paragraph",
      "Multipart second paragraph",
      "Link: connected",
    );
    const cut40Answer = await until(
      "compiled V12 Schedule A cut-40 witness-answer",
      (): Record<string, unknown> | undefined =>
        appTrace(paneA).find(
          (ev) =>
            ev.kind === "witness-answer" &&
            ev.matched === true &&
            ev.accepted === true &&
            ev.positionFrozen === false &&
            ev.confirmedPosition === "40",
        ),
    );
    const traceA1 = appTrace(paneA);
    const ackIdx = traceA1.findIndex(
      (ev) => ev.kind === "witness-ack" && ev.accepted === true && ev.recorded === true,
    );
    const pageIdx = traceA1.findIndex((ev) => ev.kind === "page-served" && ev.status === 200);
    must(
      ackIdx >= 0 && pageIdx >= 0 && ackIdx < pageIdx,
      `Schedule A ACK-before-body failed: ackIdx=${ackIdx}, pageIdx=${pageIdx}`,
    );

    // Regular live Router update to 2nd text part at seq 50 -> MUST match directly with zero repair!
    gwA.pushLive({
      sequence: 50n,
      event: {
        kind: "sessionItem",
        item: {
          id: "mp_text_2",
          turn: "t_mp",
          order: "4",
          firstSeenAtMs: 1_700_000_000_004,
          body: {
            kind: "assistant",
            group: { id: "grp_mp", order: "2" },
            body: { kind: "message", text: { cut: false, text: "Multipart second updated" } },
          },
        },
      },
    });
    await terminal.visible(
      paneA,
      "v12-multipart-live-50",
      "Multipart first paragraph",
      "Multipart second updated",
    );
    const live50Answer = await until(
      "compiled V12 Schedule A live-batch seq-50 witness matched without repair",
      (): Record<string, unknown> | undefined =>
        appTrace(paneA).find(
          (ev) =>
            ev.kind === "witness-answer" &&
            ev.matched === true &&
            ev.accepted === true &&
            ev.positionFrozen === false &&
            ev.confirmedPosition === "50",
        ),
    );
    must(
      gwA.pageRequests === 1,
      `F2 multipart live update triggered unexpected repair page (pageRequests=${gwA.pageRequests})`,
    );

    // Strict prefix append at seq 55 -> real sse-text-delta at ordinal 1 + confirmedPosition 55!
    gwA.pushLive({
      sequence: 55n,
      event: {
        kind: "sessionItem",
        item: {
          id: "mp_text_2",
          turn: "t_mp",
          order: "4",
          firstSeenAtMs: 1_700_000_000_005,
          body: {
            kind: "assistant",
            group: { id: "grp_mp", order: "2" },
            body: { kind: "message", text: { cut: false, text: "Multipart second updated + delta" } },
          },
        },
      },
    });
    await terminal.visible(paneA, "v12-multipart-delta-55", "Multipart second updated + delta");
    const deltaTrace = await until(
      "compiled V12 Schedule A sse-text-delta at ordinal 1",
      (): Record<string, unknown> | undefined =>
        appTrace(paneA).find(
          (ev) =>
            ev.kind === "sse-text-delta" &&
            ev.messageId === "msg_grp_mp" &&
            ev.ordinal === 1,
        ),
    );
    const live55Answer = await until(
      "compiled V12 Schedule A live-batch seq-55 witness matched",
      (): Record<string, unknown> | undefined =>
        appTrace(paneA).find(
          (ev) =>
            ev.kind === "witness-answer" &&
            ev.matched === true &&
            ev.accepted === true &&
            ev.positionFrozen === false &&
            ev.confirmedPosition === "55",
        ),
    );
    must(gwA.pageRequests === 1, `Expected still 1 page request after delta, got ${gwA.pageRequests}`);
    gwA.endObserve("completed");
    await terminal.visible(
      paneA,
      "v12-multipart-link-lost",
      "Multipart first paragraph",
      "Multipart second updated + delta",
      "Link: lost",
    );
    await terminal.detach(paneA);
    gwA.stop();
    gwA = undefined;
    v12Steps.push({
      step: "compiled-v12-schedule-a-multipart",
      ackIdx,
      pageIdx,
      cut40Answer,
      live50Answer,
      deltaTrace,
      live55Answer,
    });
    outcomes.push(
      `V12 compiled Schedule A (F2+F4): ackIdx=${ackIdx}<pageIdx=${pageIdx}, multipart live seq=50 matched directly (digest=${String(live50Answer.actualDigest).slice(0, 12)}..., 0 repairs), seq=55 sse-text-delta ordinal=1 confirmedPosition=55`,
    );

    // Schedule B (F4 negative): Declined ACK -> HTTP 503 -> automatic refresh -> verified recovery!
    const sockB = join(temporary, "v12b.sock");
    gwB = startScriptedUnixGateway({ socketPath: sockB, history: makeSimpleHistory() });
    const declinePlugin = writeFaultPlugin(
      join(temporary, "v12-decline-ack"),
      `export default {
  id: "v12.fault.declineAck",
  setup(ctx) {
    const rpc = ctx.client.rpc({
      id: "switchboard.stage1",
      methods: { witnessAck: { input: {}, output: {} } },
    });
    let declined = false;
    ctx.data.on("rpc.switchboard.stage1.witnessBegin", (ev) => {
      if (declined) return;
      declined = true;
      const b = ev.data;
      void rpc.witnessAck({
        groupId: b.groupId,
        sessionId: b.sessionId,
        machineId: b.machineId,
        consumerId: b.consumerId,
        linkId: b.linkId,
        attachmentId: b.attachmentId,
        historyId: b.historyId,
        generation: b.generation,
        accepted: false,
        reason: "v12-injected-decline",
      });
    });
  },
};
`,
    );
    const paneB = terminal.launch("v12-schedule-b", sockB, ["--extra-plugin", declinePlugin]);
    await terminal.visible(paneB, "v12-declined-ack-recovered", "V12 witnessed history row");
    const recoveredB = await until(
      "compiled V12 Schedule B recovery witness-answer after 503",
      (): Record<string, unknown> | undefined =>
        appTrace(paneB).find(
          (ev) =>
            ev.kind === "witness-answer" &&
            ev.matched === true &&
            ev.accepted === true &&
            ev.positionFrozen === false &&
            ev.confirmedPosition === "20",
        ),
    );
    const traceB = appTrace(paneB);
    const declinedAck = traceB.find(
      (ev) => ev.kind === "witness-ack" && ev.accepted === false && ev.recorded === true,
    );
    const page503 = traceB.find((ev) => ev.kind === "page-served" && ev.status === 503);
    must(declinedAck !== undefined && page503 !== undefined, `Schedule B missing 503/decline: ${JSON.stringify(traceB)}`);
    await terminal.detach(paneB);
    gwB.stop();
    gwB = undefined;
    v12Steps.push({ step: "compiled-v12-schedule-b-declined-ack", declinedAck, page503, recoveredB });
    outcomes.push(
      `V12 compiled Schedule B (F4): declined ACK returned HTTP 503 (pos=0) then auto-refreshed to confirmedPosition=${String(recoveredB.confirmedPosition)}`,
    );

    // Schedule C (F4 negatives):
    // 1. Wrong bound nonce & reused consumed nonce rejected by real shim (R24).
    // 2. Real R53 wrong ordered-store detection by the real Stage 1 plugin on a non-last text edit,
    //    freezing confirmedPosition=40 and automatically healing via repair page F2 (gen=2, pos=50)!
    const sockC = join(temporary, "v12c.sock");
    const mpInitial = makeMultiPartHistory();
    gwC = startScriptedUnixGateway({ socketPath: sockC, history: mpInitial });
    const nonceProbePlugin = writeFaultPlugin(
      join(temporary, "v12-nonce-probe"),
      `export default {
  id: "v12.fault.nonceProbe",
  setup(ctx) {
    const rpc = ctx.client.rpc({
      id: "switchboard.stage1",
      methods: { witnessAnswer: { input: {}, output: {} } },
    });
    let probed = false;
    ctx.data.on("rpc.switchboard.stage1.witnessCheck", (ev) => {
      if (probed) return;
      probed = true;
      const c = ev.data;
      const base = {
        ...(c.groupId !== undefined && c.groupId !== null ? { groupId: c.groupId } : {}),
        sessionId: c.sessionId,
        machineId: c.machineId,
        consumerId: c.consumerId,
        linkId: c.linkId,
        attachmentId: c.attachmentId,
        historyId: c.historyId,
        generation: c.generation,
        rangeStart: c.rangeStart,
        rangeEnd: c.rangeEnd,
      };
      setTimeout(() => {
        void (async () => {
          await rpc.witnessAnswer({ ...base, markerNonce: "mk_wrong_999", matched: true, actualDigest: c.expectDigest, detail: "wrong-nonce" });
          await rpc.witnessAnswer({ ...base, markerNonce: c.markerNonce, matched: true, actualDigest: c.expectDigest, detail: "reused-nonce" });
        })();
      }, 25);
    });
  },
};
`,
    );
    const paneC = terminal.launch("v12-schedule-c", sockC, ["--extra-plugin", nonceProbePlugin]);
    await terminal.visible(
      paneC,
      "v12-schedule-c-initial",
      "Multipart first paragraph",
      "Multipart second paragraph",
    );
    const wrongNonce = await until(
      "compiled V12 Schedule C wrong-nonce rejection",
      (): Record<string, unknown> | undefined =>
        appTrace(paneC).find(
          (ev) =>
            ev.kind === "witness-answer" &&
            ev.markerNonce === "mk_wrong_999" &&
            ev.accepted === false &&
            ev.confirmedPosition === "40",
        ),
    );
    const reusedNonce = await until(
      "compiled V12 Schedule C reused-nonce rejection",
      (): Record<string, unknown> | undefined =>
        appTrace(paneC).find(
          (ev) =>
            ev.kind === "witness-answer" &&
            ev.markerNonce === "mk_1_1" &&
            ev.accepted === false &&
            ev.confirmedPosition === "40",
        ),
    );

    // Trigger genuine R53 ordered-store divergence by revising the 1st (non-last) text part at seq 50:
    // OpenCode's live editText mutates the last text part instead, so the real Stage 1 plugin
    // detects mismatch -> freezes pos=40 -> triggers F2 repair -> heals screen to pos=50!
    const revisedFirst: ScriptedRecord = {
      sequence: 50n,
      event: {
        kind: "sessionItem",
        item: {
          id: "mp_text_1",
          turn: "t_mp",
          order: "2",
          firstSeenAtMs: 1_700_000_000_006,
          body: {
            kind: "assistant",
            group: { id: "grp_mp", order: "2" },
            body: { kind: "message", text: { cut: false, text: "Multipart first REPAIRED" } },
          },
        },
      },
    };
    gwC.setHistory([mpInitial[0]!, mpInitial[2]!, mpInitial[3]!, revisedFirst]);
    gwC.pushLive(revisedFirst);

    const recoveredC = await until(
      "compiled V12 Schedule C R53 mismatch followed by gen-2 repair confirmation at pos 50",
      (): Record<string, unknown> | undefined =>
        appTrace(paneC).find(
          (ev) =>
            ev.kind === "witness-answer" &&
            ev.matched === true &&
            ev.accepted === true &&
            ev.positionFrozen === false &&
            ev.confirmedPosition === "50" &&
            Number(ev.generation ?? 0) >= 2,
        ),
    );
    await terminal.visible(
      paneC,
      "v12-schedule-c-repaired",
      "Multipart first REPAIRED",
      "Multipart second paragraph",
    );
    const traceC = appTrace(paneC);
    const wrongStore = traceC.find(
      (ev) =>
        ev.kind === "witness-answer" &&
        ev.matched === false &&
        ev.accepted === true &&
        ev.positionFrozen === true &&
        ev.confirmedPosition === "40",
    );
    must(
      wrongStore !== undefined,
      `Schedule C missing real R53 wrong-store detection: ${JSON.stringify(traceC)}`,
    );
    await terminal.detach(paneC);
    gwC.stop();
    gwC = undefined;
    v12Steps.push({
      step: "compiled-v12-schedule-c-nonce-and-r53",
      wrongNonce,
      reusedNonce,
      wrongStore,
      recoveredC,
    });
    outcomes.push(
      `V12 compiled Schedule C (F4): wrong & reused nonces rejected (pos=40), real R53 store mismatch froze pos=40, repair gen=${String(recoveredC.generation)} healed to confirmedPosition=${String(recoveredC.confirmedPosition)}`,
    );

    // Schedule D (F4): Real >512 KiB item through compiled Rust `agentstudio-gateway --oversized-fixture`!
    const sockD = join(temporary, "v12d.sock");
    const gwDLog = join(evidence, "gateway-oversized.log");
    rustOversizedGw = startProcess(
      gateway,
      ["--fixture-socket", sockD, "--oversized-fixture"],
      gwDLog,
    );
    await until("real Rust oversized gateway ready", (): true | undefined =>
      completeLines(gwDLog).includes(`gateway-ready socket=${sockD}`) ? true : undefined,
    );
    const clientD = createGatewayClient({ socketPath: sockD, platformFetch: fetch });
    let oversizedError = "";
    let yieldedBeforeError = 0;
    try {
      const framesD = await Effect.runPromise(clientD.observe(target, new AbortController().signal));
      for await (const _frame of framesD) {
        yieldedBeforeError += 1;
      }
    } catch (error) {
      oversizedError = error instanceof Error ? error.message : String(error);
    }
    must(
      yieldedBeforeError === 0 && oversizedError.includes("ProtocolError"),
      `Real Rust oversized gateway client failed: yielded=${yieldedBeforeError}, error=${oversizedError}`,
    );
    // Also launch compiled agstui against the real Rust oversized gateway and verify 0 snapshots committed!
    const paneD = terminal.launch("v12-schedule-d-oversized", sockD);
    await until("compiled agstui refused oversized Rust gateway cleanly", (): true | undefined =>
      appTrace(paneD).some((ev) => ev.kind === "profile-closed") ? true : undefined,
    );
    const traceD = appTrace(paneD);
    must(
      !traceD.some((ev) => ev.kind === "snapshot"),
      `Compiled agstui must not commit snapshot on oversized Rust item: ${JSON.stringify(traceD)}`,
    );
    await stopProcess(rustOversizedGw);
    rustOversizedGw = undefined;
    v12Steps.push({
      step: "compiled-v12-schedule-d-real-rust-oversized",
      yieldedBeforeError,
      error: oversizedError,
      appSnapshotCommitted: false,
    });
    outcomes.push(
      "V12 compiled Schedule D (F4): real Rust agentstudio-gateway >512 KiB item emitted protocolError with 0 partial items and compiled agstui committed 0 snapshots",
    );
  } finally {
    gwA?.stop();
    gwB?.stop();
    gwC?.stop();
    if (rustOversizedGw) await stopProcess(rustOversizedGw);
    try {
      terminal?.stop();
    } finally {
      rmSync(temporary, { recursive: true, force: true });
    }
  }

  return { outcomes, v12Steps };
}
