import type { TuiRuntimePorts } from "#app/launch/tui-runtime-ports";
import { Schema } from "#gateway/effect-runtime";
import { SessionRef } from "#gateway/contract/generated-contract";
import { createPeriodicSync, shimApprovalWiring } from "#app/approvals/shim-approval-routes";
import { PromptEchoRows } from "#app/driving/prompt-echo-rows";
import { createScreenDriving } from "#app/driving/session-driving-controller";
import type { CompositionTrace, InProcessFetch } from "#app/launch/launch-transport";
import { openExtraSession } from "#app/opencode/extra-session-opening";
import { createOpenCodeShimWithController } from "#app/opencode/open-code-shim";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import {
  LiveFollowHandoffs,
  sleepAbortable,
  monitorExtraSession,
  type ExtraSessionState,
} from "#app/opencode/render-monitors";
import { renderSessionGate } from "#app/opencode/render-session-gate";
import { installPicker, type PickerState } from "#app/plugins/switchboard-stage1/picker-state";
import type { GatewayEndpoint } from "#app/session/gateway-attachment";
import type { SessionAttachmentPort } from "#app/session/session-attachment";
import { sanitizeTerminalText } from "#app/session/terminal-text-sanitizer";
import type { GatewaySessionList } from "#gateway/transport/gateway-client";

const unavailable = "Selected session is unavailable or has no authoritative endpoint from the Gateway";
const MAX_CONCURRENT_OBSERVATIONS = 16;

export interface PickerLaunch extends Omit<PickerState, "ready"> {
  readonly endpoints: ReadonlyMap<string, GatewayEndpoint>;
  readonly endpointFor: (id: string) => GatewayEndpoint;
}

export function prepareSessionPicker(list: GatewaySessionList, initialSession?: string): PickerLaunch {
  const endpoints = new Map<string, GatewayEndpoint>();
  const ids = new Set<string>();
  const rows = list.sessions.map(({ sessionId: id, endpoint, title }) => {
    if (!id || id.includes("\0") || ids.has(id)) throw new Error("Invalid or ambiguous Gateway session");
    ids.add(id);
    if (endpoint && Schema.is(SessionRef)({ sessionId: id, endpoint })) {
      endpoints.set(id, endpoint);
    }
    return {
      id,
      title: sanitizeTerminalText(title || id, { singleLine: true }),
      endpoint: endpoints.get(id)?.endpointId,
    };
  });
  const endpointFor = (id: string): GatewayEndpoint => {
    const endpoint = endpoints.get(id);
    if (!endpoint) throw new Error(unavailable);
    return endpoint;
  };
  if (initialSession) endpointFor(initialSession);
  return { rows, endpoints, endpointFor, initialSession, filterUnavailable: list.workspaceFilterApplied === false };
}

