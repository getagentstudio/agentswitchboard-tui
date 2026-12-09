import { describe, expect, test } from "bun:test";
import { OpenCode } from "#opencode-client";
import type { GatewayRecord } from "#gateway/transport/gateway-frames";
import { fakeGatewayPages, fakeTarget, type FakePageCall } from "#app/opencode/fake-gateway-pages";
import { fixtureDirectory, fixtureSession, fixtureSessionId } from "#app/session/fixture-display";
import {
  installLaunchTransport,
  syntheticOrigin,
  type CompositionTrace,
} from "#app/launch/launch-transport";
import {
  createOpenCodeShimWithController,
} from "#app/opencode/open-code-shim";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import {
  SessionPublicationGate,
  type GatewayPageReader,
} from "#app/opencode/publication-gate";
import { computeOwnedProjection } from "#app/plugins/canonical-projection";
import {
  SWITCHBOARD_PLUGIN_RPC_ID,
  type PluginWitnessBeginEvent,
  type PluginWitnessCheckEvent,
} from "#app/plugins/generated-plugin-contract";

function makeRecords(count: number): GatewayRecord[] {
  return Array.from({ length: count }, (_, idx) => ({
    sequence: BigInt((idx + 1) * 3), // sparse positions!
    event: {
      kind: "itemStarted" as const,
      item: {
        itemId: `msg_r${idx + 1}`,
        kind: { kind: "userMessage" as const },
        text: `Message ${idx + 1}`,
      },
    },
  }));
}

function makeGatewayPageReader(records: readonly GatewayRecord[]): {
  readonly reader: GatewayPageReader;
  readonly calls: FakePageCall[];
} {
  return fakeGatewayPages(records);
}

const defaultBinding = {
  machineId: "01890f2e-7b4c-7cc0-98c4-000000000001",
  consumerId: "tui-test",
  linkId: "link-1",
  attachmentId: "att-1",
  historyId: "hist-1",
};

