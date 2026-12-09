import { describe, expect, test } from "bun:test";
import type { PluginWitnessCheckEvent } from "#app/plugins/generated-plugin-contract";
import { SessionPublicationGate } from "#app/opencode/publication-gate";
import type { TranscriptEvent } from "#app/session/session-attachment";

const binding = {
  machineId: "local-gateway",
  consumerId: "tui-edge-test",
  linkId: "unix-1",
  attachmentId: "att-1",
  historyId: "epoch-1",
};

function makeAssistantItem(id: string, groupId: string, order: string, text: string) {
  return {
    id,
    turn: "t1",
    order,
    firstSeenAtMs: 1_700_000_000_000 + Number(order),
    body: {
      kind: "assistant" as const,
      group: { id: groupId, order },
      body: { kind: "message" as const, text: { cut: false as const, text } },
    },
  };
}

function makeLiveEntryEvent(
  sequence: bigint,
  id: string,
  text: string,
  isUpdate?: boolean,
): TranscriptEvent {
  return {
    cursor: { epoch: 1n, sequence },
    kind: "entry",
    entry: {
      id,
      kind: "assistant",
      created: 1_700_000_000_000 + Number(sequence),
      text,
      completed: true,
      ...(isUpdate ? { isUpdate: true } : {}),
    },
  };
}

function replyMatching(gate: SessionPublicationGate, check: PluginWitnessCheckEvent): boolean {
  return gate.receiveWitnessAnswer({
    ...(check.groupId !== undefined ? { groupId: check.groupId } : {}),
    markerNonce: check.markerNonce,
    sessionId: check.sessionId,
    machineId: check.machineId,
    consumerId: check.consumerId,
    linkId: check.linkId,
    attachmentId: check.attachmentId,
    historyId: check.historyId,
    generation: check.generation,
    rangeStart: check.rangeStart,
    rangeEnd: check.rangeEnd,
    matched: true,
    actualDigest: check.expectDigest,
  });
}

