import { ManualClockScheduler } from "../../tests/support/manual-clock-scheduler.ts";
import { describe, expect, test } from "bun:test";
import type { PluginWitnessCheckEvent } from "#app/plugins/generated-plugin-contract";
import { SessionPublicationGate } from "#app/opencode/publication-gate";
import { fakeGatewayPages, fakeTarget, type FakePageCall } from "#app/opencode/fake-gateway-pages";
import type { GatewayPageReply } from "#gateway/transport/gateway-client";

const binding = {
  machineId: "local-gateway",
  consumerId: "tui-retry-test",
  linkId: "unix-1",
  attachmentId: "att-1",
  historyId: "epoch-1",
};

const records = [1, 2, 3, 4].map((n) => ({
  sequence: BigInt(n * 10),
  event: {
    kind: "sessionItem" as const,
    item: {
      id: `a_${n}`,
      turn: "t1",
      order: String(n),
      firstSeenAtMs: 1_700_000_000_000 + n,
      body: {
        kind: "assistant" as const,
        group: { id: `grp_${n}`, order: String(n) },
        body: { kind: "message" as const, text: { cut: false as const, text: `Row ${n}` } },
      },
    },
  },
}));

/** A gate over `records` whose witness plugin acknowledges and confirms every load. */
async function witnessedGate(options: {
  readonly beforeReply?: (call: FakePageCall, signal?: AbortSignal) => Promise<void> | void;
  readonly reply?: (call: FakePageCall) => GatewayPageReply | undefined;
}): Promise<{ readonly gate: SessionPublicationGate; readonly calls: FakePageCall[]; readonly firstCursor?: string }> {
  let firstCheck: (check: PluginWitnessCheckEvent) => void = () => {};
  const checked = new Promise<PluginWitnessCheckEvent>((resolve) => {
    firstCheck = resolve;
  });
  const pages = fakeGatewayPages(records, options);
  const gate = new SessionPublicationGate({ scheduler: new ManualClockScheduler(),
    now: () => 0,
    sessionId: "ses_retry",
    sessionTitle: "Retry",
    binding,
    witnessTimeoutMs: 500,
    pageReader: pages.reader,
    channel: {
      enabled: () => true,
      emitBegin: (b) => {
        queueMicrotask(() => gate.receiveWitnessAck({ ...b, accepted: true }));
      },
      emitCheck: (c) => firstCheck(c),
      emitStale: () => {},
      publishLiveEvent: () => {},
    },
  });
  const first = await gate.handlePageRequest({ limit: 2, order: "desc" });
  // The first page's witness check, answered as the plugin would.
  const check = await checked;
  gate.receiveWitnessAnswer({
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
  return { gate, calls: pages.calls, ...(first.nextCursor !== undefined ? { firstCursor: first.nextCursor } : {}) };
}

const olderReads = (calls: readonly FakePageCall[]): number =>
  calls.filter((call) => call.selector.kind === "olderThan").length;

describe("SessionPublicationGate: an older load that serves nothing (V7.8, V7.10)", () => {
  test("a reader-cancelled older load serves nothing and the same cursor loads the page on retry", async (): Promise<void> => {
    let holdOlder = true;
    let readHeld: () => void = () => {};
    const held = new Promise<void>((resolve) => {
      readHeld = resolve;
    });
    const { gate, calls, firstCursor } = await witnessedGate({
      beforeReply: (call, signal) => {
        if (call.selector.kind !== "olderThan" || !holdOlder) return;
        // Held at the source until the reader goes away.
        readHeld();
        return new Promise<void>((_resolve, reject) => {
          signal?.addEventListener("abort", () => reject(new Error("page read cancelled by the reader")), { once: true });
        });
      },
    });
    const reader = new AbortController();
    const cancelled = gate
      .handlePageRequest({ limit: 2, order: "desc", cursor: firstCursor, signal: reader.signal })
      .then((answer) => answer.status, (): string => "rejected");
    await held;
    reader.abort();
    expect(await cancelled).not.toBe(200);
    expect(gate.getLoadedMessage("msg_grp_2")).toBeUndefined();

    holdOlder = false;
    const retry = await gate.handlePageRequest({ limit: 2, order: "desc", cursor: firstCursor });

    expect(retry.status).toBe(200);
    expect(retry.data?.map((row) => row.id)).toEqual(["msg_grp_2", "msg_grp_1"]);
    expect(olderReads(calls)).toBe(2);
  });

  test("an older range that must start again leaves its cursor spent and freezes the position for a fresh cut", async (): Promise<void> => {
    const { gate, calls, firstCursor } = await witnessedGate({
      reply: (call) =>
        call.selector.kind === "olderThan" ? { kind: "startAgain", target: fakeTarget, reason: "rangeDirty" } : undefined,
    });

    const refused = await gate.handlePageRequest({ limit: 2, order: "desc", cursor: firstCursor });
    const retry = await gate.handlePageRequest({ limit: 2, order: "desc", cursor: firstCursor });

    expect(refused.status).toBe(503);
    expect(gate.isPositionFrozen()).toBe(true);
    expect(retry.status).toBe(409);
    expect(olderReads(calls)).toBe(1);
  });
});