describe("OpenCode shim + SessionPublicationGate (R20-R24, R28, R52, R53)", () => {
  test("R20/R28: pages through gateway (zero shim history store), allowlists plugin RPCs, refuses M3 writes, filters titles", async (): Promise<void> => {
    const trace: CompositionTrace = (): void => {};
    const records = makeRecords(4);
    const { reader, calls } = makeGatewayPageReader(records);
    const events = new OpenCodeStream(trace, { directory: fixtureDirectory });
    const gate = new SessionPublicationGate({
      sessionId: fixtureSessionId,
      sessionTitle: fixtureSession.title,
      binding: defaultBinding,
      pageReader: reader,
      channel: {
        enabled: () => false,
        emitBegin: () => {},
        emitCheck: () => {},
        emitStale: () => {},
        publishLiveEvent: (sid, ev) => events.publish(sid, ev),
      },
      fallbackPauseMs: 0,
    });
    const shim = createOpenCodeShimWithController({
      events,
      publicationGate: gate,
      attached: fixtureSession,
      temporaryDirectory: "/fixture",
      pluginDirectory: "/tmp/stage1-plugin",
      trace,
    });
    const transport = installLaunchTransport(shim.fetch, trace);
    const api = OpenCode.make({ baseUrl: syntheticOrigin, fetch: globalThis.fetch });

    try {
      // R25: /api/plugin advertises our local plugin directory.
      const pluginRes = await fetch(`${syntheticOrigin}/api/plugin`);
      expect(pluginRes.status).toBe(200);
      const pluginBody = (await pluginRes.json()) as {
        readonly data: readonly { readonly id: string; readonly source: { readonly path: string } }[];
      };
      expect(pluginBody.data[0]?.id).toBe(SWITCHBOARD_PLUGIN_RPC_ID);
      expect(pluginBody.data[0]?.source.path).toBe("/tmp/stage1-plugin");

      // R20: Every page request reaches the gateway page reader (never answered from memory).
      expect(calls).toHaveLength(0);
      const page1 = await api.message.list({ sessionID: fixtureSessionId, order: "desc", limit: 2 });
      expect(calls.length).toBeGreaterThanOrEqual(1);
      expect(page1.data.map((m) => m.id)).toEqual(["msg_r4", "msg_r3"]);
      const nextCursor = page1.cursor.next ?? undefined;
      expect(nextCursor).toBeDefined();
      if (!nextCursor) throw new Error("expected page1.cursor.next");

      const callsAfterFirst = calls.length;
      const page2 = await api.message.list({
        sessionID: fixtureSessionId,
        order: "desc",
        limit: 2,
        cursor: nextCursor,
      });
      expect(calls.length).toBeGreaterThan(callsAfterFirst);
      expect(page2.data.map((m) => m.id)).toEqual(["msg_r2", "msg_r1"]);
      expect(page2.cursor.next).toBeUndefined();

      // Reusing a consumed/stale cursor is refused with 409 (R22).
      const staleRes = await fetch(
        `${syntheticOrigin}/api/session/${fixtureSessionId}/message?cursor=${encodeURIComponent(nextCursor)}`,
      );
      expect(staleRes.status).toBe(409);

      // R28: Plugin RPC write is allowlisted; non-plugin writes are refused with 0 gateway calls.
      const rpcRes = await fetch(`${syntheticOrigin}/api/rpc/${SWITCHBOARD_PLUGIN_RPC_ID}/status`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ input: { sessionId: fixtureSessionId } }),
      });
      expect(rpcRes.status).toBe(200);
      const rpcJson = (await rpcRes.json()) as { readonly output: { readonly link: { readonly kind: string } } };
      expect(rpcJson.output.link.kind).toBe("connected");

      await expect(
        api.session.update({ sessionID: fixtureSessionId, title: "Forbidden" }),
      ).rejects.toThrow("M3 read-only mode");
      expect(shim.status.getRefusedWriteCount()).toBe(1);

      // R28: Permission & form routes always return empty in M3 so composer is never blocked.
      const permRes = await fetch(`${syntheticOrigin}/api/session/${fixtureSessionId}/permission`);
      expect(await permRes.json()).toEqual({ data: [] });
      const formRes = await fetch(`${syntheticOrigin}/api/session/${fixtureSessionId}/form`);
      expect(await formRes.json()).toEqual({ data: [] });

      // Title filtering on /api/session.
      const hitRes = await fetch(`${syntheticOrigin}/api/session?search=attach`);
      expect(((await hitRes.json()) as { readonly data: unknown[] }).data).toHaveLength(1);
      const missRes = await fetch(`${syntheticOrigin}/api/session?search=nomatch`);
      expect(((await missRes.json()) as { readonly data: unknown[] }).data).toHaveLength(0);
    } finally {
      transport.close();
    }
  });

  test("R22/R24/R52/R53: handshake waits for bound ACK before body, holds live events until witness, rejects wrong/late/no answers", async (): Promise<void> => {
    const records = makeRecords(3);
    const { reader } = makeGatewayPageReader(records);
    const begins: PluginWitnessBeginEvent[] = [];
    const checks: PluginWitnessCheckEvent[] = [];
    const staleEvents: string[] = [];
    const deliveredLive: string[] = [];

    const gate = new SessionPublicationGate({
      sessionId: fixtureSessionId,
      sessionTitle: fixtureSession.title,
      binding: defaultBinding,
      pageReader: reader,
      witnessTimeoutMs: 120,
      channel: {
        enabled: () => true,
        emitBegin: (ev) => begins.push(ev),
        emitCheck: (ev) => checks.push(ev),
        emitStale: (_sid, reason) => staleEvents.push(reason),
        publishLiveEvent: (_sid, ev) => {
          if (ev.kind === "entry") deliveredLive.push(ev.entry.text);
        },
      },
    });

    // Start first page request; body must NOT resolve until bound ACK arrives.
    let resolved = false;
    const pagePromise = gate
      .handlePageRequest({ limit: 3, order: "desc" })
      .then((res) => {
        resolved = true;
        return res;
      });
    await Bun.sleep(15);
    expect(resolved).toBe(false);
    expect(begins).toHaveLength(1);

    // Live event arriving while page body is in flight must be HELD (R52).
    gate.onLiveEvent({
      kind: "entry",
      cursor: { epoch: 1n, sequence: 100n },
      entry: { id: "msg_live_100", kind: "notice", created: 100, text: "Held live update" },
    });
    expect(deliveredLive).toEqual([]);
    expect(gate.getHeldLiveCount()).toBe(1);

    // Wrong binding ACK is ignored.
    const begin = begins[0]!;
    expect(
      gate.receiveWitnessAck({
        ...begin,
        machineId: "wrong-machine",
        accepted: true,
      }),
    ).toBe(false);
    await Bun.sleep(5);
    expect(resolved).toBe(false);

    // Correct bound ACK releases the page body.
    expect(gate.receiveWitnessAck({ ...begin, accepted: true })).toBe(true);
    const page = await pagePromise;
    expect(page.status).toBe(200);
    expect(page.data).toHaveLength(3);

    // Wait for marker check microtask; live event is STILL held until marker is witnessed!
    await Bun.sleep(5);
    expect(checks).toHaveLength(1);
    expect(deliveredLive).toEqual([]);
    expect(gate.getConfirmedPosition()).toBe(0n);

    // Wrong digest / false answer freezes position; let's test positive witness here and negative below.
    const check = checks[0]!;
    expect(
      gate.receiveWitnessAnswer({
        ...check,
        matched: true,
        actualDigest: check.expectDigest,
      }),
    ).toBe(true);
    await Promise.resolve();
    expect(gate.getConfirmedPosition()).toBe(9n);
    // Held live update (seq 100 > cut 9) is now released exactly once!
    expect(deliveredLive).toEqual(["Held live update"]);

    // Duplicate answer for already-used nonce is ignored and never moves position backwards.
    expect(
      gate.receiveWitnessAnswer({
        ...check,
        matched: true,
        actualDigest: check.expectDigest,
      }),
    ).toBe(false);
    expect(gate.getConfirmedPosition()).toBe(9n);

    // Standalone batch marker negative control: a "no" freezes position and emits stale refresh.
    const expected = computeOwnedProjection({
      messages: [],
      more: false,
      status: "idle",
      pending: [],
      sessionInfo: { id: fixtureSessionId, title: fixtureSession.title, revert: null },
      permissions: [],
      forms: [],
    });
    expect(expected.ok).toBe(true);
    const markerPromise = gate.issueBatchMarker({
      rangeStart: 9n,
      rangeEnd: 15n,
      expectedSnapshot: expected.ok ? expected.snapshot : ({} as never),
    });
    await Bun.sleep(5);
    const batchCheck = checks[1]!;
    expect(
      gate.receiveWitnessAnswer({
        ...batchCheck,
        matched: false,
        actualDigest: "deadbeef",
      }),
    ).toBe(true);
    expect(await markerPromise).toBe(false);
    expect(gate.getConfirmedPosition()).toBe(9n);
    expect(gate.isPositionFrozen()).toBe(true);
    expect(staleEvents).toContain("witness-mismatch");
  });

  test("R22: declined ACK for already-finished load returns 503 and triggers visible refresh; R23 plans delta vs full text safely", async (): Promise<void> => {
    const records = makeRecords(2);
    const { reader } = makeGatewayPageReader(records);
    const staleReasons: string[] = [];
    const gate = new SessionPublicationGate({
      sessionId: fixtureSessionId,
      sessionTitle: fixtureSession.title,
      binding: defaultBinding,
      pageReader: reader,
      witnessTimeoutMs: 100,
      channel: {
        enabled: () => true,
        emitBegin: (ev) => {
          queueMicrotask(() => {
            gate.receiveWitnessAck({ ...ev, accepted: false, reason: "already-finished" });
          });
        },
        emitCheck: () => {},
        emitStale: (_sid, reason) => staleReasons.push(reason),
        publishLiveEvent: () => {},
      },
    });
    const declined = await gate.handlePageRequest({ limit: 2, order: "desc" });
    expect(declined.status).toBe(503);
    expect(staleReasons).toContain("first-load-ack-declined");

    // R23 text delta safety: first update sends full, clean extension sends delta, repeat/gap/earlier part sends full.
    expect(gate.planTextUpdate("msg_a", "Hello wor", true)).toEqual({ kind: "full", text: "Hello wor" });
    expect(gate.planTextUpdate("msg_a", "Hello world, and", true)).toEqual({
      kind: "delta",
      text: "ld, and",
    });
    // Repeat or revision must NOT send delta.
    expect(gate.planTextUpdate("msg_a", "Hello world, and", true)).toEqual({
      kind: "full",
      text: "Hello world, and",
    });
    // Earlier part (not last text part) must send full.
    expect(gate.planTextUpdate("msg_a", "Hello world, and more", false)).toEqual({
      kind: "full",
      text: "Hello world, and more",
    });
    // After page/reconnect invalidation, next update sends full.
    gate.markTextUnsafeForDelta("msg_a");
    expect(gate.planTextUpdate("msg_a", "Hello world, and more!", true)).toEqual({
      kind: "full",
      text: "Hello world, and more!",
    });
  });

  test("F1 (R21 / V10): 97-part assistant group with limit=1 returns all 97 parts intact and fails closed if budget exceeded", async (): Promise<void> => {
    // Construct 1 earlier user message U0 + 97 assistant text items in one assistant group (total 98 records).
    const makeAssistantPartRecord = (index: number): GatewayRecord => ({
      sequence: BigInt(index + 1),
      event: {
        kind: "sessionItem",
        item: {
          id: `asst_part_${index}`,
          turn: "t_97",
          order: String(index + 1),
          firstSeenAtMs: 1_700_000_000_000 + index,
          body: {
            kind: "assistant",
            group: { id: "grp_97", order: "2" },
            body: {
              kind: "message",
              text: { cut: false, text: `part-${index}` },
            },
          },
        },
      },
    });

    const userRecord: GatewayRecord = {
      sequence: 1n,
      event: {
        kind: "sessionItem",
        item: {
          id: "u0_before_97",
          turn: "t_0",
          order: "1",
          firstSeenAtMs: 1_700_000_000_000,
          body: {
            kind: "user",
            body: {
              kind: "message",
              sender: "",
              text: { cut: false, text: "Prompt before 97-part reply" },
            },
          },
        },
      },
    };
    const partRecords = Array.from({ length: 97 }, (_, idx) => makeAssistantPartRecord(idx + 1));
    const allRecords = [userRecord, ...partRecords];
    const { reader } = makeGatewayPageReader(allRecords);
    const events = new OpenCodeStream((): void => {}, { directory: fixtureDirectory });
    const noPluginChannel = {
      enabled: () => false,
      emitBegin: () => {},
      emitCheck: () => {},
      emitStale: () => {},
      publishLiveEvent: () => {},
    };
    const gate = new SessionPublicationGate({
      sessionId: fixtureSessionId,
      sessionTitle: fixtureSession.title,
      binding: defaultBinding,
      pageReader: reader,
      fallbackPauseMs: 0,
      channel: noPluginChannel,
    });
    const shim = createOpenCodeShimWithController({
      events,
      publicationGate: gate,
      attached: fixtureSession,
      temporaryDirectory: "/tmp/stage1-f1-test",
      trace: (): void => {},
    });
    const transport = installLaunchTransport(shim.fetch, (): void => {});
    try {
      const firstRes = await fetch(
        `${syntheticOrigin}/api/session/${fixtureSessionId}/message?limit=1&order=desc`,
      );
      expect(firstRes.status).toBe(200);
      const firstBody = (await firstRes.json()) as {
        readonly data: readonly { readonly id: string; readonly type: string; readonly content?: readonly { readonly text?: string }[] }[];
        readonly cursor: { readonly next?: string };
      };
      expect(firstBody.data).toHaveLength(1);
      expect(firstBody.data[0]?.id).toBe("msg_grp_97");
      expect(firstBody.data[0]?.content).toHaveLength(97);
      expect(firstBody.data[0]?.content?.[0]?.text).toBe("part-1");
      expect(firstBody.data[0]?.content?.[96]?.text).toBe("part-97");
      expect(firstBody.cursor.next).toBeDefined();

      // Follow-up cursor fetches U0 cleanly without losing or duplicating any part of grp_97!
      const secondRes = await fetch(
        `${syntheticOrigin}/api/session/${fixtureSessionId}/message?limit=1&order=desc&cursor=${encodeURIComponent(firstBody.cursor.next!)}`,
      );
      expect(secondRes.status).toBe(200);
      const secondBody = (await secondRes.json()) as {
        readonly data: readonly { readonly id: string; readonly type: string }[];
        readonly cursor: { readonly next?: string };
      };
      expect(secondBody.data.map((m) => m.id)).toEqual(["msg_u0_before_97"]);
      expect(secondBody.cursor.next).toBeUndefined();

      // 2. Same 97-part group alone (no preceding U0): history exhaustion proves whole message.
      const soloGate = new SessionPublicationGate({
        sessionId: fixtureSessionId,
        sessionTitle: fixtureSession.title,
        binding: defaultBinding,
        pageReader: makeGatewayPageReader(partRecords).reader,
        fallbackPauseMs: 0,
        channel: noPluginChannel,
      });
      const soloPage = await soloGate.handlePageRequest({ limit: 1, order: "desc" });
      expect(soloPage.status).toBe(200);
      expect(soloPage.data).toHaveLength(1);
      const soloMsg = soloPage.data?.[0];
      expect(soloMsg?.type === "assistant" ? soloMsg.content.length : 0).toBe(97);
      expect(soloPage.nextCursor).toBeUndefined();

      // 3. Fail-closed control: when the Gateway refuses the newest message as too large to send
      // whole, the screen gets 503 and nothing of it (never a partial 200).
      const cappedGate = new SessionPublicationGate({
        sessionId: fixtureSessionId,
        sessionTitle: fixtureSession.title,
        binding: defaultBinding,
        pageReader: fakeGatewayPages(allRecords, {
          reply: () => ({
            kind: "messageTooLarge",
            target: fakeTarget,
            neededBytes: 5_000_000,
            limitBytes: 1_376_256,
          }),
        }).reader,
        fallbackPauseMs: 0,
        channel: noPluginChannel,
      });
      const cappedRes = await cappedGate.handlePageRequest({ limit: 1, order: "desc" });
      expect(cappedRes.status).toBe(503);
      expect(cappedRes.data).toBeUndefined();
      expect(cappedGate.hasLoadedMessage("msg_grp_97")).toBe(false);
    } finally {
      transport.close();
    }
  });

  test("R52: failed witness or timeout with live events on both sides of the cut does NOT drain across unconfirmed cut", async (): Promise<void> => {
    const records = makeRecords(2);
    const { reader } = makeGatewayPageReader(records);
    const publishedLive: bigint[] = [];
    const staleReasons: string[] = [];
    let checkEvents: PluginWitnessCheckEvent[] = [];

    const gate = new SessionPublicationGate({
      sessionId: fixtureSessionId,
      sessionTitle: fixtureSession.title,
      binding: defaultBinding,
      pageReader: reader,
      witnessTimeoutMs: 40,
      channel: {
        enabled: () => true,
        emitBegin: (ev) => {
          queueMicrotask(() => {
            gate.receiveWitnessAck({ ...ev, accepted: true });
          });
        },
        emitCheck: (check) => {
          checkEvents.push(check);
        },
        emitStale: (_sid, reason) => {
          staleReasons.push(reason);
        },
        publishLiveEvent: (_sid, ev) => {
          publishedLive.push(ev.cursor.sequence);
        },
      },
    });

    const page1 = await gate.handlePageRequest({ limit: 2, order: "desc" });
    expect(page1.status).toBe(200);
    await Bun.sleep(5);
    expect(checkEvents).toHaveLength(1);

    // Enqueue live events on BOTH sides of the attempted cut (seq 4 <= cut 6, seq 9 > cut 6).
    gate.onLiveEvent({
      kind: "entry",
      cursor: { epoch: 1n, sequence: 4n },
      entry: { id: "msg_pre_cut", kind: "assistant", created: 1, text: "before cut" },
    });
    gate.onLiveEvent({
      kind: "entry",
      cursor: { epoch: 1n, sequence: 9n },
      entry: { id: "msg_post_cut", kind: "assistant", created: 2, text: "after cut" },
    });
    expect(gate.getHeldLiveCount()).toBe(2);

    // Witness FAILS (mismatch): must freeze position and MUST NOT drain held live events across the unconfirmed cut!
    const failedCheck = checkEvents[0]!;
    gate.receiveWitnessAnswer({
      groupId: failedCheck.groupId,
      markerNonce: failedCheck.markerNonce,
      sessionId: failedCheck.sessionId,
      ...defaultBinding,
      generation: failedCheck.generation,
      rangeStart: failedCheck.rangeStart,
      rangeEnd: failedCheck.rangeEnd,
      matched: false,
      actualDigest: "wrong",
    });
    await Bun.sleep(10);
    expect(gate.isPositionFrozen()).toBe(true);
    expect(gate.getConfirmedPosition()).toBe(0n);
    expect(publishedLive).toEqual([]);
    expect(gate.getHeldLiveCount()).toBe(2);
    expect(staleReasons).toContain("witness-mismatch");

    // Additional live event arriving while frozen also stays held (never bypasses frozen cut).
    gate.onLiveEvent({
      kind: "entry",
      cursor: { epoch: 1n, sequence: 12n },
      entry: { id: "msg_after_freeze", kind: "assistant", created: 3, text: "while frozen" },
    });
    expect(publishedLive).toEqual([]);
    expect(gate.getHeldLiveCount()).toBe(3);

    // Now a fresh repair page load confirms cut 6 -> ONLY events > confirmed cut 6 release!
    checkEvents = [];
    const repairPage = await gate.handlePageRequest({ limit: 2, order: "desc" });
    expect(repairPage.status).toBe(200);
    await Bun.sleep(5);
    const repairCheck = checkEvents[0]!;
    gate.receiveWitnessAnswer({
      groupId: repairCheck.groupId,
      markerNonce: repairCheck.markerNonce,
      sessionId: repairCheck.sessionId,
      ...defaultBinding,
      generation: repairCheck.generation,
      rangeStart: repairCheck.rangeStart,
      rangeEnd: repairCheck.rangeEnd,
      matched: true,
      actualDigest: repairCheck.expectDigest,
    });
    await Bun.sleep(10);
    expect(gate.isPositionFrozen()).toBe(false);
    expect(gate.getConfirmedPosition()).toBe(6n);
    expect(publishedLive).toEqual([9n, 12n]);
  });

  test("R35: an ordinary page asks the Gateway once for at most 200 whole messages; 201 is refused with zero reads", async (): Promise<void> => {
    const { reader, calls } = makeGatewayPageReader(makeRecords(300));
    const gate = new SessionPublicationGate({
      sessionId: fixtureSessionId,
      sessionTitle: fixtureSession.title,
      binding: defaultBinding,
      pageReader: reader,
      fallbackPauseMs: 0,
      channel: {
        enabled: () => false,
        emitBegin: () => {},
        emitCheck: () => {},
        emitStale: () => {},
        publishLiveEvent: () => {},
      },
    });
    const events = new OpenCodeStream((): void => {}, { directory: fixtureDirectory });
    const shim = createOpenCodeShimWithController({
      events,
      publicationGate: gate,
      attached: fixtureSession,
      temporaryDirectory: "/tmp/r35",
      trace: (): void => {},
    });
    const transport = installLaunchTransport(shim.fetch, (): void => {});
    try {
      const refused = await fetch(`${syntheticOrigin}/api/session/${fixtureSessionId}/message?limit=201`);
      expect(refused.status).toBe(400);
      expect(calls).toHaveLength(0);

      const page = await fetch(`${syntheticOrigin}/api/session/${fixtureSessionId}/message?limit=200`);
      expect(page.status).toBe(200);
      const body = (await page.json()) as { readonly data: readonly unknown[]; readonly cursor: { readonly next?: string } };
      expect(body.data).toHaveLength(200);
      expect(body.cursor.next).toBeDefined();
      // One read for the one page: no open-all, no prefetch of the older 100.
      expect(calls).toEqual([{ selector: { kind: "newest" }, messageLimit: 200 }]);
    } finally {
      transport.close();
    }
  });
});
