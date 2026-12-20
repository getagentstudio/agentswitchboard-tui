import { afterEach, expect, spyOn, test } from "bun:test";
import * as legacyDefaults from "#app/launch/legacy-runtime-defaults";
import { syntheticOrigin } from "#app/launch/launch-transport";
import type { TuiRuntimePorts } from "#app/launch/tui-runtime-ports";
import { renderAttachment } from "#app/opencode/render-attachment";
import { prepareSessionPicker } from "#app/opencode/session-picker-launch";
import { currentPicker } from "#app/plugins/switchboard-stage1/picker-state";
import { createGatewayAttachment } from "#app/session/gateway-attachment";
import { portableTextMetrics } from "#app/session/text-width-metrics";
import { Schema } from "#gateway/effect-runtime";
import { createPortableGatewayClient } from "#gateway/transport/gateway-client-core";
import type { GatewayHttpTransport } from "#gateway/transport/gateway-http-transport";
import {
  createDeterministicEntropyPort,
  createFakeScreenHostPort,
  ManualClockScheduler,
} from "../../tests/support/manual-clock-scheduler.ts";

const restores: (() => void)[] = [];
afterEach((): void => {
  for (const restore of restores.splice(0)) restore();
});

const endpoint = { serviceId: "00000000-0000-4000-8000-000000000001", endpointId: "local" };
const sessionId = "session";
const target = { endpoint, sessionId };
const profile = {
  root: "/fixture",
  home: "/fixture/home",
  temporary: "/fixture/tmp",
  close(): void {},
};

function memoryGateway(calls: string[]): GatewayHttpTransport {
  return {
    transportLabel: "memory",
    async send(request): Promise<Response> {
      const rpc = Schema.decodeUnknownSync(
        Schema.Struct({ id: Schema.String, params: Schema.Struct({ name: Schema.String }) }),
      )(JSON.parse(request.body ?? ""));
      calls.push(rpc.params.name);
      if (rpc.params.name === "events_observe") {
        return new Response(
          'event: snapshotEnd\ndata: {"cursor":{"epoch":"1","sequence":"0"}}\n\nevent: ended\ndata: {"reason":"completed"}\n\n',
          { headers: { "content-type": "text/event-stream" } },
        );
      }
      if (!["provider_session_inspect", "session_capabilities"].includes(rpc.params.name))
        throw new Error("Unexpected call");
      const inspection =
        rpc.params.name === "session_capabilities"
          ? { status: "unavailable", reason: "fixture" }
          : {
              target,
              history: "available",
              readiness: { kind: "live", historyId: "history", savedHead: "0", routerRunId: "run" },
            };
      return Response.json({
        jsonrpc: "2.0",
        id: rpc.id,
        result: {
          isError: false,
          content: [{ type: "text", text: JSON.stringify(inspection) }],
          structuredContent: inspection,
        },
      });
    },
  };
}

for (const mode of ["direct", "picker"]) {
  test(
    mode + " render installs transport before running the screen and never uses legacy defaults",
    async (): Promise<void> => {
      const fail = (): never => {
        throw new Error("Internal launch requested legacy defaults");
      };
      const legacyClock = spyOn(legacyDefaults, "legacySystemClockScheduler").mockImplementation(
        fail,
      );
      restores.push(() => legacyClock.mockRestore());
      const legacyEntropy = spyOn(legacyDefaults, "legacySystemEntropyPort").mockImplementation(
        fail,
      );
      restores.push(() => legacyEntropy.mockRestore());
      const calls: string[] = [];
      const clock = new ManualClockScheduler();
      const original = globalThis.fetch;
      let signalListeners = 0;
      let mounted = false;
      let id = 0;
      const client = createPortableGatewayClient({
        transport: memoryGateway(calls),
        nextRequestId: () => String(++id),
      });
      const runtime: TuiRuntimePorts = {
        clock,
        processId: 73,
        entropy: createDeterministicEntropyPort(),
        textMetrics: portableTextMetrics,
        signals: {
          onResetScreenStream(): () => void {
            signalListeners++;
            return (): void => {
              signalListeners--;
            };
          },
        },
        screenHost: createFakeScreenHostPort(async () => {
          expect(globalThis.fetch).not.toBe(original);
          expect(calls).toEqual([
            "provider_session_inspect",
            "events_observe",
            "session_capabilities",
          ]);
          expect(await (await fetch(syntheticOrigin + "/api/info")).json()).toMatchObject({
            pid: 73,
          });
          expect(clock.pendingCount()).toBe(1); // Only periodic approval sync remains after the cut.
          if (mode === "picker") currentPicker()?.ready();
          else expect(signalListeners).toBe(1);
          mounted = true;
        }),
      };
      const common = { sessionId, profile, runtime, trace: (): void => {} };
      if (mode === "picker") {
        const picker = prepareSessionPicker(
          { sessions: [{ ...target, title: "Title", machineId: "m" }] },
          sessionId,
        );
        const port = createGatewayAttachment(client, picker.endpointFor, { timeoutClock: clock });
        await renderAttachment({ ...common, picker, port });
      } else {
        await renderAttachment({
          ...common,
          createPort: (platformFetch) => {
            expect(platformFetch).toBe(original);
            return createGatewayAttachment(client, endpoint, { timeoutClock: clock });
          },
        });
      }
      expect(mounted).toBe(true);
      expect(globalThis.fetch).toBe(original);
      expect(clock.pendingCount()).toBe(0);
      expect(signalListeners).toBe(0);
      expect(legacyClock).not.toHaveBeenCalled();
      expect(legacyEntropy).not.toHaveBeenCalled();
    },
  );
}

test("the injected opening deadline aborts a pending inspection and clears on refusal", async (): Promise<void> => {
  for (const wait of [true, false]) {
    const clock = new ManualClockScheduler();
    const inspected = Promise.withResolvers<AbortSignal>();
    const transport: GatewayHttpTransport = {
      transportLabel: "held inspection",
      async send({ signal }): Promise<Response> {
        inspected.resolve(signal);
        if (!wait) throw new Error("refused");
        return new Promise((_, reject) => {
          signal.addEventListener("abort", () => reject(signal.reason), { once: true });
        });
      },
    };
    const client = createPortableGatewayClient({ transport, nextRequestId: () => "inspect" });
    const port = createGatewayAttachment(client, endpoint, {
      timeoutClock: clock,
      openTimeoutMs: 50,
    });
    const opening = port.open(sessionId);
    const signal = await inspected.promise;
    if (wait) {
      clock.advanceBy(49);
      expect(signal.aborted).toBe(false);
      clock.advanceBy(1);
      expect(signal.aborted).toBe(true);
    }
    await expect(opening).rejects.toThrow(wait ? "Timed out" : "refused");
    expect(clock.pendingCount()).toBe(0);
  }
});
