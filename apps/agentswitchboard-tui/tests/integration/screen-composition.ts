import { ManualClockScheduler } from "../support/manual-clock-scheduler.ts";
import type { ApprovalGatewayPort } from "#app/approvals/session-approval-controller";
import { installLaunchTransport, syntheticOrigin } from "#app/launch/launch-transport";
import { createOpenCodeShimWithController } from "#app/opencode/open-code-shim";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { SessionPublicationGate } from "#app/opencode/publication-gate";
import { computeOwnedProjection } from "#app/plugins/canonical-projection";
import type {
  PluginSearchOpenEvent,
  PluginWitnessBeginEvent,
} from "#app/plugins/generated-plugin-contract";
import { fixtureDirectory, fixtureSession } from "#app/session/fixture-display";
import { createGatewayAttachment } from "#app/session/gateway-attachment";
import type { SessionAttachment } from "#app/session/session-attachment";
import { Effect } from "#gateway/effect-runtime";
import { gatewayTarget, type RunningGateway } from "./real-gateway.ts";

export interface ScreenComposition {
  readonly gate: SessionPublicationGate;
  readonly attachment: SessionAttachment;
  readonly stale: string[];
  readonly openEvents: PluginSearchOpenEvent[];
  readonly traces: Readonly<Record<string, string | number | boolean>>[];
  /** The screen's SSE stream, as OpenCode opens it. */
  readonly events: OpenCodeStream;
  /** GET a transcript page the way OpenCode's data layer does. */
  page(query: string, signal?: AbortSignal): Promise<Response>;
  /** POST one plugin RPC the way OpenCode's plugin client does. */
  rpc<Output>(method: string, input: unknown): Promise<Output>;
  close(): Promise<void>;
}

/**
 * The real screen path over a real local Gateway: Gateway attachment (observe + pages +
 * search), publication gate with a witness that acknowledges loads and answers markers with
 * the gate's own projection digest, and the OpenCode shim behind the in-process fetch.
 */
