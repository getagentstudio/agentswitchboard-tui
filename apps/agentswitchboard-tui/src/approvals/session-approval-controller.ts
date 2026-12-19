import type { TextMetrics } from "#app/session/text-width-metrics";
import type {
  FormAnswer,
  FormInfo,
  PermissionReply,
  PermissionRequest,
} from "#opencode-client";
import type { CompositionTrace } from "#app/launch/launch-transport";
import type { PluginApprovalState } from "#app/plugins/generated-plugin-contract";
import type {
  ApprovalDecisionQuery,
  GatewayApprovalAnswerValue,
  GatewayApprovalsReply,
  GatewayDecideReply,
} from "#gateway/transport/gateway-client";
import {
  chooseOption,
  declinedQuestion,
  toFormInfo,
  toPermissionRequest,
  toQuestionAnswer,
  UnmappableFormAnswer,
  type WaitingRequest,
} from "#app/approvals/central-approval-mapping";

/** Central's approvals for the screen's sessions, through the local Gateway and never the link. */
export interface ApprovalGatewayPort {
  list(sessionId: string, signal: AbortSignal): Promise<GatewayApprovalsReply>;
  decide(
    sessionId: string,
    decision: ApprovalDecisionQuery,
    signal: AbortSignal,
  ): Promise<GatewayDecideReply>;
}

/** What the controller tells OpenCode's store and the screen. */
export interface ApprovalPromptEvents {
  permissionAsked(request: PermissionRequest): void;
  permissionReplied(sessionId: string, requestId: string, reply: PermissionReply): void;
  formCreated(form: ReturnType<typeof toFormInfo>): void;
  formReplied(sessionId: string, formId: string, answer: FormAnswer): void;
  formCancelled(sessionId: string, formId: string): void;
  toast(title: string, message: string, variant: "info" | "warning" | "error"): void;
}

export interface SessionApprovalControllerOptions {
  readonly textMetrics?: TextMetrics;
  readonly gateway: ApprovalGatewayPort;
  readonly events: ApprovalPromptEvents;
  readonly trace: CompositionTrace;
  /** Mints one canonical lowercase UUIDv7 per decision attempt. */
  readonly mintOperationId: () => string;
  /** Shows the plugin's approval status line: waiting, none, or unavailable (`approvals/R15`). */
  readonly setApprovalState?: (state: PluginApprovalState, sessionId: string) => void;
}

export interface SessionApprovalController {
  /** `GET /api/session/:id/permission`: Central's waiting approvals, read now. */
  permissions(sessionId: string, signal: AbortSignal): Promise<Response>;
  /** `GET /api/session/:id/form`: Central's waiting questions, read now. */
  forms(sessionId: string, signal: AbortSignal): Promise<Response>;
  replyPermission(sessionId: string, requestId: string, request: Request): Promise<Response>;
  replyForm(sessionId: string, formId: string, request: Request): Promise<Response>;
  cancelForm(sessionId: string, formId: string, signal: AbortSignal): Promise<Response>;
  /**
   * Reads Central's list for `sessionId` again: a new request is shown, and a shown one another
   * client answered first is cleared with "Answered elsewhere" (`R51` case 4).
   */
  sync(sessionId: string, signal: AbortSignal): Promise<void>;
  /** The sessions whose prompts the screen has read, for the periodic sync. */
  watchedSessions(): readonly string[];
  /**
   * The approval prompts OpenCode's store holds for `sessionId`, in its order: the last list it
   * was served, each request asked after it appended, each one replied or cleared removed. The
   * screen's expected projection carries them (`R53`).
   */
  shownPermissions(sessionId: string): readonly PermissionRequest[];
  /** The question forms OpenCode's store holds for `sessionId`, kept as `shownPermissions` is. */
  shownForms(sessionId: string): readonly FormInfo[];
}

/** What OpenCode's store was told for one session, in the order it holds it. */
interface StoreHeldPrompts {
  permissions: readonly PermissionRequest[];
  forms: readonly FormInfo[];
}

/** One session's view of Central's list. */
interface SessionPrompts {
  /** Central's waiting requests at the last readable list. */
  waiting: Map<string, WaitingRequest>;
  /** A lost decision reply needs a replay even when the next list omits the request. */
  readonly unconfirmed: Map<string, WaitingRequest>;
  lastSyncStatus: "ok" | "unavailable";
  /** Requests the screen has ever been shown; an ended request never waits again. */
  readonly shown: Set<string>;
  /** Requests whose ending this screen caused or was told: never "answered elsewhere". */
  readonly settledHere: Set<string>;
  /** Requests with a decision in flight from this screen. */
  readonly deciding: Set<string>;
  /** Sync calls run one after another, each reading Central after the one before ended. */
  syncing: Promise<void>;
  /** The prompts OpenCode's store holds, as this controller told it. */
  readonly storeHeld: StoreHeldPrompts;
}

