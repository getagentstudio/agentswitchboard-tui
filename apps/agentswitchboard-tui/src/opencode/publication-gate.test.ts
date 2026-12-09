import { describe, expect, test } from "bun:test";
import { computeOwnedProjection } from "#app/plugins/canonical-projection";
import type { PluginWitnessBeginEvent, PluginWitnessCheckEvent } from "#app/plugins/generated-plugin-contract";
import {
  SessionPublicationGate,
  type GatewayPageReader,
} from "#app/opencode/publication-gate";
import type { TranscriptEvent } from "#app/session/session-attachment";

const binding = {
  machineId: "local-gateway",
  consumerId: "tui-test",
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

function answerCheck(gate: SessionPublicationGate, check: PluginWitnessCheckEvent): boolean {
  const snap = computeOwnedProjection(gate.currentExpectedSnapshot());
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
    matched: snap.ok && snap.digest === check.expectDigest,
    actualDigest: snap.ok ? snap.digest : "",
  });
}

describe("SessionPublicationGate concurrency & retirement fences (F1, F2, F3)", () => {
  test("F1: drains queued live events in strict order after successful live-batch witness and confirms final position with 0 repairs", async (): Promise<void> => {
    const published: TranscriptEvent[] = [];
    const checks: PluginWitnessCheckEvent[] = [];
    const staleReasons: string[] = [];

    const pageReader: GatewayPageReader = {
      async readPage() {
        return {
          target: { endpoint: { serviceId: "svc", endpointId: "ep" }, sessionId: "ses_f1" },
          epoch: 1n,
          asOfSequence: 20n,
          items: [
            { sequence: 20n, event: { kind: "sessionItem", item: makeAssistantItem("a1", "grp_1", "1", "Initial row") } },
          ],
          hasMore: false,
          oldestSequence: 20n,
          newestSequence: 20n,
        };
      },
    };

    const gate = new SessionPublicationGate({
      sessionId: "ses_f1",
      sessionTitle: "F1",
      binding,
      pageReader,
      witnessTimeoutMs: 500,
      channel: {
        enabled: () => true,
        emitBegin: (begin) => {
          queueMicrotask(() => {
            gate.receiveWitnessAck({
              groupId: begin.groupId,
              sessionId: begin.sessionId,
              machineId: begin.machineId,
              consumerId: begin.consumerId,
              linkId: begin.linkId,
              attachmentId: begin.attachmentId,
              historyId: begin.historyId,
              generation: begin.generation,
              accepted: true,
            });
          });
        },
        emitCheck: (check) => {
          checks.push(check);
        },
        emitStale: (_sid, reason) => staleReasons.push(reason),
        publishLiveEvent: (_sid, event) => published.push(event),
      },
    });

    // Establish initial witnessed cut at seq 20.
    const page1 = await gate.handlePageRequest({ limit: 20, order: "desc" });
    expect(page1.status).toBe(200);
    await Bun.sleep(10);
    expect(checks.length).toBe(1);
    expect(answerCheck(gate, checks[0]!)).toBe(true);
    await Promise.resolve();
    expect(gate.getConfirmedPosition()).toBe(20n);

    // Deliver live event seq 30 and start an outstanding live-batch marker for [20, 30].
    gate.onLiveEvent(makeLiveEntryEvent(30n, "msg_live_30", "Live row 30"));
    const marker30Promise = gate.issueBatchMarker({
      rangeStart: 20n,
      rangeEnd: 30n,
      expectedSnapshot: gate.currentExpectedSnapshot(),
    });
    expect(checks.length).toBe(2);
    expect(published.map((e) => e.cursor.sequence)).toEqual([30n]);

    // While marker [20, 30] is outstanding, enqueue 2 distinct later live events (seq 40 and seq 50).
    gate.onLiveEvent(makeLiveEntryEvent(40n, "msg_live_40", "Live row 40"));
    gate.onLiveEvent(makeLiveEntryEvent(50n, "msg_live_50", "Live row 50"));
    expect(gate.getHeldLiveCount()).toBe(2);
    expect(published.map((e) => e.cursor.sequence)).toEqual([30n]);

    // Confirm marker [20, 30] -> gate MUST drain seq 40 and seq 50 in strict order and issue [30, 50]!
    expect(answerCheck(gate, checks[1]!)).toBe(true);
    expect(await marker30Promise).toBe(true);
    await Bun.sleep(10);

    expect(gate.getHeldLiveCount()).toBe(0);
    expect(published.map((e) => e.cursor.sequence)).toEqual([30n, 40n, 50n]);
    expect(checks.length).toBe(3);
    expect(checks[2]?.rangeStart).toBe("30");
    expect(checks[2]?.rangeEnd).toBe("50");

    // Confirm follow-up batch marker [30, 50] -> confirmedPosition advances to 50 with 0 repair pages!
    expect(answerCheck(gate, checks[2]!)).toBe(true);
    await Bun.sleep(10);
    expect(gate.getConfirmedPosition()).toBe(50n);
    expect(gate.isPositionFrozen()).toBe(false);
    expect(gate.getGatewayPageRequestCount()).toBe(1);
    expect(staleReasons).toEqual([]);
  });

  test("F2: concurrent refresh does not overwrite an older load's outstanding marker; both groups settle and live queue drains", async (): Promise<void> => {
    const published: TranscriptEvent[] = [];
    const checks: PluginWitnessCheckEvent[] = [];

    const pageReader: GatewayPageReader = {
      async readPage(query) {
        if (query.beforeSequence !== undefined) {
          return {
            target: { endpoint: { serviceId: "svc", endpointId: "ep" }, sessionId: "ses_f2" },
            epoch: 1n,
            asOfSequence: 30n,
            items: [
              { sequence: 10n, event: { kind: "sessionItem", item: makeAssistantItem("a0", "grp_0", "1", "Older row 10") } },
            ],
            hasMore: false,
            oldestSequence: 10n,
            newestSequence: 10n,
          };
        }
        return {
          target: { endpoint: { serviceId: "svc", endpointId: "ep" }, sessionId: "ses_f2" },
          epoch: 1n,
          asOfSequence: 30n,
          items: [
            { sequence: 30n, event: { kind: "sessionItem", item: makeAssistantItem("a1", "grp_1", "2", "Latest row 30") } },
          ],
          hasMore: true,
          oldestSequence: 30n,
          newestSequence: 30n,
        };
      },
    };

    const gate = new SessionPublicationGate({
      sessionId: "ses_f2",
      sessionTitle: "F2",
      binding,
      pageReader,
      witnessTimeoutMs: 500,
      channel: {
        enabled: () => true,
        emitBegin: (begin: PluginWitnessBeginEvent) => {
          queueMicrotask(() => {
            gate.receiveWitnessAck({
              groupId: begin.groupId,
              sessionId: begin.sessionId,
              machineId: begin.machineId,
              consumerId: begin.consumerId,
              linkId: begin.linkId,
              attachmentId: begin.attachmentId,
              historyId: begin.historyId,
              generation: begin.generation,
              accepted: true,
            });
          });
        },
        emitCheck: (check) => checks.push(check),
        emitStale: () => {},
        publishLiveEvent: (_sid, event) => published.push(event),
      },
    });

    // Step 1: Initial page F1 with published older cursor.
    const f1 = await gate.handlePageRequest({ limit: 1, order: "desc" });
    expect(f1.status).toBe(200);
    expect(f1.nextCursor).toBeDefined();
    await Bun.sleep(10);
    expect(answerCheck(gate, checks[0]!)).toBe(true);
    expect(gate.getConfirmedPosition()).toBe(30n);

    // Step 2: Start older load G2 and HOLD its witness marker unanswered!
    const g2 = await gate.handlePageRequest({ limit: 1, order: "desc", cursor: f1.nextCursor });
    expect(g2.status).toBe(200);
    await Bun.sleep(10);
    const olderCheck = checks.find((c) => c.groupId === g2.groupId);
    expect(olderCheck).toBeDefined();

    // Queue a post-cut live event while G2 is awaiting witness.
    gate.onLiveEvent(makeLiveEntryEvent(40n, "msg_live_40", "Queued behind G2+F3"));
    expect(gate.getHeldLiveCount()).toBe(1);

    // Step 3: Start a concurrent refresh F3 while G2's marker is STILL unanswered!
    const f3 = await gate.handlePageRequest({ limit: 1, order: "desc" });
    expect(f3.status).toBe(200);
    await Bun.sleep(10);
    const refreshCheck = checks.find((c) => c.groupId === f3.groupId);
    expect(refreshCheck).toBeDefined();
    expect(refreshCheck?.markerNonce).not.toBe(olderCheck?.markerNonce);

    // Both G2 and F3 markers MUST remain independently answerable (neither overwrote the other)!
    expect(
      gate.receiveWitnessAnswer({
        groupId: olderCheck!.groupId,
        markerNonce: olderCheck!.markerNonce,
        sessionId: olderCheck!.sessionId,
        machineId: olderCheck!.machineId,
        consumerId: olderCheck!.consumerId,
        linkId: olderCheck!.linkId,
        attachmentId: olderCheck!.attachmentId,
        historyId: olderCheck!.historyId,
        generation: olderCheck!.generation,
        rangeStart: olderCheck!.rangeStart,
        rangeEnd: olderCheck!.rangeEnd,
        matched: true,
        actualDigest: olderCheck!.expectDigest,
      }),
    ).toBe(true);
    // Live event stays held until F3 also settles!
    await Bun.sleep(10);
    expect(gate.getHeldLiveCount()).toBe(1);

    expect(
      gate.receiveWitnessAnswer({
        groupId: refreshCheck!.groupId,
        markerNonce: refreshCheck!.markerNonce,
        sessionId: refreshCheck!.sessionId,
        machineId: refreshCheck!.machineId,
        consumerId: refreshCheck!.consumerId,
        linkId: refreshCheck!.linkId,
        attachmentId: refreshCheck!.attachmentId,
        historyId: refreshCheck!.historyId,
        generation: refreshCheck!.generation,
        rangeStart: refreshCheck!.rangeStart,
        rangeEnd: refreshCheck!.rangeEnd,
        matched: true,
        actualDigest: refreshCheck!.expectDigest,
      }),
    ).toBe(true);
    await Bun.sleep(10);

    // Both groups settled, live barrier drained, and follow-up 30->40 witness issued and confirmed!
    expect(gate.getHeldLiveCount()).toBe(0);
    expect(published.map((e) => e.cursor.sequence)).toEqual([40n]);
    const followUp = checks.find((c) => c.rangeEnd === "40");
    expect(followUp).toBeDefined();
    expect(answerCheck(gate, followUp!)).toBe(true);
    await Promise.resolve();
    expect(gate.hasActiveUnwitnessedBody()).toBe(false);
    expect(gate.getConfirmedPosition()).toBe(40n);
  });

  test("F3: screen-stream reconnect during awaited gateway readPage fences retired load (HTTP 503, untouched projection, no marker)", async (): Promise<void> => {
    const checks: PluginWitnessCheckEvent[] = [];
    let resolveHeldRead: (() => void) | undefined;
    let callNumber = 0;

    const pageReader: GatewayPageReader = {
      async readPage() {
        callNumber += 1;
        if (callNumber === 1) {
          return {
            target: { endpoint: { serviceId: "svc", endpointId: "ep" }, sessionId: "ses_f3" },
            epoch: 1n,
            asOfSequence: 20n,
            items: [
              { sequence: 20n, event: { kind: "sessionItem", item: makeAssistantItem("a1", "grp_1", "1", "Baseline cut 20") } },
            ],
            hasMore: false,
            oldestSequence: 20n,
            newestSequence: 20n,
          };
        }
        await new Promise<void>((resolve) => {
          resolveHeldRead = resolve;
        });
        return {
          target: { endpoint: { serviceId: "svc", endpointId: "ep" }, sessionId: "ses_f3" },
          epoch: 1n,
          asOfSequence: 99n,
          items: [
            { sequence: 99n, event: { kind: "sessionItem", item: makeAssistantItem("a_stale", "grp_stale", "2", "Escaped stale body 99") } },
          ],
          hasMore: true,
          oldestSequence: 99n,
          newestSequence: 99n,
        };
      },
    };

    const gate = new SessionPublicationGate({
      sessionId: "ses_f3",
      sessionTitle: "F3",
      binding,
      pageReader,
      witnessTimeoutMs: 500,
      channel: {
        enabled: () => true,
        emitBegin: (begin) => {
          queueMicrotask(() => {
            gate.receiveWitnessAck({
              groupId: begin.groupId,
              sessionId: begin.sessionId,
              machineId: begin.machineId,
              consumerId: begin.consumerId,
              linkId: begin.linkId,
              attachmentId: begin.attachmentId,
              historyId: begin.historyId,
              generation: begin.generation,
              accepted: true,
            });
          });
        },
        emitCheck: (check) => checks.push(check),
        emitStale: () => {},
        publishLiveEvent: () => {},
      },
    });

    // Establish baseline cut 20.
    const baseline = await gate.handlePageRequest({ limit: 20, order: "desc" });
    expect(baseline.status).toBe(200);
    await Bun.sleep(10);
    expect(answerCheck(gate, checks[0]!)).toBe(true);
    await Promise.resolve();
    const baselineSnapshotMessages = [...gate.currentExpectedSnapshot().messages];
    expect(baselineSnapshotMessages.length).toBe(1);

    // Start second first-page load whose gateway readPage blocks after ACK.
    const inFlightPage = gate.handlePageRequest({ limit: 20, order: "desc" });
    await Bun.sleep(15);
    expect(resolveHeldRead).toBeDefined();

    // Screen-stream reconnect retires the in-flight load and advances generation 1 -> 2.
    gate.onScreenStreamReconnect();
    expect(gate.getGeneration()).toBe(2);

    // Now release the held gateway readPage from generation 1!
    resolveHeldRead?.();
    const retiredAnswer = await inFlightPage;
    await Bun.sleep(15);

    expect(retiredAnswer.status).toBe(503);
    expect(retiredAnswer.data).toBeUndefined();
    expect(retiredAnswer.nextCursor).toBeUndefined();
    expect(gate.currentExpectedSnapshot().messages).toEqual(baselineSnapshotMessages);
    expect(checks.length).toBe(1);
    expect(gate.hasActiveUnwitnessedBody()).toBe(false);
  });
});
