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

function makeLiveEntryEvent(sequence: bigint, id: string, text: string): TranscriptEvent {
  return {
    cursor: { epoch: 1n, sequence },
    kind: "entry",
    entry: {
      id,
      kind: "assistant",
      created: 1_700_000_000_000 + Number(sequence),
      text,
      completed: true,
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

describe("SessionPublicationGate Round 10 edge cases (F1 page-drain, F2 gen-bump, F3 older partial)", () => {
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
});