describe("SessionPublicationGate edge cases (F1 page-drain, F2 gen-bump, F3 older partial, F8 reverse-order cutoff)", () => {
  test("F1 (page drain): concurrent refresh settling after live-30 drains queued seq 40 and issues 30->40 follow-up witness", async (): Promise<void> => {
    const published: TranscriptEvent[] = [];
    const checks: PluginWitnessCheckEvent[] = [];
    let pageCut = 20n;
    const gate = new SessionPublicationGate({
      sessionId: "ses_f1p",
      sessionTitle: "F1P",
      binding,
      witnessTimeoutMs: 500,
      pageReader: {
        async readPage() {
          return {
            target: { endpoint: { serviceId: "svc", endpointId: "ep" }, sessionId: "ses_f1p" },
            epoch: 1n,
            asOfSequence: pageCut,
            items: [
              { sequence: 20n, event: { kind: "sessionItem", item: makeAssistantItem("a1", "grp_1", "1", "Row 20") } },
              ...(pageCut >= 30n
                ? [{ sequence: 30n, event: { kind: "sessionItem" as const, item: makeAssistantItem("a2", "grp_2", "2", "Row 30") } }]
                : []),
            ],
            hasMore: false,
            oldestSequence: 20n,
            newestSequence: pageCut,
          };
        },
      },
      channel: {
        enabled: () => true,
        emitBegin: (b) => {
          queueMicrotask(() => gate.receiveWitnessAck({ ...b, accepted: true }));
        },
        emitCheck: (c) => checks.push(c),
        emitStale: () => {},
        publishLiveEvent: (_sid, ev) => published.push(ev),
      },
    });
    expect((await gate.handlePageRequest({ limit: 20, order: "desc" })).status).toBe(200);
    await Bun.sleep(10);
    expect(replyMatching(gate, checks[0]!)).toBe(true);
    await Promise.resolve();

    // Live 30 starts outstanding marker [20, 30]; meanwhile refresh at cut 30 also starts and awaits witness.
    gate.onLiveEvent(makeLiveEntryEvent(30n, "msg_grp_2", "Row 30"));
    const live30 = gate.issueBatchMarker({
      rangeStart: 20n,
      rangeEnd: 30n,
      expectedSnapshot: gate.currentExpectedSnapshot(),
    });
    pageCut = 30n;
    const refresh = await gate.handlePageRequest({ limit: 20, order: "desc" });
    expect(refresh.status).toBe(200);
    await Bun.sleep(10);
    gate.onLiveEvent(makeLiveEntryEvent(40n, "msg_live_40", "Queued 40 behind refresh"));
    expect(gate.getHeldLiveCount()).toBe(1);

    // Live 30 settles while refresh witness is still open -> seq 40 stays held.
    expect(replyMatching(gate, checks[1]!)).toBe(true);
    expect(await live30).toBe(true);
    expect(gate.getHeldLiveCount()).toBe(1);

    // Confirm refresh F2 -> page completion drains seq 40 AND issues follow-up 30->40 witness!
    expect(replyMatching(gate, checks[2]!)).toBe(true);
    await Bun.sleep(10);
    expect(gate.getHeldLiveCount()).toBe(0);
    expect(published.map((e) => e.cursor.sequence)).toEqual([30n, 40n]);
    expect(checks.length).toBe(4);
    expect(checks[3]?.rangeStart).toBe("30");
    expect(checks[3]?.rangeEnd).toBe("40");
    expect(replyMatching(gate, checks[3]!)).toBe(true);
    await Promise.resolve();
    expect(gate.getConfirmedPosition()).toBe(40n);
  });

  test("F2 (mismatch generation bump): older-load mismatch bumps gen to 2 and refuses late valid gen-1 refresh reply", async (): Promise<void> => {
    const published: TranscriptEvent[] = [];
    const checks: PluginWitnessCheckEvent[] = [];
    let latestCut = 30n;
    const gate = new SessionPublicationGate({
      sessionId: "ses_f2m",
      sessionTitle: "F2M",
      binding,
      witnessTimeoutMs: 500,
      pageReader: {
        async readPage(q) {
          if (q.beforeSequence !== undefined) {
            return {
              target: { endpoint: { serviceId: "svc", endpointId: "ep" }, sessionId: "ses_f2m" },
              epoch: 1n,
              asOfSequence: 30n,
              items: [{ sequence: 10n, event: { kind: "sessionItem", item: makeAssistantItem("a0", "grp_0", "1", "Older 10") } }],
              hasMore: false,
              oldestSequence: 10n,
              newestSequence: 10n,
            };
          }
          return {
            target: { endpoint: { serviceId: "svc", endpointId: "ep" }, sessionId: "ses_f2m" },
            epoch: 1n,
            asOfSequence: latestCut,
            items: [
              { sequence: 20n, event: { kind: "sessionItem", item: makeAssistantItem("a_prev", "grp_prev", "1", "Prev 20") } },
              { sequence: latestCut, event: { kind: "sessionItem", item: makeAssistantItem("a1", "grp_1", "2", `Latest ${latestCut}`) } },
            ],
            hasMore: true,
            oldestSequence: 20n,
            newestSequence: latestCut,
          };
        },
      },
      channel: {
        enabled: () => true,
        emitBegin: (b) => {
          queueMicrotask(() => gate.receiveWitnessAck({ ...b, accepted: true }));
        },
        emitCheck: (c) => checks.push(c),
        emitStale: () => {},
        publishLiveEvent: (_sid, ev) => published.push(ev),
      },
    });
    const f1 = await gate.handlePageRequest({ limit: 1, order: "desc" });
    await Bun.sleep(10);
    expect(replyMatching(gate, checks[0]!)).toBe(true);
    await Promise.resolve();

    const g2 = await gate.handlePageRequest({ limit: 1, order: "desc", cursor: f1.nextCursor });
    await Bun.sleep(10);
    const olderCheck = checks.find((c) => c.groupId === g2.groupId)!;
    latestCut = 40n;
    const f3 = await gate.handlePageRequest({ limit: 1, order: "desc" });
    await Bun.sleep(10);
    const refreshCheck = checks.find((c) => c.groupId === f3.groupId)!;
    gate.onLiveEvent(makeLiveEntryEvent(50n, "msg_live_50", "Held 50"));

    // Older marker mismatches -> freezes at 30, bumps gen to 2, clears gen-1 refresh marker!
    expect(
      gate.receiveWitnessAnswer({
        groupId: olderCheck.groupId,
        markerNonce: olderCheck.markerNonce,
        sessionId: olderCheck.sessionId,
        machineId: olderCheck.machineId,
        consumerId: olderCheck.consumerId,
        linkId: olderCheck.linkId,
        attachmentId: olderCheck.attachmentId,
        historyId: olderCheck.historyId,
        generation: olderCheck.generation,
        rangeStart: olderCheck.rangeStart,
        rangeEnd: olderCheck.rangeEnd,
        matched: false,
        actualDigest: "0".repeat(64),
      }),
    ).toBe(true);
    expect(gate.getGeneration()).toBe(2);
    expect(gate.isPositionFrozen()).toBe(true);
    expect(gate.getConfirmedPosition()).toBe(30n);

    // Late valid gen-1 refresh reply MUST be REFUSED; pos stays frozen at 30; seq 50 stays held!
    expect(replyMatching(gate, refreshCheck)).toBe(false);
    await Bun.sleep(10);
    expect(gate.getConfirmedPosition()).toBe(30n);
    expect(gate.isPositionFrozen()).toBe(true);
    expect(gate.getHeldLiveCount()).toBe(1);
    expect(published).toEqual([]);
  });

  test("F3 (older partial read): screen reconnect retires older load with HTTP 503 and ZERO extra readPage calls", async (): Promise<void> => {
    const checks: PluginWitnessCheckEvent[] = [];
    let resolveOlderPartial: (() => void) | undefined;
    let olderReadCalls = 0;
    const gate = new SessionPublicationGate({
      sessionId: "ses_f3o",
      sessionTitle: "F3O",
      binding,
      witnessTimeoutMs: 500,
      pageReader: {
        async readPage(q) {
          if (q.beforeSequence === undefined) {
            return {
              target: { endpoint: { serviceId: "svc", endpointId: "ep" }, sessionId: "ses_f3o" },
              epoch: 1n,
              asOfSequence: 30n,
              items: [
                { sequence: 25n, event: { kind: "sessionItem", item: makeAssistantItem("a25", "grp_25", "2", "Boundary 25") } },
                { sequence: 30n, event: { kind: "sessionItem", item: makeAssistantItem("a3", "grp_3", "3", "Latest 30") } },
              ],
              hasMore: true,
              oldestSequence: 25n,
              newestSequence: 30n,
            };
          }
          olderReadCalls += 1;
          await new Promise<void>((r) => {
            resolveOlderPartial = r;
          });
          // Partial older page (hasMore=true, 1 item < limit=2) that would normally loop for another readPage!
          return {
            target: { endpoint: { serviceId: "svc", endpointId: "ep" }, sessionId: "ses_f3o" },
            epoch: 1n,
            asOfSequence: 30n,
            items: [{ sequence: 20n, event: { kind: "sessionItem", item: makeAssistantItem("a2", "grp_2", "2", "Partial older 20") } }],
            hasMore: true,
            oldestSequence: 20n,
            newestSequence: 20n,
          };
        },
      },
      channel: {
        enabled: () => true,
        emitBegin: (b) => {
          queueMicrotask(() => gate.receiveWitnessAck({ ...b, accepted: true }));
        },
        emitCheck: (c) => checks.push(c),
        emitStale: () => {},
        publishLiveEvent: () => {},
      },
    });
    const f1 = await gate.handlePageRequest({ limit: 1, order: "desc" });
    await Bun.sleep(10);
    expect(replyMatching(gate, checks[0]!)).toBe(true);
    await Promise.resolve();

    const olderPromise = gate.handlePageRequest({ limit: 2, order: "desc", cursor: f1.nextCursor });
    await Bun.sleep(15);
    expect(olderReadCalls).toBe(1);
    gate.onScreenStreamReconnect();
    resolveOlderPartial?.();
    const retired = await olderPromise;
    await Bun.sleep(15);

    expect(retired.status).toBe(503);
    expect(olderReadCalls).toBe(1);
    expect(checks.length).toBe(1);
  });

  test("F8 (reverse-order page witnesses): refresh F3 settles before older G2 -> seq 35 is dropped and projection retains Final at 38", async (): Promise<void> => {
    const published: TranscriptEvent[] = [];
    const checks: PluginWitnessCheckEvent[] = [];
    let latestCut = 30n;
    let latestText = "Initial at 30";
    const gate = new SessionPublicationGate({
      sessionId: "ses_f8a",
      sessionTitle: "F8A",
      binding,
      witnessTimeoutMs: 500,
      pageReader: {
        async readPage(q) {
          if (q.beforeSequence !== undefined) {
            return {
              target: { endpoint: { serviceId: "svc", endpointId: "ep" }, sessionId: "ses_f8a" },
              epoch: 1n,
              asOfSequence: 30n,
              items: [{ sequence: 10n, event: { kind: "sessionItem", item: makeAssistantItem("a0", "grp_0", "1", "Older 10") } }],
              hasMore: false,
              oldestSequence: 10n,
              newestSequence: 10n,
            };
          }
          return {
            target: { endpoint: { serviceId: "svc", endpointId: "ep" }, sessionId: "ses_f8a" },
            epoch: 1n,
            asOfSequence: latestCut,
            items: [
              { sequence: 20n, event: { kind: "sessionItem", item: makeAssistantItem("a_prev", "grp_prev", "1", "Prev 20") } },
              { sequence: latestCut, event: { kind: "sessionItem", item: makeAssistantItem("a1", "grp_1", "2", latestText) } },
            ],
            hasMore: true,
            oldestSequence: 20n,
            newestSequence: latestCut,
          };
        },
      },
      channel: {
        enabled: () => true,
        emitBegin: (b) => {
          queueMicrotask(() => gate.receiveWitnessAck({ ...b, accepted: true }));
        },
        emitCheck: (c) => checks.push(c),
        emitStale: () => {},
        publishLiveEvent: (_sid, ev) => published.push(ev),
      },
    });

    const f1 = await gate.handlePageRequest({ limit: 1, order: "desc" });
    await Bun.sleep(10);
    expect(replyMatching(gate, checks[0]!)).toBe(true);
    await Promise.resolve();
    expect(gate.getConfirmedPosition()).toBe(30n);

    // Older load G2 issues 30->30; queued live update at seq 35 mutates assistant row to "Intermediate at 35".
    const g2 = await gate.handlePageRequest({ limit: 1, order: "desc", cursor: f1.nextCursor });
    await Bun.sleep(10);
    const olderCheck = checks.find((c) => c.groupId === g2.groupId)!;
    expect(olderCheck.rangeStart).toBe("30");
    expect(olderCheck.rangeEnd).toBe("30");

    gate.onLiveEvent(makeLiveEntryEvent(35n, "msg_grp_1", "Intermediate at 35", true));
    expect(gate.getHeldLiveCount()).toBe(1);

    // Refresh F3 issues 30->40 with newer value "Final at 38".
    latestCut = 40n;
    latestText = "Final at 38";
    const f3 = await gate.handlePageRequest({ limit: 1, order: "desc" });
    await Bun.sleep(10);
    const refreshCheck = checks.find((c) => c.groupId === f3.groupId)!;
    expect(refreshCheck.rangeStart).toBe("30");
    expect(refreshCheck.rangeEnd).toBe("40");

    // Reply to F3 FIRST, then G2 SECOND (reverse order).
    expect(replyMatching(gate, refreshCheck)).toBe(true);
    await Bun.sleep(10);
    expect(gate.getConfirmedPosition()).toBe(40n);
    expect(published).toEqual([]);

    expect(replyMatching(gate, olderCheck)).toBe(true);
    await Bun.sleep(10);
    expect(gate.getConfirmedPosition()).toBe(40n);
    expect(gate.getHeldLiveCount()).toBe(0);
    expect(published).toEqual([]);
    expect(checks.length).toBe(3);

    const row = gate.getLoadedMessage("msg_grp_1");
    expect(row?.type).toBe("assistant");
    if (row?.type === "assistant") {
      expect(row.content).toEqual([{ type: "text", text: "Final at 38" }]);
    }
  });

  test("F8 (reverse-order + post-cut live event): drops covered seq 35 while delivering and re-witnessing seq 45 (40->45)", async (): Promise<void> => {
    const published: TranscriptEvent[] = [];
    const checks: PluginWitnessCheckEvent[] = [];
    let latestCut = 30n;
    let latestText = "Initial at 30";
    const gate = new SessionPublicationGate({
      sessionId: "ses_f8b",
      sessionTitle: "F8B",
      binding,
      witnessTimeoutMs: 500,
      pageReader: {
        async readPage(q) {
          if (q.beforeSequence !== undefined) {
            return {
              target: { endpoint: { serviceId: "svc", endpointId: "ep" }, sessionId: "ses_f8b" },
              epoch: 1n,
              asOfSequence: 30n,
              items: [{ sequence: 10n, event: { kind: "sessionItem", item: makeAssistantItem("a0", "grp_0", "1", "Older 10") } }],
              hasMore: false,
              oldestSequence: 10n,
              newestSequence: 10n,
            };
          }
          return {
            target: { endpoint: { serviceId: "svc", endpointId: "ep" }, sessionId: "ses_f8b" },
            epoch: 1n,
            asOfSequence: latestCut,
            items: [
              { sequence: 20n, event: { kind: "sessionItem", item: makeAssistantItem("a_prev", "grp_prev", "1", "Prev 20") } },
              { sequence: latestCut, event: { kind: "sessionItem", item: makeAssistantItem("a1", "grp_1", "2", latestText) } },
            ],
            hasMore: true,
            oldestSequence: 20n,
            newestSequence: latestCut,
          };
        },
      },
      channel: {
        enabled: () => true,
        emitBegin: (b) => {
          queueMicrotask(() => gate.receiveWitnessAck({ ...b, accepted: true }));
        },
        emitCheck: (c) => checks.push(c),
        emitStale: () => {},
        publishLiveEvent: (_sid, ev) => published.push(ev),
      },
    });

    const f1 = await gate.handlePageRequest({ limit: 1, order: "desc" });
    await Bun.sleep(10);
    expect(replyMatching(gate, checks[0]!)).toBe(true);
    await Promise.resolve();

    const g2 = await gate.handlePageRequest({ limit: 1, order: "desc", cursor: f1.nextCursor });
    await Bun.sleep(10);
    const olderCheck = checks.find((c) => c.groupId === g2.groupId)!;

    gate.onLiveEvent(makeLiveEntryEvent(35n, "msg_grp_1", "Intermediate at 35", true));

    latestCut = 40n;
    latestText = "Final at 38";
    const f3 = await gate.handlePageRequest({ limit: 1, order: "desc" });
    await Bun.sleep(10);
    const refreshCheck = checks.find((c) => c.groupId === f3.groupId)!;

    // Additional live event at seq 45 arrives after cut 40 while witnesses are open.
    gate.onLiveEvent(makeLiveEntryEvent(45n, "msg_live_45", "Post-cut live 45"));
    expect(gate.getHeldLiveCount()).toBe(2);

    // Reply to F3 FIRST, then G2 SECOND (reverse order).
    expect(replyMatching(gate, refreshCheck)).toBe(true);
    await Bun.sleep(10);
    expect(gate.getConfirmedPosition()).toBe(40n);

    expect(replyMatching(gate, olderCheck)).toBe(true);
    await Bun.sleep(10);
    expect(gate.getHeldLiveCount()).toBe(0);
    // Seq 35 MUST be dropped; seq 45 MUST be delivered and re-witnessed (40->45).
    expect(published.map((e) => e.cursor.sequence)).toEqual([45n]);
    expect(checks.length).toBe(4);
    expect(checks[3]?.rangeStart).toBe("40");
    expect(checks[3]?.rangeEnd).toBe("45");

    expect(replyMatching(gate, checks[3]!)).toBe(true);
    await Promise.resolve();
    expect(gate.getConfirmedPosition()).toBe(45n);

    const row = gate.getLoadedMessage("msg_grp_1");
    expect(row?.type).toBe("assistant");
    if (row?.type === "assistant") {
      expect(row.content).toEqual([{ type: "text", text: "Final at 38" }]);
    }
    const postRow = gate.getLoadedMessage("msg_live_45");
    expect(postRow?.type).toBe("assistant");
    if (postRow?.type === "assistant") {
      expect(postRow.content).toEqual([{ type: "text", text: "Post-cut live 45" }]);
    }
  });

  test("Opus F1 (older-page read rejection): retires older group on published & continuation drops so live events drain", async (): Promise<void> => {
    const published: TranscriptEvent[] = [];
    const checks: PluginWitnessCheckEvent[] = [];
    let rejectOlder: string | undefined;
    const allItems = [1, 2, 3, 4, 5, 6].map((n) => ({
      sequence: BigInt(n * 10),
      event: {
        kind: "sessionItem" as const,
        item:
          n === 3
            ? {
                id: "u_3",
                turn: "t1",
                order: "3",
                firstSeenAtMs: 1_700_000_000_003,
                body: { kind: "user" as const, body: { kind: "message" as const, sender: "", text: { cut: false as const, text: "User 3" } } },
              }
            : makeAssistantItem(`a_${n}`, `grp_${n}`, String(n), `Row ${n}`),
      },
    }));
    const gate = new SessionPublicationGate({
      sessionId: "ses_opus_f1",
      sessionTitle: "OpusF1",
      binding,
      witnessTimeoutMs: 500,
      fallbackPauseMs: 0,
      pageReader: {
        async readPage(q) {
          if (q.beforeSequence !== undefined && rejectOlder !== undefined) throw new Error(rejectOlder);
          const eligible = allItems.filter((r) => q.beforeSequence === undefined || r.sequence < q.beforeSequence);
          const items = eligible.slice(-q.limit);
          const first = items[0];
          const last = items.at(-1);
          return {
            target: { endpoint: { serviceId: "svc", endpointId: "ep" }, sessionId: "ses_opus_f1" },
            epoch: 1n,
            asOfSequence: 60n,
            items,
            hasMore: eligible.length > items.length,
            ...(first ? { oldestSequence: first.sequence } : {}),
            ...(last ? { newestSequence: last.sequence } : {}),
          };
        },
      },
      channel: {
        enabled: () => true,
        emitBegin: (b) => {
          queueMicrotask(() => gate.receiveWitnessAck({ ...b, accepted: true }));
        },
        emitCheck: (c) => checks.push(c),
        emitStale: () => {},
        publishLiveEvent: (_sid, ev) => published.push(ev),
      },
    });
    const confirmLatest = async (): Promise<void> => {
      await Bun.sleep(10);
      const latest = checks.at(-1);
      expect(latest).toBeDefined();
      if (latest) expect(replyMatching(gate, latest)).toBe(true);
      await Bun.sleep(10);
    };

    // 1. Initial first page confirmed at seq 60.
    const f1 = await gate.handlePageRequest({ limit: 2, order: "desc" });
    expect(f1.status).toBe(200);
    expect(f1.nextCursor).toBeDefined();
    await confirmLatest();
    expect(gate.getConfirmedPosition()).toBe(60n);
    expect(gate.hasActiveUnwitnessedBody()).toBe(false);

    // 2. Published-cursor older-page read rejects (Opus probe): group retires immediately.
    rejectOlder = "Unable to attach through the local Gateway socket: simulated link drop";
    await expect(gate.handlePageRequest({ limit: 2, order: "desc", cursor: f1.nextCursor })).rejects.toThrow("simulated link drop");
    rejectOlder = undefined;
    expect(gate.hasActiveUnwitnessedBody()).toBe(false);

    // 3. Push live seq 70 + witnessed refresh -> live seq 70 delivered (held=0, activeBody=false).
    gate.onLiveEvent(makeLiveEntryEvent(70n, "msg_live_70", "Live 70 after older drop"));
    const refresh = await gate.handlePageRequest({ limit: 2, order: "desc" });
    expect(refresh.status).toBe(200);
    expect(refresh.nextCursor).toBeDefined();
    await confirmLatest();
    expect(gate.hasActiveUnwitnessedBody()).toBe(false);
    expect(gate.getHeldLiveCount()).toBe(0);
    expect(published.map((e) => e.cursor.sequence)).toContain(70n);

    // 4. Continuation-cursor older-page read (type="assistant" filters out u_3 -> 1 < limit=2 -> stays streaming):
    // live seq 80 queues while streaming; step 2 rejects -> group retires and drains seq 80!
    const gStep1 = await gate.handlePageRequest({ limit: 2, order: "desc", cursor: refresh.nextCursor, type: "assistant" });
    expect(gStep1.status).toBe(200);
    expect(gStep1.nextCursor).toBeDefined();
    expect(gate.hasActiveUnwitnessedBody()).toBe(true);
    gate.onLiveEvent(makeLiveEntryEvent(80n, "msg_live_80", "Live 80 held during continuation"));
    expect(gate.getHeldLiveCount()).toBe(1);

    rejectOlder = "Unable to attach through the local Gateway socket: simulated continuation abort";
    await expect(gate.handlePageRequest({ limit: 2, order: "desc", cursor: gStep1.nextCursor, type: "assistant" })).rejects.toThrow("simulated continuation abort");
    rejectOlder = undefined;
    await confirmLatest();
    expect(gate.hasActiveUnwitnessedBody()).toBe(false);
    expect(gate.getHeldLiveCount()).toBe(0);
    expect(gate.getConfirmedPosition()).toBe(80n);
    expect(published.map((e) => e.cursor.sequence)).toContain(80n);
  });
});
