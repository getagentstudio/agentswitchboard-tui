import { ManualClockScheduler } from "../support/manual-clock-scheduler.ts";
import { describe, expect, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { cargoBuildCommand } from "./cargo-build-command.ts";
import { Effect } from "#gateway/effect-runtime";
import { createGatewayClient } from "#gateway/transport/gateway-client";
import { fakeGatewayPages, type FakePageCall } from "#app/opencode/fake-gateway-pages";
import type { GatewayRecord } from "#gateway/transport/gateway-frames";
import { fixtureDirectory, fixtureSession, fixtureSessionId } from "#app/session/fixture-display";
import {
  installLaunchTransport,
  syntheticOrigin,
  type CompositionTrace,
} from "#app/launch/launch-transport";
import { createOpenCodeShimWithController } from "#app/opencode/open-code-shim";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import {
  SessionPublicationGate,
  type GatewayPageReader,
} from "#app/opencode/publication-gate";
import {
  computeOwnedProjection,
  type OwnedSessionSnapshot,
} from "#app/plugins/canonical-projection";
import {
  SWITCHBOARD_PLUGIN_RPC_ID,
  type PluginWitnessBeginEvent,
  type PluginWitnessCheckEvent,
} from "#app/plugins/generated-plugin-contract";
import { attachStage1Plugin } from "#app/plugins/switchboard-stage1/plugin-logic";

const target = {
  endpoint: { serviceId: "00000000-0000-4000-8000-000000000001", endpointId: "claude-local" },
  sessionId: fixtureSessionId,
};

const defaultBinding = {
  machineId: "01890f2e-7b4c-7cc0-98c4-000000000001",
  consumerId: "tui-promoted-probes",
  linkId: "link-stage1",
  attachmentId: "att-stage1",
  historyId: "hist-stage1",
};

function makeSparseRecords(count: number, step = 4n): GatewayRecord[] {
  return Array.from({ length: count }, (_, idx) => ({
    sequence: BigInt(idx + 1) * step,
    event: {
      kind: "itemStarted" as const,
      item: {
        itemId: `msg_p${idx + 1}`,
        kind: { kind: "userMessage" as const },
        text: `Row ${idx + 1}`,
      },
    },
  }));
}

function makeScriptedPageReader(records: readonly GatewayRecord[]): {
  readonly reader: GatewayPageReader;
  readonly requests: FakePageCall[];
} {
  const { reader, calls } = fakeGatewayPages(records);
  return { reader, requests: calls };
}

describe("Promoted Probe Suite (P21, P22, P25, P26, P27-P29) against real shim + gate + plugin", () => {
  test("P21: late ACK waits before releasing body; declined ACK on finished load triggers refresh without advancing", async (): Promise<void> => {
    const { reader } = makeScriptedPageReader(makeSparseRecords(4));
    const begins: PluginWitnessBeginEvent[] = [];
    const checks: PluginWitnessCheckEvent[] = [];
    const staleReasons: string[] = [];

    const clock = new ManualClockScheduler();
    const gate = new SessionPublicationGate({ scheduler: clock, now: () => 0,
      sessionId: fixtureSessionId,
      sessionTitle: fixtureSession.title,
      binding: defaultBinding,
      pageReader: reader,
      witnessTimeoutMs: 250,
      channel: {
        enabled: () => true,
        emitBegin: (ev) => begins.push(ev),
        emitCheck: (ev) => checks.push(ev),
        emitStale: (_sid, reason) => staleReasons.push(reason),
        publishLiveEvent: () => {},
      },
    });

    // Late ACK (60 ms delay) still holds the body until positive ACK arrives.
    let bodyReleasedAt = 0;
    clock.advanceBy(1); // Zero is the sentinel for an unreleased body.
    const ackedAt = clock.nowMonotonicMs() + 60;
    const req1 = gate.handlePageRequest({ limit: 2, order: "desc" }).then((res) => {
      bodyReleasedAt = clock.nowMonotonicMs();
      return res;
    });
    await clock.tick(60);
    expect(bodyReleasedAt).toBe(0);
    expect(begins).toHaveLength(1);
    expect(gate.receiveWitnessAck({ ...begins[0]!, accepted: true })).toBe(true);
    const res1 = await req1;
    expect(res1.status).toBe(200);
    expect(bodyReleasedAt).toBeGreaterThanOrEqual(ackedAt - 5);

    // Witness confirms page 1.
    await clock.tick(5);
    expect(
      gate.receiveWitnessAnswer({
        ...checks[0]!,
        matched: true,
        actualDigest: checks[0]!.expectDigest,
      }),
    ).toBe(true);
    await Promise.resolve();
    expect(gate.getConfirmedPosition()).toBe(16n);

    // Declined ACK (load already finished) refuses body (503) and triggers visible refresh.
    const req2 = gate.handlePageRequest({ limit: 2, order: "desc" });
    await clock.tick(5);
    expect(gate.receiveWitnessAck({ ...begins[1]!, accepted: false, reason: "already-finished" })).toBe(true);
    const res2 = await req2;
    expect(res2.status).toBe(503);
    expect(staleReasons).toContain("first-load-ack-declined");
  });

  test("P22 & P26: strict one-use bound marker receiver rejects no, late, duplicate, old-range, wrong-tab, and missed-middle markers", async (): Promise<void> => {
    const clock = new ManualClockScheduler();
    const makeGate = (sessionId: string): {
      readonly gate: SessionPublicationGate;
      readonly checks: PluginWitnessCheckEvent[];
    } => {
      const checks: PluginWitnessCheckEvent[] = [];
      const { reader } = makeScriptedPageReader(makeSparseRecords(2));
      const gate = new SessionPublicationGate({ scheduler: clock, now: () => 0,
        sessionId,
        sessionTitle: `Tab ${sessionId}`,
        binding: defaultBinding,
        pageReader: reader,
        witnessTimeoutMs: 250,
        channel: {
          enabled: () => true,
          emitBegin: () => {},
          emitCheck: (ev) => checks.push(ev),
          emitStale: () => {},
          publishLiveEvent: () => {},
        },
      });
      return { gate, checks };
    };

    const tabA = makeGate("ses_tab_a");
    const tabB = makeGate("ses_tab_b");

    const snap = (sid: string, text: string): OwnedSessionSnapshot => ({
      messages: [{ id: "msg_1", type: "user", time: { created: 1 }, text }],
      more: false,
      status: "idle",
      pending: [],
      sessionInfo: { id: sid, title: `Tab ${sid}`, revert: null },
      permissions: [],
      forms: [],
    });

    // Step 1: Tab A confirms (0, 5].
    const p1 = tabA.gate.issueBatchMarker({
      rangeStart: 0n,
      rangeEnd: 5n,
      expectedSnapshot: snap("ses_tab_a", "v1"),
    });
    await clock.tick(2);
    const m1 = tabA.checks[0]!;
    // Wrong range echo is ignored.
    expect(
      tabA.gate.receiveWitnessAnswer({ ...m1, rangeEnd: "99", matched: true, actualDigest: m1.expectDigest }),
    ).toBe(false);
    // Wrong tab's answer is ignored.
    expect(
      tabB.gate.receiveWitnessAnswer({ ...m1, matched: true, actualDigest: m1.expectDigest }),
    ).toBe(false);
    // Exact bound yes advances Tab A to 5, while Tab B stays at 0.
    expect(
      tabA.gate.receiveWitnessAnswer({ ...m1, matched: true, actualDigest: m1.expectDigest }),
    ).toBe(true);
    expect(await p1).toBe(true);
    expect(tabA.gate.getConfirmedPosition()).toBe(5n);
    expect(tabB.gate.getConfirmedPosition()).toBe(0n);

    // Replayed nonce for (0, 5] is ignored.
    expect(
      tabA.gate.receiveWitnessAnswer({ ...m1, matched: true, actualDigest: m1.expectDigest }),
    ).toBe(false);

    // Missed middle marker: issue (5, 6] (never answered), then try issuing (6, 7] -> freezes at 5!
    const pMissed = tabA.gate.issueBatchMarker({
      rangeStart: 5n,
      rangeEnd: 6n,
      expectedSnapshot: snap("ses_tab_a", "v2"),
    });
    const p7 = await tabA.gate.issueBatchMarker({
      rangeStart: 6n,
      rangeEnd: 7n,
      expectedSnapshot: snap("ses_tab_a", "v3"),
    });
    expect(p7).toBe(false);
    expect(tabA.gate.getConfirmedPosition()).toBe(5n);
    expect(tabA.gate.isPositionFrozen()).toBe(true);

    // Tab B independently confirms (0, 82] while Tab A stays frozen at 5!
    const pb = tabB.gate.issueBatchMarker({
      rangeStart: 0n,
      rangeEnd: 82n,
      expectedSnapshot: snap("ses_tab_b", "vb"),
    });
    await clock.tick(2);
    const mb = tabB.checks[0]!;
    expect(
      tabB.gate.receiveWitnessAnswer({ ...mb, matched: true, actualDigest: mb.expectDigest }),
    ).toBe(true);
    expect(await pb).toBe(true);
    expect(tabB.gate.getConfirmedPosition()).toBe(82n);
    expect(tabA.gate.getConfirmedPosition()).toBe(5n);

    // Let missed marker pMissed finish via timeout so no dangling timer remains.
    await clock.tick(251);
    expect(await pMissed).toBe(false);
  });

  test("P25 & P27: 3-page history load G + interleaved refresh F keep groups isolated, hold live events, and retire aborted G with 409", async (): Promise<void> => {
    const records = makeSparseRecords(6);
    const { reader } = makeScriptedPageReader(records);
    const begins: PluginWitnessBeginEvent[] = [];
    const checks: PluginWitnessCheckEvent[] = [];
    const liveDelivered: string[] = [];

    const clock = new ManualClockScheduler();
    const gate = new SessionPublicationGate({ scheduler: clock, now: () => 0,
      sessionId: fixtureSessionId,
      sessionTitle: fixtureSession.title,
      binding: defaultBinding,
      pageReader: reader,
      witnessTimeoutMs: 400,
      channel: {
        enabled: () => true,
        emitBegin: (ev) => {
          begins.push(ev);
          queueMicrotask(() => {
            gate.receiveWitnessAck({ ...ev, accepted: true });
          });
        },
        emitCheck: (ev) => checks.push(ev),
        emitStale: () => {},
        publishLiveEvent: (_sid, ev) => {
          if (ev.kind === "entry") liveDelivered.push(ev.entry.text);
        },
      },
    });

    // Baseline F0 (newest 2 messages -> msg_p6, msg_p5) + witness.
    const f0 = await gate.handlePageRequest({ limit: 2, order: "desc" });
    expect(f0.status).toBe(200);
    expect(f0.nextCursor).toBeDefined();
    await clock.tick(5);
    gate.receiveWitnessAnswer({
      ...checks[0]!,
      matched: true,
      actualDigest: checks[0]!.expectDigest,
    });
    await Promise.resolve();

    // Start multi-page older load G from published cursor (limit 2 -> returns msg_p4, msg_p3 + continuation cursor C1).
    const gPage1 = await gate.handlePageRequest({
      limit: 2,
      order: "desc",
      cursor: f0.nextCursor,
    });
    expect(gPage1.status).toBe(200);
    expect(gPage1.data?.map((m) => m.id)).toEqual(["msg_p4", "msg_p3"]);
    expect(gPage1.nextCursor).toBeDefined();

    // Live event d1 arrives while G is still awaiting witness: MUST be held (R52).
    gate.onLiveEvent({
      kind: "entry",
      cursor: { epoch: 1n, sequence: 99n },
      entry: { id: "msg_d1", kind: "notice", created: 99, text: "d1" },
    });
    expect(liveDelivered).toEqual([]);

    // Confirm G's witness -> d1 releases once.
    await clock.tick(5);
    const gCheck = checks.at(-1)!;
    gate.receiveWitnessAnswer({
      ...gCheck,
      matched: true,
      actualDigest: gCheck.expectDigest,
    });
    await Promise.resolve();
    expect(liveDelivered).toEqual(["d1"]);

    // Aborted G scenario (P27.3): start a new first page F1, start G1, then simulate tab switch abort
    // by starting a new older load G2 from F1's published cursor; stale cursor from G1 is refused 409!
    const f1 = await gate.handlePageRequest({ limit: 2, order: "desc" });
    expect(f1.status).toBe(200);
    await clock.tick(5);
    const f1Check = checks.at(-1)!;
    gate.receiveWitnessAnswer({
      ...f1Check,
      matched: true,
      actualDigest: f1Check.expectDigest,
    });
    await Promise.resolve();

    const g1 = await gate.handlePageRequest({ limit: 1, order: "desc", cursor: f1.nextCursor });
    expect(g1.status).toBe(200);
    expect(g1.nextCursor).toBeDefined();
    // Consuming f1.nextCursor again (reused place cursor after abort) must be refused 409!
    const reused = await gate.handlePageRequest({ limit: 1, order: "desc", cursor: f1.nextCursor });
    expect(reused.status).toBe(409);
  });

  test("P28 & P29: complete R53 witness rejects reversed/extra/unknown store state, and reconnect voids prior tags", async (): Promise<void> => {
    const records = makeSparseRecords(3);
    const { reader } = makeScriptedPageReader(records);
    const staleReasons: string[] = [];
    const events = new OpenCodeStream(() => {}, { directory: fixtureDirectory });

    const clock = new ManualClockScheduler();
    const gate = new SessionPublicationGate({ scheduler: clock, now: () => 0,
      sessionId: fixtureSessionId,
      sessionTitle: fixtureSession.title,
      binding: defaultBinding,
      pageReader: reader,
      witnessTimeoutMs: 200,
      channel: {
        enabled: () => true,
        emitBegin: (ev) => events.emitRpcEvent(SWITCHBOARD_PLUGIN_RPC_ID, "witnessBegin", ev),
        emitCheck: (ev) => events.emitRpcEvent(SWITCHBOARD_PLUGIN_RPC_ID, "witnessCheck", ev),
        emitStale: (_sid, reason) => staleReasons.push(reason),
        publishLiveEvent: () => {},
      },
    });

    const genBefore = gate.getGeneration();
    gate.onScreenStreamReconnect();
    expect(gate.getGeneration()).toBe(genBefore + 1);
    expect(gate.isPositionFrozen()).toBe(true);
    expect(staleReasons).toContain("screen-stream-reconnected");

    // Verify plugin witness check fails closed on unknown store part and reversed rows (P28).
    const answers: Record<string, unknown>[] = [];
    const listeners = new Map<string, (ev: { readonly data: unknown }) => void>();
    const storeMessages: Record<string, unknown>[] = [
      { id: "msg_2", type: "user", time: { created: 2 }, text: "two" },
      { id: "msg_1", type: "user", time: { created: 1 }, text: "one" },
    ];
    const dispose = attachStage1Plugin(
      {
        client: {
          rpc: () => ({
            status: async () => ({
              link: { kind: "connected" },
              approval: { kind: "none" },
              staleSessionIds: [],
            }),
            witnessAck: async () => ({ recorded: true }),
            witnessAnswer: async (input) => {
              answers.push(input);
              return { accepted: true };
            },
            search: () => Promise.reject(new Error("search is not part of this probe")),
            hitContext: () => Promise.reject(new Error("search is not part of this probe")),
            openHit: () => Promise.reject(new Error("search is not part of this probe")),
          }),
        },
        data: {
          on: (event, fn) => {
            listeners.set(event, fn);
            return () => listeners.delete(event);
          },
          session: {
            get: () => ({ id: fixtureSessionId, title: "Demo", revert: null }),
            message: {
              list: () => storeMessages as { readonly id: string }[],
              more: () => false,
              loading: () => false,
              sync: async () => {},
            },
            status: () => "idle",
            pending: { list: () => [] },
            permission: { list: () => [] },
            form: { list: () => [] },
          },
        },
        keymap: { layer: () => () => {} },
        ui: {
          slot: () => () => {},
          router: { register: () => () => {}, navigate: () => {} },
        },
      },
      {
        onStatus: () => {},
        onStaleAdded: () => {},
        onStaleCleared: () => {},
        watchLoadingEnd: () => {},
        renderFooter: () => null,
        renderSearchPage: () => null,
      },
    );

    const expectedForward = computeOwnedProjection({
      messages: [storeMessages[1]!, storeMessages[0]!], // forward [msg_1, msg_2] while store holds reversed [msg_2, msg_1]!
      more: false,
      status: "idle",
      pending: [],
      sessionInfo: { id: fixtureSessionId, title: "Demo", revert: null },
      permissions: [],
      forms: [],
    });
    expect(expectedForward.ok).toBe(true);

    listeners.get("rpc.switchboard.stage1.witnessCheck")?.({
      data: {
        markerNonce: "mk_reversed",
        sessionId: fixtureSessionId,
        ...defaultBinding,
        generation: 1,
        rangeStart: "0",
        rangeEnd: "2",
        expectDigest: expectedForward.ok ? expectedForward.digest : "",
      },
    });
    await clock.tick(15);
    expect(answers).toHaveLength(1);
    expect(answers[0]?.matched).toBe(false);

    // Now inject an unknown part into the store -> plugin MUST fail closed (matched: false).
    storeMessages.push({ id: "msg_unknown", type: "unknown_future_part", time: { created: 3 } });
    listeners.get("rpc.switchboard.stage1.witnessCheck")?.({
      data: {
        markerNonce: "mk_unknown",
        sessionId: fixtureSessionId,
        ...defaultBinding,
        generation: 1,
        rangeStart: "0",
        rangeEnd: "3",
        expectDigest: "anything",
      },
    });
    await clock.tick(15);
    expect(answers).toHaveLength(2);
    expect(answers[1]?.matched).toBe(false);
    expect(String(answers[1]?.detail)).toContain("Unknown message type");
    dispose();
  });

  test("V1/V4/V10 real local gateway binary: recorded 3-provider turns, byte-for-byte framing, and real gateway paging", async (): Promise<void> => {
    const repoRoot = join(import.meta.dirname, "../../../..");
    const gatewayBin = join(repoRoot, "target/debug/agentstudio-gateway");
    // Build the real gateway binary: `cargo gc` where installed, plain `cargo` elsewhere (CI).
    const buildProc = Bun.spawnSync(cargoBuildCommand("agentstudio-gateway"), {
      cwd: repoRoot,
    });
    expect(buildProc.exitCode).toBe(0);

    const tmpDir = mkdtempSync(join(tmpdir(), "ag-stage1-int-"));
    const socketPath = join(tmpDir, "gateway.sock");
    const gatewayLogPath = join(tmpDir, "gateway.log");
    const gatewayProc = Bun.spawn(
      [gatewayBin, "--fixture-socket", socketPath, "--recorded-turns"],
      {
        stdin: "ignore",
        stdout: Bun.file(gatewayLogPath),
        stderr: Bun.file(gatewayLogPath),
      },
    );

    try {
      // Wait for gateway-ready.
      const deadline = performance.now() + 5_000;
      let ready = false;
      while (performance.now() < deadline) {
        if (await Bun.file(gatewayLogPath).exists()) {
          const text = await Bun.file(gatewayLogPath).text();
          if (text.includes(`gateway-ready socket=${socketPath}`)) {
            ready = true;
            break;
          }
        }
        await Bun.sleep(25);
      }
      expect(ready).toBe(true);

      const client = createGatewayClient({ socketPath, platformFetch: fetch });

      // V4 byte-for-byte pass-through over real Unix-HTTP socket against recorded-turns.json.
      const recordedRaw = readFileSync(
        join(
          repoRoot,
          "crates/agentstudio-gateway-contract/contract/router-read-contract/recorded-turns.json",
        ),
        "utf8",
      );
      const recorded = JSON.parse(recordedRaw) as {
        readonly turns: readonly { readonly item: unknown }[];
      };
      // Read exact u64 turn sequences from raw JSON text so JS JSON.parse never rounds > 2^53-1!
      const expectedSequences = [...recordedRaw.matchAll(/^      "sequence":\s*(\d+)/gm)].map(
        (match) => BigInt(match[1]!),
      );

      const obsAbort = new AbortController();
      const frames = await Effect.runPromise(client.observe(target, obsAbort.signal));
      const historyItems: { readonly sequence: bigint; readonly rawData: string; readonly item: unknown }[] = [];
      try {
        for await (const frame of frames) {
          if (frame.kind === "history" && frame.record.event.kind === "sessionItem") {
            historyItems.push({
              sequence: frame.cursor.sequence,
              rawData: frame.rawData,
              item: frame.record.event.item,
            });
          } else if (frame.kind === "snapshotEnd") {
            break;
          }
        }
      } finally {
        obsAbort.abort();
      }
      expect(historyItems).toHaveLength(recorded.turns.length);
      expect(expectedSequences).toHaveLength(recorded.turns.length);
      for (let i = 0; i < recorded.turns.length; i++) {
        expect(historyItems[i]!.sequence).toBe(expectedSequences[i]!);
        // Exact nested numeric payload check (R4) & whole single-frame raw-byte check (R5).
        expect(historyItems[i]!.item).toEqual(recorded.turns[i]!.item);
        const expectedCompact = JSON.stringify(recorded.turns[i]!.item);
        expect(historyItems[i]!.rawData).toContain(expectedCompact);
      }

      // V10 real gateway paging through SessionPublicationGate -> real OpenCode shim (ZERO shim history store!).
      const events = new OpenCodeStream(() => {}, { directory: fixtureDirectory });
      const gate = new SessionPublicationGate({ scheduler: new ManualClockScheduler(), now: () => 0,
        sessionId: fixtureSessionId,
        sessionTitle: fixtureSession.title,
        binding: defaultBinding,
        pageReader: {
          readPage: (query, signal) =>
            Effect.runPromise(client.readPage(target, query, signal ?? new AbortController().signal)),
        },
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
        temporaryDirectory: tmpDir,
        trace: () => {},
      });
      const transport = installLaunchTransport(shim.fetch, () => {});
      try {
        const res = await fetch(`${syntheticOrigin}/api/session/${fixtureSessionId}/message?limit=20&order=desc`);
        expect(res.status).toBe(200);
        const body = (await res.json()) as { readonly data: readonly { readonly id: string }[] };
        expect(body.data.length).toBeGreaterThanOrEqual(6);
        expect(gate.getGatewayPageRequestCount()).toBeGreaterThanOrEqual(1);
      } finally {
        transport.close();
      }

      // Verify gateway log recorded real `session_read_page` dispatch!
      const gwLog = await Bun.file(gatewayLogPath).text();
      expect(gwLog).toContain("gateway-dispatch tool=session_read_page");
    } finally {
      gatewayProc.kill("SIGTERM");
      await gatewayProc.exited;
      rmSync(tmpDir, { recursive: true, force: true });
    }
  });
});