export async function runSessionPicker(input: {
  readonly picker: PickerLaunch;
  readonly port: SessionAttachmentPort;
  readonly trace: CompositionTrace;
  readonly temporary: string;
  readonly installRoute: (fetch: InProcessFetch) => void;
  readonly runScreen: (signal: AbortSignal) => Promise<void>;
  readonly runtime: Pick<TuiRuntimePorts, "clock" | "entropy" | "processId"> & Partial<Pick<TuiRuntimePorts, "textMetrics">>;
}): Promise<void> {
  const { picker, port, trace, runtime } = input;
  const now = (): number => runtime.clock.nowEpochMs();
  const renderer = new AbortController();
  const { signal } = renderer;
  const pending = new Map<string, Promise<boolean>>();
  const sessions = new Map<string, ExtraSessionState>();
  const monitors = new Set<Promise<void>>();
  const handoffs = new LiveFollowHandoffs(true);
  const echoRows = new PromptEchoRows();
  const events = new OpenCodeStream(trace, { directory: "/" }, [], {
    clock: runtime.clock,
    echoRows,
    onReconnect: (): void => {
      for (const state of sessions.values()) state.gate.onScreenStreamReconnect();
    },
  });
  const driving = createScreenDriving({
    sleep: (ms) => runtime.clock.sleep(ms),
    randomBytes: (count) => runtime.entropy.randomBytes(count),
    port: port.driving,
    now,
    echoRows,
    trace,
    lifetime: signal,
    showNotice: (notice, created): void => events.showNotice(notice, created),
  });
  let ready = false;
  let focused = picker.initialSession;
  const createGate = renderSessionGate({
    scheduler: runtime.clock,
    consumerId: `tui-${runtime.processId}`,
    events, now, trace, witness: () => ready,
  });

  async function attach(id: string, createdEndpoint?: string): Promise<boolean> {
    const opened = await openExtraSession(port, id, createGate);
    const { session, state, gate } = opened;
    if (signal.aborted) {
      state.attachment.close();
      await state.reader.cancel().catch((): void => {});
      return false;
    }
    sessions.set(id, state);
    shim.registerAttachedSession(session, gate);
    trace({ kind: "picker-attached", sessionId: id, endpoint: createdEndpoint ?? picker.endpointFor(id).endpointId });
    const monitor = monitorExtraSession({
      scheduler: runtime.clock,
      extra: state,
      port,
      status: shim.status,
      trace,
      signal,
      isPluginWitnessActive: () => ready,
      handoffs,
      driving,
    }).finally(() => {
      monitors.delete(monitor);
    });
    monitors.add(monitor);
    return true;
  }

  function ensureSessionAttached(id: string): Promise<boolean> {
    if (signal.aborted || !picker.endpoints.has(id)) return Promise.resolve(false);
    if (sessions.has(id)) return Promise.resolve(true);
    const current = pending.get(id);
    if (current) return current;
    if (monitors.size - handoffs.parkedCount + pending.size >= MAX_CONCURRENT_OBSERVATIONS)
      return Promise.resolve(false);
    const opening = attach(id)
      .catch((error: unknown): boolean => {
        trace({ kind: "picker-open-failed", sessionId: id, message: String(error) });
        return false;
      })
      .finally(() => {
        pending.delete(id);
      });
    pending.set(id, opening);
    return opening;
  }

  const shim = createOpenCodeShimWithController({
    serverPid: runtime.processId,
    randomBytes: (count) => runtime.entropy.randomBytes(count),
    textMetrics: runtime.textMetrics,
    workspaceExt: port.workspaceExt,
    scheduleNotice: (ms, show) => {
      void sleepAbortable(ms, signal, runtime.clock).then((active) => {
        if (active) show();
      });
    },
    openCreatedSession: async (target, screenId) => {
      if (signal.aborted || monitors.size - handoffs.parkedCount + pending.size >= MAX_CONCURRENT_OBSERVATIONS)
        return undefined;
      return (await attach(screenId, target.endpoint.endpointId)) ? shim.attachedInfo(screenId) : undefined;
    },
    initialListedSessions: picker.rows.map(({ id, title, endpoint }) => ({
      id,
      title: endpoint ? title : title + " (endpoint unavailable)",
      created: 0,
      workspace: {
        directory: endpoint ? `/${endpoint}/${id}` : "/",
        projectId: "global",
        name: endpoint ?? "Switchboard",
      },
    })),
    ensureSessionAttached,
    temporaryDirectory: input.temporary,
    events,
    trace,
    now,
    driving,
    approvals: shimApprovalWiring(port.approvals, undefined, createPeriodicSync(runtime.clock)),
    focusGateway: port.focus,
    moveLiveFollow: async (id): Promise<void> => {
      focused = id;
      handoffs.returned(id);
    },
    searchReader: () => (focused ? sessions.get(focused)?.attachment.searchReader : undefined),
    onPluginRpcCall: (method): void => trace({ kind: "plugin-rpc", method }),
  });
  const uninstall = installPicker({
    ...picker,
    ready: (): void => {
      ready = true;
      trace({ kind: "plugin-setup", id: "switchboard.stage1", sessions: picker.rows.length });
    },
  });
  try {
    input.installRoute(shim.fetch);
    if (picker.initialSession && !(await ensureSessionAttached(picker.initialSession))) throw new Error(unavailable);
    await input.runScreen(signal);
    if (!ready) throw new Error("Switchboard plugin setup failed");
  } finally {
    renderer.abort();
    uninstall();
    shim.dispose();
    await Promise.allSettled(pending.values());
    for (const state of sessions.values()) {
      state.attachment.close();
      await state.reader.cancel().catch((): void => {});
    }
    await Promise.allSettled(monitors);
  }
}