/** Why the screen was told nothing: the reason the plugin shows when OpenCode only sees 409. */
const ANSWERED_ELSEWHERE = "Answered elsewhere";

export function createSessionApprovalController(
  options: SessionApprovalControllerOptions,
): SessionApprovalController {
  const sessions = new Map<string, SessionPrompts>();
  /** Operation ids by request and answer, kept so a retry of the same answer replays (`approvals/R2`). */
  const operations = new Map<string, string>();

  const promptsOf = (sessionId: string): SessionPrompts => {
    const known = sessions.get(sessionId);
    if (known) return known;
    const created: SessionPrompts = {
      waiting: new Map(),
      unconfirmed: new Map(),
      lastSyncStatus: "ok",
      shown: new Set(),
      settledHere: new Set(),
      deciding: new Set(),
      syncing: Promise.resolve(),
      storeHeld: { permissions: [], forms: [] },
    };
    sessions.set(sessionId, created);
    return created;
  };

  /** OpenCode's store drops a prompt when it is told one ended, or when its own answer was taken. */
  const forgetHeld = (sessionId: string, requestId: string): void => {
    const held = promptsOf(sessionId).storeHeld;
    held.permissions = held.permissions.filter((request) => request.id !== requestId);
    held.forms = held.forms.filter((form) => form.id !== requestId);
  };

  /**
   * Tells OpenCode's store, keeping what it then holds as its handlers do (`data.ts`): an asked
   * request it does not hold yet is appended, an ended one removed.
   */
  const told: ApprovalPromptEvents = {
    permissionAsked: (request) => {
      const held = promptsOf(request.sessionID).storeHeld;
      if (!held.permissions.some((item) => item.id === request.id)) held.permissions = [...held.permissions, request];
      options.events.permissionAsked(request);
    },
    permissionReplied: (sessionId, requestId, reply) => {
      forgetHeld(sessionId, requestId);
      options.events.permissionReplied(sessionId, requestId, reply);
    },
    formCreated: (form) => {
      const held = promptsOf(form.sessionID).storeHeld;
      if (!held.forms.some((item) => item.id === form.id)) held.forms = [...held.forms, form];
      options.events.formCreated(form);
    },
    formReplied: (sessionId, formId, answer) => {
      forgetHeld(sessionId, formId);
      options.events.formReplied(sessionId, formId, answer);
    },
    formCancelled: (sessionId, formId) => {
      forgetHeld(sessionId, formId);
      options.events.formCancelled(sessionId, formId);
    },
    toast: (title, message, variant) => options.events.toast(title, message, variant),
  };

  const showRequest = (sessionId: string, item: WaitingRequest): void => {
    if (item.kind === "providerApproval") {
      told.permissionAsked(toPermissionRequest(sessionId, item, options.textMetrics));
    } else {
      told.formCreated(toFormInfo(sessionId, item));
    }
  };

  const clearRequest = (sessionId: string, item: WaitingRequest, reply: PermissionReply): void => {
    if (item.kind === "providerApproval") {
      told.permissionReplied(sessionId, item.requestId, reply);
    } else {
      told.formCancelled(sessionId, item.requestId);
    }
  };

  const visibleRequests = (prompts: SessionPrompts): WaitingRequest[] =>
    [...new Map([...prompts.waiting, ...prompts.unconfirmed]).values()].filter(
      (item) => !prompts.settledHere.has(item.requestId),
    );

  const readCentral = async (sessionId: string, signal: AbortSignal): Promise<void> => {
    const prompts = promptsOf(sessionId);
    let reply: GatewayApprovalsReply;
    try {
      reply = await options.gateway.list(sessionId, signal);
    } catch (error) {
      reply = { status: "unavailable", reason: error instanceof Error ? error.message : String(error) };
    }
    // A read whose owner ended (the renderer's cleanup, or the screen's request) tells nothing.
    if (signal.aborted) return;
    if (reply.status === "unavailable") {
      prompts.lastSyncStatus = "unavailable";
      options.trace({ kind: "approvals-unavailable", sessionId, reason: reply.reason });
      options.setApprovalState?.({ kind: "unavailable", reason: reply.reason }, sessionId);
      return;
    }
    prompts.lastSyncStatus = "ok";
    const next = new Map(reply.items.map((item) => [item.requestId, item]));
    for (const [requestId, item] of prompts.waiting) {
      if (next.has(requestId) || !prompts.shown.has(requestId)) continue;
      if (prompts.settledHere.has(requestId) || prompts.deciding.has(requestId) || prompts.unconfirmed.has(requestId)) continue;
      clearRequest(sessionId, item, "reject");
      options.events.toast(ANSWERED_ELSEWHERE, `${titleOf(item)} was answered by another client`, "info");
      options.trace({ kind: "approval-answered-elsewhere", sessionId, requestId });
    }
    for (const [requestId, item] of next) {
      prompts.unconfirmed.delete(requestId);
      if (prompts.shown.has(requestId) || prompts.settledHere.has(requestId)) continue;
      prompts.shown.add(requestId);
      showRequest(sessionId, item);
    }
    prompts.waiting = next;
    options.setApprovalState?.(statusOf(visibleRequests(prompts)), sessionId);
    options.trace({ kind: "approvals-read", sessionId, waiting: next.size });
  };

  const sync = (sessionId: string, signal: AbortSignal): Promise<void> => {
    const prompts = promptsOf(sessionId);
    const run = prompts.syncing.then(() => readCentral(sessionId, signal));
    prompts.syncing = run.catch((): void => {});
    return run;
  };

  const waitingOf = <Kind extends WaitingRequest["kind"]>(
    sessionId: string,
    kind: Kind,
  ): Extract<WaitingRequest, { readonly kind: Kind }>[] => {
    const prompts = promptsOf(sessionId);
    return visibleRequests(prompts).filter(
      (item): item is Extract<WaitingRequest, { readonly kind: Kind }> =>
        item.kind === kind,
    );
  };

  /** The request the screen answers, reading Central again when it is not known yet. */
  const findWaiting = async (
    sessionId: string,
    requestId: string,
    signal: AbortSignal,
  ): Promise<WaitingRequest | undefined> => {
    const prompts = promptsOf(sessionId);
    const lookup = () => prompts.waiting.get(requestId) ?? prompts.unconfirmed.get(requestId);
    const known = lookup();
    if (known) return known;
    await sync(sessionId, signal);
    return lookup();
  };

  /**
   * Sends one answer and reads Central's list again before the screen is answered, so the
   * TUI's re-read never brings the request back (`R51` case 5).
   */
  const decide = async (
    sessionId: string,
    item: WaitingRequest,
    answer: GatewayApprovalAnswerValue,
    signal: AbortSignal,
  ): Promise<GatewayDecideReply> => {
    const prompts = promptsOf(sessionId);
    const key = `${item.requestId}\u0000${JSON.stringify(answer)}`;
    const operationId = operations.get(key) ?? options.mintOperationId();
    operations.set(key, operationId);
    prompts.deciding.add(item.requestId);
    try {
      let reply: GatewayDecideReply;
      try {
        reply = await options.gateway.decide(
          sessionId,
          { requestId: item.requestId, operationId, answer },
          signal,
        );
      } catch (error) {
        reply = { kind: "unavailable", reason: error instanceof Error ? error.message : String(error) };
      }
      options.trace({ kind: "approval-decided", sessionId, requestId: item.requestId, operationId, outcome: reply.kind });
      if (reply.kind === "savedDecision" || reply.kind === "alreadyDecided" || reply.kind === "tooLate") {
        prompts.settledHere.add(item.requestId);
        prompts.unconfirmed.delete(item.requestId);
      } else if (reply.kind === "unavailable") {
        prompts.unconfirmed.set(item.requestId, item);
      }
      await sync(sessionId, signal);
      return reply;
    } finally {
      prompts.deciding.delete(item.requestId);
    }
  };

  /** OpenCode's answer for a decision: the prompt goes once Central's ending stands. */
  const settle = (
    reply: GatewayDecideReply,
    clear: () => void,
  ): Response => {
    switch (reply.kind) {
      case "savedDecision":
        clear();
        return new Response(null, { status: 204 });
      case "alreadyDecided":
      case "tooLate":
        // OpenCode shows only "UnexpectedStatus" for a refusal; the prompt goes and the
        // plugin says why (`R51` cases 4 and 7).
        clear();
        options.events.toast(ANSWERED_ELSEWHERE, reply.reason, "warning");
        return new Response(null, { status: 204 });
      case "invalid":
      case "notVisible":
      case "operationConflict":
      case "unavailable":
        options.events.toast("Answer not saved", reply.reason, "error");
        return refused(409, reply.reason);
    }
  };

  return {
    async permissions(sessionId, signal): Promise<Response> {
      await sync(sessionId, signal);
      const served = waitingOf(sessionId, "providerApproval").map((item) => toPermissionRequest(sessionId, item, options.textMetrics));
      // OpenCode's store takes the served list whole (`data.ts` permission.sync).
      promptsOf(sessionId).storeHeld.permissions = served;
      return Response.json({ data: served });
    },
    async forms(sessionId, signal): Promise<Response> {
      await sync(sessionId, signal);
      const served = waitingOf(sessionId, "providerQuestion").map((item) => toFormInfo(sessionId, item));
      // OpenCode's store takes the served list whole (`data.ts` form.sync).
      promptsOf(sessionId).storeHeld.forms = served;
      return Response.json({ data: served });
    },
    async replyPermission(sessionId, requestId, request): Promise<Response> {
      const decision = await readDecision(request);
      if (decision === undefined) return refused(400, "A permission reply names once, always or reject");
      const item = await findWaiting(sessionId, requestId, request.signal);
      if (item?.kind !== "providerApproval") return gone(sessionId, requestId);
      const chosen = chooseOption(item, decision);
      if (chosen.kind === "notOffered") {
        options.events.toast("Answer not saved", chosen.reason, "error");
        return refused(409, chosen.reason);
      }
      const reply = await decide(sessionId, item, chosen.answer, request.signal);
      return settle(reply, () => told.permissionReplied(sessionId, requestId, decision));
    },
    async replyForm(sessionId, formId, request): Promise<Response> {
      const answer = await readFormAnswer(request);
      if (answer === undefined) return refused(400, "A form reply carries an answer");
      const item = await findWaiting(sessionId, formId, request.signal);
      if (item?.kind !== "providerQuestion") return gone(sessionId, formId);
      let mapped: GatewayApprovalAnswerValue;
      try {
        mapped = toQuestionAnswer(item, answer);
      } catch (error) {
        if (!(error instanceof UnmappableFormAnswer)) throw error;
        options.events.toast("Answer not saved", error.message, "error");
        return refused(400, error.message);
      }
      const reply = await decide(sessionId, item, mapped, request.signal);
      return settle(reply, () =>
        reply.kind === "savedDecision"
          ? told.formReplied(sessionId, formId, answer)
          : told.formCancelled(sessionId, formId),
      );
    },
    async cancelForm(sessionId, formId, signal): Promise<Response> {
      const item = await findWaiting(sessionId, formId, signal);
      if (item?.kind !== "providerQuestion") return gone(sessionId, formId);
      const reply = await decide(sessionId, item, declinedQuestion, signal);
      return settle(reply, () => told.formCancelled(sessionId, formId));
    },
    sync,
    watchedSessions(): readonly string[] {
      return [...sessions.keys()];
    },
    shownPermissions(sessionId): readonly PermissionRequest[] {
      return sessions.get(sessionId)?.storeHeld.permissions ?? [];
    },
    shownForms(sessionId): readonly FormInfo[] {
      return sessions.get(sessionId)?.storeHeld.forms ?? [];
    },
  };

  /**
   * A request the screen answers that Central no longer holds as waiting. Shown before, it has
   * already been cleared and told (by the read that found it gone, or by this screen's own
   * answer); never shown, it is not one of this session's.
   */
  function gone(sessionId: string, requestId: string): Response {
    const prompts = promptsOf(sessionId);
    if (!prompts.settledHere.has(requestId) && !prompts.shown.has(requestId)) {
      return refused(404, "The request is not waiting on this session");
    }
    if (!prompts.settledHere.has(requestId) && prompts.lastSyncStatus === "unavailable") {
      const reason = "Approvals service is unavailable";
      options.events.toast("Answer not saved", reason, "error");
      return refused(409, reason);
    }
    // OpenCode drops the prompt itself once its answer is taken (`data.ts` reply, settleForm).
    forgetHeld(sessionId, requestId);
    return new Response(null, { status: 204 });
  }
}

