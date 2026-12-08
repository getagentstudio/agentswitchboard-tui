import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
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
import {
  makeMultiPartHistory,
  makeSimpleHistory,
  startScriptedUnixGateway,
  writeFaultPlugin,
  type ScriptedRecord,
} from "./scripted-unix-gateway.ts";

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
    // - Asserts witnessAckIndex >= 0 && witnessAckIndex < pageServedIndex.
    // - Non-last (first) text part live edit at seq 50 uses whole-message replacement, retains
    //   both parts + tool, and confirms directly at pos=50 with 0 repair pages!
    // - Last (second) text part live edit at seq 55 + strict prefix append at seq 60 emit
    //   sse-text-delta at ordinal=1 and confirm at pos=55, 60 with 0 repair pages!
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

    // Non-last (first) text part live Router edit at seq 50 -> whole-message replace, 0 repairs!
    gwA.pushLive({
      sequence: 50n,
      event: {
        kind: "sessionItem",
        item: {
          id: "mp_text_1",
          turn: "t_mp",
          order: "2",
          firstSeenAtMs: 1_700_000_000_004,
          body: {
            kind: "assistant",
            group: { id: "grp_mp", order: "2" },
            body: { kind: "message", text: { cut: false, text: "Multipart first REVISED" } },
          },
        },
      },
    });
    await terminal.visible(
      paneA,
      "v12-multipart-first-part-50",
      "Multipart first REVISED",
      "Multipart second paragraph",
    );
    const live50Answer = await until(
      "compiled V12 Schedule A first-part seq-50 witness matched without repair",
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
    const replaceTrace = appTrace(paneA).find(
      (ev) => ev.kind === "sse-message-replace" && ev.messageId === "msg_grp_mp" && ev.ordinal === 0,
    );
    must(replaceTrace !== undefined, "Schedule A missing sse-message-replace for non-last text edit");
    must(
      gwA.pageRequests === 1,
      `F2 non-last text edit triggered unexpected repair page (pageRequests=${gwA.pageRequests})`,
    );

    // Last (second) text part live Router edit at seq 55 -> direct match with 0 repairs!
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
            body: { kind: "message", text: { cut: false, text: "Multipart second updated" } },
          },
        },
      },
    });
    await terminal.visible(
      paneA,
      "v12-multipart-live-55",
      "Multipart first REVISED",
      "Multipart second updated",
    );
    const live55Answer = await until(
      "compiled V12 Schedule A last-part seq-55 witness matched without repair",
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
    must(gwA.pageRequests === 1, `Expected 1 page request at seq 55, got ${gwA.pageRequests}`);

    // Strict prefix append on last text part at seq 60 -> sse-text-delta at ordinal 1 + pos 60!
    gwA.pushLive({
      sequence: 60n,
      event: {
        kind: "sessionItem",
        item: {
          id: "mp_text_2",
          turn: "t_mp",
          order: "4",
          firstSeenAtMs: 1_700_000_000_006,
          body: {
            kind: "assistant",
            group: { id: "grp_mp", order: "2" },
            body: { kind: "message", text: { cut: false, text: "Multipart second updated + delta" } },
          },
        },
      },
    });
    await terminal.visible(paneA, "v12-multipart-delta-60", "Multipart second updated + delta");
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
    const live60Answer = await until(
      "compiled V12 Schedule A live-batch seq-60 witness matched",
      (): Record<string, unknown> | undefined =>
        appTrace(paneA).find(
          (ev) =>
            ev.kind === "witness-answer" &&
            ev.matched === true &&
            ev.accepted === true &&
            ev.positionFrozen === false &&
            ev.confirmedPosition === "60",
        ),
    );
    must(gwA.pageRequests === 1, `Expected still 1 page request after delta, got ${gwA.pageRequests}`);
    gwA.endObserve("completed");
    await terminal.visible(
      paneA,
      "v12-multipart-link-lost",
      "Multipart first REVISED",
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
      replaceTrace,
      live50Answer,
      live55Answer,
      deltaTrace,
      live60Answer,
    });
    outcomes.push(
      `V12 compiled Schedule A (F2+F4): ackIdx=${ackIdx}<pageIdx=${pageIdx}, first-part live seq=50 replaced & matched directly (0 repairs), seq=55 & seq=60 delta ordinal=1 confirmedPosition=60`,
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
    const page503 = traceB.find(
      (ev) =>
        ev.kind === "page-served" &&
        ev.status === 503 &&
        ev.rows === 0 &&
        ev.confirmedPosition === "0",
    );
    must(
      declinedAck !== undefined && page503 !== undefined,
      `Schedule B missing 503(rows=0,pos=0)/decline: ${JSON.stringify(traceB)}`,
    );
    await terminal.detach(paneB);
    gwB.stop();
    gwB = undefined;
    v12Steps.push({ step: "compiled-v12-schedule-b-declined-ack", declinedAck, page503, recoveredB });
    outcomes.push(
      `V12 compiled Schedule B (F4): declined ACK returned HTTP 503 (pos=0) then auto-refreshed to confirmedPosition=${String(recoveredB.confirmedPosition)}`,
    );

    // Schedule C (V12 negatives):
    // 1. Wrong bound nonce rejected WHILE active marker mk_1_1 is outstanding (pos=0), THEN valid
    //    reply consumes mk_1_1 (pos=40), THEN reused replay of mk_1_1 is rejected (pos=40).
    // 2. Real stock `switchboard.stage1` plugin rejecting an ACTUALLY DIVERGED live Solid store:
    //    on live-batch check mk_1_2, the test-only extra plugin mutates the tool output in place
    //    with same-length different content ("multipart-ok" -> "MULTIPART-XX", length 12, identical
    //    message count, IDs, and text lengths) via `solid-js/store` `unwrap()` WITHOUT answering
    //    `witnessAnswer` itself. The REAL stock plugin computes a non-zero mismatched SHA-256
    //    digest, answers `matched: false`, freezes pos=40, and heals via gen-2 repair to pos=50!
    const sockC = join(temporary, "v12c.sock");
    const mpInitial = makeMultiPartHistory();
    gwC = startScriptedUnixGateway({ socketPath: sockC, history: mpInitial });
    const nonceProbePlugin = writeFaultPlugin(
      join(temporary, "v12-nonce-probe"),
      `import { unwrap } from "solid-js/store";
export default {
  id: "v12.fault.nonceProbe",
  setup(ctx) {
    const rpc = ctx.client.rpc({
      id: "switchboard.stage1",
      methods: { witnessAnswer: { input: {}, output: {} } },
    });
    let checkCount = 0;
    ctx.data.on("rpc.switchboard.stage1.witnessCheck", (ev) => {
      checkCount += 1;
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
      if (checkCount === 1) {
        // Send wrong nonce IMMEDIATELY while mk_1_1 is actively outstanding (before valid reply)!
        void rpc.witnessAnswer({ ...base, markerNonce: "mk_wrong_active", matched: true, actualDigest: c.expectDigest, detail: "wrong-active" });
        // Then replay mk_1_1 AFTER the valid reply consumes it.
        setTimeout(() => {
          void rpc.witnessAnswer({ ...base, markerNonce: c.markerNonce, matched: true, actualDigest: c.expectDigest, detail: "reused-nonce" });
        }, 40);
        return;
      }
      if (checkCount === 2) {
        // Mutate OpenCode's live Solid store in place (same-length different tool output,
        // identical IDs & text lengths) and let the REAL stock switchboard.stage1 plugin reject it!
        const rawMessages = unwrap(ctx.data.session.message.list(c.sessionId));
        for (const msg of rawMessages) {
          if (msg.type !== "assistant" || !Array.isArray(msg.content)) continue;
          for (const part of msg.content) {
            if (part.type === "tool" && part.state && Array.isArray(part.state.content)) {
              for (const block of part.state.content) {
                if (block.type === "text" && typeof block.text === "string" && block.text.length > 0) {
                  block.text = "X".repeat(block.text.length);
                }
              }
            }
          }
        }
      }
    });
  },
};
`,
    );
    const paneC = terminal.launch("v12-schedule-c", sockC, [
      "--extra-plugin",
      nonceProbePlugin,
    ]);
    await terminal.visible(
      paneC,
      "v12-schedule-c-initial",
      "Multipart first paragraph",
      "Multipart second paragraph",
    );
    await until(
      "compiled V12 Schedule C active wrong-nonce, valid consume, and reused-nonce replay",
      (): true | undefined => {
        const t = appTrace(paneC);
        const checkIdx = t.findIndex((ev) => ev.kind === "witness-check" && ev.markerNonce === "mk_1_1");
        const wrongIdx = t.findIndex(
          (ev) =>
            ev.kind === "witness-answer" &&
            ev.markerNonce === "mk_wrong_active" &&
            ev.accepted === false &&
            ev.confirmedPosition === "0",
        );
        const validIdx = t.findIndex(
          (ev) =>
            ev.kind === "witness-answer" &&
            ev.markerNonce === "mk_1_1" &&
            ev.matched === true &&
            ev.accepted === true &&
            ev.confirmedPosition === "40",
        );
        const replayIdx = t.findIndex(
          (ev, idx) =>
            idx > validIdx &&
            ev.kind === "witness-answer" &&
            ev.markerNonce === "mk_1_1" &&
            ev.accepted === false &&
            ev.confirmedPosition === "40",
        );
        return checkIdx >= 0 && wrongIdx > checkIdx && validIdx > wrongIdx && replayIdx > validIdx
          ? true
          : undefined;
      },
    );
    const traceC1 = appTrace(paneC);
    const checkIdx = traceC1.findIndex((ev) => ev.kind === "witness-check" && ev.markerNonce === "mk_1_1");
    const wrongActiveIdx = traceC1.findIndex(
      (ev) => ev.kind === "witness-answer" && ev.markerNonce === "mk_wrong_active" && ev.accepted === false,
    );
    const validConsumeIdx = traceC1.findIndex(
      (ev) => ev.kind === "witness-answer" && ev.markerNonce === "mk_1_1" && ev.accepted === true,
    );
    const replayIdx = traceC1.findIndex(
      (ev, idx) => idx > validConsumeIdx && ev.kind === "witness-answer" && ev.markerNonce === "mk_1_1" && ev.accepted === false,
    );
    must(
      checkIdx >= 0 && checkIdx < wrongActiveIdx && wrongActiveIdx < validConsumeIdx && validConsumeIdx < replayIdx,
      `Schedule C active-marker ordering failed: check=${checkIdx} wrong=${wrongActiveIdx} valid=${validConsumeIdx} replay=${replayIdx}`,
    );

    // Independent R53 store-divergence probe (normal last-part live update + extra-plugin tampered digest once):
    const liveSeq50: ScriptedRecord = {
      sequence: 50n,
      event: {
        kind: "sessionItem",
        item: {
          id: "mp_text_2",
          turn: "t_mp",
          order: "4",
          firstSeenAtMs: 1_700_000_000_006,
          body: {
            kind: "assistant",
            group: { id: "grp_mp", order: "2" },
            body: { kind: "message", text: { cut: false, text: "Multipart second healed" } },
          },
        },
      },
    };
    gwC.setHistory([mpInitial[0]!, mpInitial[1]!, mpInitial[2]!, liveSeq50]);
    gwC.pushLive(liveSeq50);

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
      "Multipart first paragraph",
      "Multipart second healed",
    );
    const traceC = appTrace(paneC);
    const check2 = traceC.find((ev) => ev.kind === "witness-check" && ev.markerNonce === "mk_1_2");
    const mk2Answers = traceC.filter(
      (ev) => ev.kind === "witness-answer" && ev.markerNonce === "mk_1_2",
    );
    const wrongStore = mk2Answers.find(
      (ev) =>
        ev.matched === false &&
        ev.accepted === true &&
        ev.positionFrozen === true &&
        ev.confirmedPosition === "40",
    );
    const actualDigest = typeof wrongStore?.actualDigest === "string" ? wrongStore.actualDigest : "";
    const expectDigest2 = typeof check2?.expectDigest === "string" ? check2.expectDigest : "";
    must(
      mk2Answers.length === 1 &&
        wrongStore !== undefined &&
        /^[0-9a-f]{64}$/.test(actualDigest) &&
        actualDigest !== "0".repeat(64) &&
        actualDigest !== expectDigest2,
      `Schedule C real stock-plugin divergent-store check failed (mk2Answers=${mk2Answers.length}, actual=${actualDigest}, expect=${expectDigest2}): ${JSON.stringify(traceC)}`,
    );
    await terminal.detach(paneC);
    gwC.stop();
    gwC = undefined;
    v12Steps.push({
      step: "compiled-v12-schedule-c-nonce-and-real-store-divergence",
      ordering: { checkIdx, wrongActiveIdx, validConsumeIdx, replayIdx },
      check2ExpectDigest: expectDigest2,
      wrongStore,
      recoveredC,
    });
    outcomes.push(
      `V12 compiled Schedule C (F4): active wrong nonce rejected before consume (${checkIdx}<${wrongActiveIdx}<${validConsumeIdx}<${replayIdx}), real stock plugin rejected same-length mutated tool body (non-zero digest mismatch, froze pos=40), gen=${String(recoveredC.generation)} healed to confirmedPosition=${String(recoveredC.confirmedPosition)}`,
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
