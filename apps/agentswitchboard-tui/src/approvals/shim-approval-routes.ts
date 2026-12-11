import type { CompositionTrace } from "#app/launch/launch-transport";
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
  /** The launch's one clock, in milliseconds; each decision's operation id is minted on it. */
  readonly now: () => number;
  /** Runs `tick` periodically; each tick re-reads Central's list for every session shown. */
  readonly scheduleSync: (tick: () => void) => void;
}

/** Re-read Central's waiting lists every second on the launch's timer. */
export function syncEverySecond(tick: () => void): void {
  setInterval(tick, 1_000).unref?.();
}

/** The shim's approval controller, wired to OpenCode's stream and the plugin's status line. */
export function createShimApprovals(
  wiring: ShimApprovalWiring,
  events: OpenCodeStream,
  trace: CompositionTrace,
  status: ShimStatusController,
): SessionApprovalController {
  const controller = createSessionApprovalController({
    gateway: wiring.gateway,
    trace,
    mintOperationId: (): string => mintOperationId(wiring.now()),
    setApprovalState: (state): void => status.setApprovalState(state),
    events: {
      permissionAsked: (request): void => events.emitPermissionAsked(request),
      permissionReplied: (sessionId, requestId, reply): void =>
        events.emitPermissionReplied(sessionId, requestId, reply),
      formCreated: (form): void => events.emitFormCreated(form),
      formReplied: (sessionId, formId, answer): void =>
        events.emitFormReplied(sessionId, formId, answer),
      formCancelled: (sessionId, formId): void => events.emitFormCancelled(sessionId, formId),
      toast: (title, message, variant): void => events.showToast(title, message, variant),
    },
  });
  let ticking = false;
  wiring.scheduleSync((): void => {
    // A tick that finds the last one still reading skips; the next one reads fresh.
    if (ticking) return;
    ticking = true;
    const signal = new AbortController().signal;
    void Promise.allSettled(
      controller.watchedSessions().map((sessionId) => controller.sync(sessionId, signal)),
    ).finally((): void => {
      ticking = false;
    });
  });
  return controller;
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