function titleOf(item: WaitingRequest): string {
  return item.kind === "providerApproval" ? item.title : item.prompt;
}

function statusOf(items: readonly WaitingRequest[]): PluginApprovalState {
  const approvals = items.filter((item) => item.kind === "providerApproval").length;
  const questions = items.length - approvals;
  if (approvals > 0) {
    return { kind: "waitingApproval", count: approvals, message: `Waiting for ${approvals} approval(s)` };
  }
  if (questions > 0) {
    return { kind: "waitingQuestion", count: questions, message: `Waiting for ${questions} question(s)` };
  }
  return { kind: "none" };
}

function refused(status: number, message: string): Response {
  return Response.json({ _tag: "ApprovalRefused", message }, { status });
}

async function readDecision(request: Request): Promise<PermissionReply | undefined> {
  const body: unknown = await request.json().catch((): undefined => undefined);
  if (typeof body !== "object" || body === null || !("decision" in body)) return undefined;
  const decision = body.decision;
  return decision === "once" || decision === "always" || decision === "reject" ? decision : undefined;
}

async function readFormAnswer(request: Request): Promise<FormAnswer | undefined> {
  const body: unknown = await request.json().catch((): undefined => undefined);
  if (typeof body !== "object" || body === null || !("answer" in body)) return undefined;
  const answer = body.answer;
  if (typeof answer !== "object" || answer === null || Array.isArray(answer)) return undefined;
  return answer as FormAnswer;
}