export async function composeScreen(
  gateway: RunningGateway,
  options: {
    readonly loadTokenFor?: (begin: PluginWitnessBeginEvent) => string | undefined;
    /** Where the plugin receives `searchOpen` events (OpenCode's plugin event stream in the app). */
    readonly onSearchOpen?: (event: PluginSearchOpenEvent) => void;
    /**
     * `false` reads pages and searches without an observation. The Stage 1 observation
     * replays the whole history within 1 MiB and 512 KiB per item, so sessions past those
     * bounds are paged without one.
     */
    readonly attach?: boolean;
    /** Central's approvals through the Gateway behind the shim (`R51`), synced only on request. */
    readonly approvals?: boolean;
  } = {},
): Promise<ScreenComposition> {
  const attachment = options.attach === false ? pagesOnly(gateway) : await openAttachment(gateway);
  const reader = attachment.observations.getReader();
  if (options.attach !== false) {
    const first = await reader.read();
    if (first.done || first.value.kind !== "snapshot") throw new Error("Attachment ended before its snapshot");
  }
  const pageReader = attachment.pageReader;
  if (!pageReader) throw new Error("Attachment has no page reader");

  const stale: string[] = [];
  const openEvents: PluginSearchOpenEvent[] = [];
  const traces: Readonly<Record<string, string | number | boolean>>[] = [];
  const events = new OpenCodeStream(() => {}, { directory: fixtureDirectory });
  const gate: SessionPublicationGate = new SessionPublicationGate({ scheduler: new ManualClockScheduler(), now: () => 0,
    sessionId: "ses_fixture",
    sessionTitle: fixtureSession.title,
    binding: { machineId: "local-gateway", consumerId: "del07", linkId: "unix", attachmentId: "att", historyId: "h" },
    pageReader,
    witnessTimeoutMs: 2_000,
    onSearchOpenEvent: (event) => {
      openEvents.push(event);
      queueMicrotask(() => options.onSearchOpen?.(event));
    },
    channel: {
      enabled: () => true,
      emitBegin: (begin) => {
        const loadToken = options.loadTokenFor?.(begin);
        queueMicrotask(() =>
          gate.receiveWitnessAck({ ...begin, accepted: true, ...(loadToken ? { loadToken } : {}) }),
        );
      },
      emitCheck: (check) => {
        queueMicrotask(() => {
          const projection = computeOwnedProjection(gate.currentExpectedSnapshot());
          gate.receiveWitnessAnswer({
            ...check,
            matched: projection.ok && projection.digest === check.expectDigest,
            actualDigest: projection.ok ? projection.digest : "",
          });
        });
      },
      emitStale: (_sessionId, reason) => stale.push(reason),
      publishLiveEvent: (sessionId, event) => events.publish(sessionId, event),
    },
  });
  let pumping = true;
  const pump = (async (): Promise<void> => {
    while (pumping) {
      const next = await reader.read().catch(() => ({ done: true as const, value: undefined }));
      if (next.done) return;
      if (next.value.kind === "event") gate.onLiveEvent(next.value.event);
    }
  })();
  const shim = createOpenCodeShimWithController({
    events,
    publicationGate: gate,
    attached: fixtureSession,
    temporaryDirectory: "/tmp/del07",
    trace: (event) => traces.push(event),
    searchReader: () => attachment.searchReader,
    onPluginRpcCall: () => {},
    ...(options.approvals
      ? {
          now: () => 1_796_691_000_000,
          // Never scheduled: these journeys re-read Central's list through the screen's own GETs.
          approvals: { gateway: approvalPort(gateway), scheduleSync: () => () => {} },
        }
      : {}),
  });
  const transport = installLaunchTransport(shim.fetch, () => {});
  return {
    gate,
    attachment,
    stale,
    openEvents,
    traces,
    events,
    page: (query, signal) =>
      fetch(`${syntheticOrigin}/api/session/ses_fixture/message?${query}`, signal ? { signal } : {}),
    rpc: async <Output>(method: string, input: unknown): Promise<Output> => {
      const response = await fetch(`${syntheticOrigin}/api/rpc/switchboard.stage1/${method}`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ input }),
      });
      const body = (await response.json()) as { readonly output: Output };
      return body.output;
    },
    close: async () => {
      pumping = false;
      transport.close();
      attachment.close();
      await reader.cancel().catch(() => {});
      await pump;
    },
  };
}

function approvalPort(gateway: RunningGateway): ApprovalGatewayPort {
  const approvals = createGatewayAttachment(gateway.client, gatewayTarget.endpoint).approvals;
  if (!approvals) throw new Error("The Gateway attachment reads no approvals");
  return approvals;
}

async function openAttachment(gateway: RunningGateway): Promise<SessionAttachment> {
  const admission = await createGatewayAttachment(gateway.client, gatewayTarget.endpoint).open("ses_fixture");
  if (admission.kind !== "attached") throw new Error("Gateway refused the fixture session");
  return admission.attachment;
}

function pagesOnly(gateway: RunningGateway): SessionAttachment {
  const lifetime = new AbortController();
  return {
    observations: new ReadableStream({ start: () => {} }),
    pageReader: {
      readPage: (query, signal) =>
        Effect.runPromise(
          gateway.client.readPage(gatewayTarget, query, signal ? AbortSignal.any([signal, lifetime.signal]) : lifetime.signal),
        ),
    },
    searchReader: {
      search: (query, signal) =>
        Effect.runPromise(gateway.client.search(gatewayTarget, query, AbortSignal.any([signal, lifetime.signal]))),
    },
    close: () => lifetime.abort(),
  };
}

export interface PageBody {
  readonly data: readonly { readonly id: string; readonly type: string; readonly text?: string }[];
  readonly cursor: { readonly next?: string };
}
