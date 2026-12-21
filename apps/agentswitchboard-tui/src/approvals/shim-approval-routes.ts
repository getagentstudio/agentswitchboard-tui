import type { TuiClockScheduler } from "#app/launch/tui-runtime-ports";
import type { TextMetrics } from "#app/session/text-width-metrics";
import { legacySystemClockScheduler, legacySystemEntropyPort } from "#app/launch/legacy-runtime-defaults";
import type { CompositionTrace } from "#app/launch/launch-transport";
import type { PluginApprovalState } from "#app/plugins/generated-plugin-contract";
import type { OpenCodeStream } from "#app/opencode/open-code-stream";
import type { ShimStatusController } from "#app/opencode/shim-status-controller";
import { mintOperationId } from "#app/approvals/operation-id-minting";
import {
  createSessionApprovalController,
  type ApprovalGatewayPort,
  type SessionApprovalController,
} from "#app/approvals/session-approval-controller";

/** What the launch hands the shim for Central's approvals (`R51`). */
export interface ShimApprovalWiring {
  readonly gateway: ApprovalGatewayPort;
  /**
   * Runs `tick` periodically; each tick re-reads Central's list for every session shown. Returns
   * the stop: after it, `tick` never runs again.
   */
  readonly scheduleSync: (tick: () => void) => () => void;
}

/** The shim's approvals and the end of their life, which the renderer's cleanup calls. */
export interface ShimApprovals {
  readonly controller: SessionApprovalController;
  /** Stops the periodic re-read and aborts every read still in flight; nothing is published after. */
  dispose(): void;
}

/** What the shim already holds: its stream, its trace and the screen's one clock. */
export interface ShimApprovalContext {
  readonly randomBytes: (count: number) => Uint8Array;
  readonly textMetrics?: TextMetrics;
  readonly events: OpenCodeStream;
  readonly trace: CompositionTrace;
  /** Milliseconds on the screen's one clock: event times and each decision's operation id. */
  readonly now: () => number;
}

/** Re-read Central's waiting lists every second on the launch's timer, until stopped. */
export function syncEverySecond(tick: () => void): () => void {
  return createPeriodicSync(legacySystemClockScheduler())(tick);
}

export function legacyApprovalRandomBytes(count: number): Uint8Array {
  return legacySystemEntropyPort().randomBytes(count);
}

export function createPeriodicSync(
  scheduler: Pick<TuiClockScheduler, "setInterval">,
  intervalMs = 1_000,
): ShimApprovalWiring["scheduleSync"] {
  return (tick) => {
    const handle = scheduler.setInterval(tick, intervalMs);
    handle.unref?.();
    return () => handle.cancel();
  };
}

/** The approval status a launch may name with `--approval-status`. */
export type ApprovalStatusFlag = "none" | "unavailable" | "waitingApproval" | "waitingQuestion";

/**
 * The status a launch names with `--approval-status`, as the plugin shows it. A launch without
 * the flag names none: Central's list drives the status line (`shimApprovalWiring`).
 */
export function parseInitialApprovalState(mode: ApprovalStatusFlag | undefined): PluginApprovalState | undefined {
  switch (mode) {
    case undefined:
      return undefined;
    case "none":
      return { kind: "none" };
    case "unavailable":
      return { kind: "unavailable", reason: "Central authority unavailable in Stage 1" };
    case "waitingApproval":
      return {
        kind: "waitingApproval",
        count: 1,
        message: "waiting for an approval; answer it in Central",
      };
    case "waitingQuestion":
      return {
        kind: "waitingQuestion",
        count: 1,
        message: "waiting for a question; answer it in Central",
      };
  }
}

/**
 * Central's approvals behind the shim, read through `gateway`. A launch that names the approval
 * status itself (`--approval-status`) shows that status as given: Central's list is not read,
 * so it never overwrites it (review R2).
 */
export function shimApprovalWiring(
  gateway: ApprovalGatewayPort | undefined,
  namedStatus: PluginApprovalState | undefined,
  scheduleSync: ShimApprovalWiring["scheduleSync"] = syncEverySecond,
): ShimApprovalWiring | undefined {
  return gateway === undefined || namedStatus !== undefined ? undefined : { gateway, scheduleSync };
}

/** The shim's approval controller, wired to OpenCode's stream and the plugin's status line. */
export function createShimApprovals(
  wiring: ShimApprovalWiring,
  context: ShimApprovalContext,
  status: ShimStatusController,
): ShimApprovals {
  const { events, now, randomBytes } = context;
  // The one lifetime of every periodic read; aborting it ends the reads still in flight.
  const lifetime = new AbortController();
  const controller = createSessionApprovalController({
    gateway: wiring.gateway,
    trace: context.trace,
    mintOperationId: (): string => mintOperationId(now(), randomBytes(10)),
    textMetrics: context.textMetrics,
    setApprovalState: (state, sessionId): void => status.setApprovalState(state, sessionId),
    events: {
      permissionAsked: (request): void => events.emitPermissionAsked(request, now()),
      permissionReplied: (sessionId, requestId, reply): void =>
        events.emitPermissionReplied(sessionId, requestId, reply, now()),
      formCreated: (form): void => events.emitFormCreated(form, now()),
      formReplied: (sessionId, formId, answer): void =>
        events.emitFormReplied(sessionId, formId, answer, now()),
      formCancelled: (sessionId, formId): void =>
        events.emitFormCancelled(sessionId, formId, now()),
      toast: (title, message, variant): void => events.showNotice({ title, message, variant }, now()),
    },
  });
  let ticking = false;
  const stopSchedule = wiring.scheduleSync((): void => {
    // A tick that finds the last one still reading skips; the next one reads fresh.
    if (ticking || lifetime.signal.aborted) return;
    ticking = true;
    void Promise.allSettled(
      controller.watchedSessions().map((sessionId) => controller.sync(sessionId, lifetime.signal)),
    ).finally((): void => {
      ticking = false;
    });
  });
  return {
    controller,
    dispose(): void {
      stopSchedule();
      lifetime.abort();
    },
  };
}

const permissionReply = /^\/api\/session\/([^/]+)\/permission\/([^/]+)\/reply$/;
const formReply = /^\/api\/session\/([^/]+)\/form\/([^/]+)\/reply$/;
const formCancel = /^\/api\/session\/([^/]+)\/form\/([^/]+)$/;

/**
 * Routes OpenCode's answers to an approval or a question through the controller: the permission
 * reply and the form reply (`POST`), and the form cancel (`DELETE`). Anything else is left to
 * the shim.
 */
export async function answerApprovalWrite(
  controller: SessionApprovalController,
  sessions: ReadonlyMap<string, unknown>,
  request: Request,
  pathname: string,
): Promise<Response | undefined> {
  const match =
    request.method === "POST"
      ? (permissionReply.exec(pathname) ?? formReply.exec(pathname))
      : request.method === "DELETE"
        ? formCancel.exec(pathname)
        : null;
  const [, rawSession, rawRequest] = match ?? [];
  if (rawSession === undefined || rawRequest === undefined) return undefined;
  const sessionId = decodeURIComponent(rawSession);
  const requestId = decodeURIComponent(rawRequest);
  if (!sessions.has(sessionId)) {
    return Response.json(
      { _tag: "NotFound", message: "Session is outside this attachment" },
      { status: 404 },
    );
  }
  if (request.method === "DELETE") return controller.cancelForm(sessionId, requestId, request.signal);
  return pathname.includes("/permission/")
    ? controller.replyPermission(sessionId, requestId, request)
    : controller.replyForm(sessionId, requestId, request);
}
