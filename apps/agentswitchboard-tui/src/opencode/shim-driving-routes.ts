import type { DailyRoutes } from "#app/opencode/shim-daily-routes";
import { validatePromptParts, formatPromptDisplayText, safeCommand } from "#app/driving/prompt-parts-validation";
import { sanitizeTerminalText } from "#app/session/terminal-text-sanitizer";
import type { SessionInboxUser, SessionInfo } from "#opencode-client";
import { Schema } from "#gateway/effect-runtime";
import type { CompositionTrace } from "#app/launch/launch-transport";
import type { OpenCodeStream } from "#app/opencode/open-code-stream";
import { refuse } from "#app/opencode/shim-plugin-rpc";
import type { PluginInterruptResponse } from "#app/plugins/generated-plugin-contract";
import type { CommandAnswer, DrivingNotice, SessionDrivingController } from "#app/driving/session-driving-controller";

/**
 * Every write the TUI makes to the shim (M4, gw/DEL-05 slice 3). The TUI's prompt, stop, rename
 * and fork go to the Gateway. Model and mode changes stay local until submission.
 * Rewind, shell and unadvertised commands are refused before any command leaves the screen.
 */
export interface DrivingRouteContext {
  readonly daily: DailyRoutes;
  readonly scheduleNotice?: (delayMs: number, show: () => void) => void;
  /** Absent where the screen is built without driving (read-only tests). */
  readonly driving: SessionDrivingController | undefined;
  readonly events: OpenCodeStream;
  readonly onQueuedPromptShown?: (sessionId: string, row: SessionInboxUser) => void;
  readonly trace: CompositionTrace;
  readonly sessionAttached: (sessionId: string) => boolean;
  /** The Router item behind a user row the screen loaded for the session, if it loaded it. */
  readonly routerItemIdFor: (sessionId: string, messageId: string) => string | undefined;
  /** Takes the Router's new title into the shim's session list and tells the screen (R56). */
  readonly applyRenamed: (sessionId: string, title: string) => void;
  /**
   * Opens a session a fork made, after the Router recorded the fork (R57): its info once it is
   * attached and served by the shim, or undefined when it could not be opened.
   */
  readonly openForkedSession: (sessionId: string) => Promise<SessionInfo | undefined>;
  readonly countRefusal: () => void;
  /** The screen's one clock. */
  readonly now: () => number;
}

const mention = Schema.Struct({
  start: Schema.Number,
  end: Schema.Number,
  text: Schema.String,
});
const promptFields = {
  id: Schema.optionalKey(Schema.NullOr(Schema.String)),
  text: Schema.String,
  files: Schema.optionalKey(Schema.Array(Schema.Unknown)),
  agents: Schema.optionalKey(
    Schema.Array(Schema.Struct({ name: Schema.String, mention: Schema.optionalKey(mention) })),
  ),
  skills: Schema.optionalKey(Schema.Array(Schema.Unknown)),
  metadata: Schema.optionalKey(Schema.Unknown),
  delivery: Schema.optionalKey(Schema.Literals(["steer", "queue"])),
  resume: Schema.optionalKey(Schema.Unknown),
};
const PromptBody = Schema.Struct(promptFields);
const CommandBody = Schema.Struct({ ...promptFields, name: Schema.String });
const UpdateBody = Schema.Struct({
  title: Schema.optionalKey(Schema.String),
  metadata: Schema.optionalKey(Schema.Unknown),
  permissions: Schema.optionalKey(Schema.Unknown),
  archived: Schema.optionalKey(Schema.Unknown),
});
const ForkBody = Schema.Struct({ before: Schema.optionalKey(Schema.NullOr(Schema.String)) });
const InboxUpdateBody = Schema.Struct({ delivery: Schema.Literals(["steer", "queue"]) });
const AgentBody = Schema.Struct({ agent: Schema.String });
const ModelBody = Schema.Struct({
  model: Schema.Struct({ id: Schema.String, providerID: Schema.String, variant: Schema.optionalKey(Schema.String) }),
});

const REWIND = 'Rewind (undo, redo and "revert to here") is refused in M4; no file or history was changed';

export async function answerScreenWrite(
  context: DrivingRouteContext,
  request: Request,
  pathname: string,
): Promise<Response> {
  const match = /^\/api\/session\/([^/]+)(\/.*)?$/.exec(pathname);
  const rawSessionId = match?.[1];
  if (match === null || rawSessionId === undefined || pathname === "/api/session/active") {
    return refused(context, 400, `${request.method} ${pathname} is not done from this screen in M4; nothing ran`, true);
  }
  const sessionId = decodeURIComponent(rawSessionId);
  if (!context.sessionAttached(sessionId)) {
    return refused(context, 404, "Session is outside this attachment", false);
  }
  const route = `${request.method} ${match[2] ?? ""}`;
  switch (route) {
    case "POST /prompt":
      return answerPrompt(context, sessionId, request);
    case "POST /interrupt":
      return answerInterrupt(context, sessionId);
    case "PATCH ":
      return answerRename(context, sessionId, request);
    case "POST /fork":
      return answerFork(context, sessionId, request);
    case "POST /agent": {
      const body = await readBody(request, AgentBody);
      return body && context.daily.chooseAgent(sessionId, body.agent)
        ? new Response(null, { status: 204 })
        : refused(context, 400, "This session's agent is chosen on its Mac, not from this screen", false);
    }
    case "POST /model": {
      const body = await readBody(request, ModelBody);
      return body && context.daily.chooseModel(sessionId, body.model)
        ? new Response(null, { status: 204 })
        : refused(context, 400, "This session's model is chosen on its Mac, not from this screen", false);
    }
    case "POST /compact":
      return refused(context, 409, "Compaction is unavailable on this gateway", true);
    case "GET /export": {
      const message = "Whole transcript export and copy are unavailable. Use /copy for the last reply.";
      return refused(context, 400, message, true, true);
    }
    case "POST /wait":
      return refused(context, 400, REWIND, true);
    case "POST /revert/stage":
    case "DELETE /revert":
    case "POST /revert/commit":
      return refused(context, 409, REWIND, true);
    case "DELETE ":
      return refused(context, 400, "Deleting a session is refused from this screen; the session was not removed", true);
    case "POST /shell":
      return refused(context, 400, "The shell is refused on this screen; nothing ran on either Mac", true);
    case "POST /command": {
      const body = await readBody(request, CommandBody);
      const cap = context.daily.capabilities(sessionId);
      if (
        !body ||
        !safeCommand(body.name) ||
        !cap?.supportsSlashCommands ||
        !cap.commands.includes(body.name) ||
        !context.driving
      )
        return refused(context, 400, "This command is not available on the remote agent", true);
      try {
        const content = validatePromptParts(body, cap);
        const answer = await context.driving.sendSlash({
          sessionId,
          name: body.name,
          text: body.text,
          content,
          selection: context.daily.selection(sessionId),
          bounds: cap.sizeBounds ?? undefined,
        });
        if (answer.kind !== "recorded") return refused(context, 400, answer.reason, true);
        context.trace({ kind: "slash-recorded", sessionId, name: body.name, receipt: answer.receipt.toString() });
        return new Response(null, { status: 204 });
      } catch (error) {
        return refused(context, 400, error instanceof Error ? error.message : "Invalid command", true);
      }
    }
    case "POST /move":
    case "PUT /environment":
      return refused(
        context,
        400,
        "Changing the session's folder, worktree or environment is refused on this screen",
        true,
      );
    default: {
      const inbox = /^(PATCH|DELETE) \/inbox\/([^/]+)$/.exec(route);
      const rawInboxId = inbox?.[2];
      if (inbox !== null && rawInboxId !== undefined) {
        const inboxId = decodeURIComponent(rawInboxId);
        return inbox[1] === "PATCH"
          ? answerInboxUpdate(context, sessionId, inboxId, request)
          : answerInboxDelete(context, sessionId, inboxId);
      }
      return refused(
        context,
        400,
        `${request.method} ${pathname} is not done from this screen in M4; nothing ran`,
        false,
      );
    }
  }
}

/**
 * The queue bar's "steer" on a waiting prompt (R48): the Router's send now, naming the entry and
 * its version. The TUI shows the reason of a refusal itself, because this call declares 409.
 */
async function answerInboxUpdate(
  context: DrivingRouteContext,
  sessionId: string,
  inboxId: string,
  request: Request,
): Promise<Response> {
  const body = await readBody(request, InboxUpdateBody);
  if (body === undefined) return refused(context, 400, "The change to the queued prompt could not be read", false);
  const driving = context.driving;
  if (driving === undefined) return refused(context, 400, "Driving is off on this screen", false);
  if (body.delivery === "queue") {
    // Already waiting: nothing to send, and nothing changes.
    return driving.waitingPrompts(sessionId).some((entry) => entry.inboxId === inboxId)
      ? new Response(null, { status: 204 })
      : refused(context, 409, "That queued prompt is not one this screen holds; nothing was sent", false);
  }
  const answer = await driving.changeQueuedPrompt(sessionId, inboxId, "sendNow");
  if (answer.kind === "recorded") return new Response(null, { status: 204 });
  return answer.kind === "mayHaveBeenSent"
    ? refuse(409, "MayHaveBeenSent", answer.reason)
    : refused(context, 409, answer.reason, false);
}

/**
 * The queue bar's delete, and its undo (R48). The unchanged TUI sends both as this one call (its
 * undo puts the text back in the composer itself first), so both are the Router's delete, naming
 * the entry and its version. The TUI shows only its own words for a failure here, so our notice
 * carries the reason (P11.2).
 */
async function answerInboxDelete(context: DrivingRouteContext, sessionId: string, inboxId: string): Promise<Response> {
  const driving = context.driving;
  if (driving === undefined) return refused(context, 400, "Driving is off on this screen", true);
  const answer = await driving.changeQueuedPrompt(sessionId, inboxId, "delete");
  // The screen is told the entry left when the change is on record (`open-code-shim.ts`,
  // `onQueueEntryRemoved`), the same way for an answer now, a late one, or one asked about.
  if (answer.kind === "recorded") return new Response(null, { status: 204 });
  if (answer.kind === "mayHaveBeenSent") {
    notify(context, { title: "The queued prompt may have been deleted", message: answer.reason, variant: "warning" });
    return refuse(400, "MayHaveBeenSent", answer.reason);
  }
  return refused(context, 400, answer.reason, true);
}

async function answerPrompt(context: DrivingRouteContext, sessionId: string, request: Request): Promise<Response> {
  const body = await readBody(request, PromptBody);
  if (body === undefined) return refused(context, 400, "The prompt could not be read", false);
  const cap = context.daily.capabilities(sessionId);
  // The composer sends an unknown slash verb as plain text. Never pass it to the agent.
  const slash = /^\/([a-zA-Z0-9][a-zA-Z0-9._:-]*)(?:\s|$)/.exec(body.text.trimStart());
  if (slash && (!safeCommand(slash[1]) || !cap?.commands.includes(slash[1])))
    return refused(context, 400, "This command is not available on the remote agent", true);
  let content;
  try {
    content = validatePromptParts(body, cap);
  } catch (error) {
    return refused(context, 400, error instanceof Error ? error.message : "Invalid prompt parts", true);
  }
  const display = formatPromptDisplayText(content.parts);
  const driving = context.driving;
  if (driving === undefined) return refused(context, 400, "Driving is off on this screen", false);
  const rowId = body.id ?? undefined;
  if (rowId === undefined) return refused(context, 400, "The prompt carries no row id", false);
  const delivery = body.delivery === "queue" ? "queue" : "sendNow";
  const selection = context.daily.selection(sessionId);
  const answer = await driving.sendPrompt({
    sessionId,
    rowId,
    text: body.text,
    delivery,
    content,
    selection,
    bounds: cap?.sizeBounds ?? undefined,
  });
  if (answer.kind === "recorded")
    context.trace({
      kind: "prompt-recorded",
      sessionId,
      commandId: answer.commandId,
      receipt: answer.receipt.toString(),
    });
  // R44 returns only the text. Skills and attachments have to be selected again.
  if (content.parts.length > 1 && answer.kind !== "recorded" && answer.kind !== "askBeforeLargeSend")
    notify(context, {
      title: "Check the composer",
      message: "Only text can be restored. Select skills and attachments again.",
      variant: "warning",
    });
  switch (answer.kind) {
    case "recorded": {
      // The time the screen sent it, not after the Gateway answered: the queue bar (`/inbox`)
      // and the screen's expected projection carry the same time (review R1, R53).
      const created = answer.queuedAtMs;
      const row = {
        id: rowId,
        sessionID: sessionId,
        time: { created },
        type: "user",
        payload: { text: sanitizeTerminalText(display, { singleLine: delivery === "queue" }) },
        delivery: body.delivery ?? "steer",
      } satisfies SessionInboxUser;
      // "Queued" under the TUI's own id, so its outbox settles (P10.1b), unless the Router's row
      // already took the place of the TUI's row.
      if (answer.showQueuedRow) {
        context.onQueuedPromptShown?.(sessionId, row);
        context.events.publishQueuedPrompt(sessionId, row);
      }
      return Response.json({ data: row });
    }
    case "askBeforeLargeSend":
      return refuse(
        409,
        "LargePrompt",
        `This prompt is ${Math.ceil(answer.encodedBytes / 1024)} KiB, so it goes up in pieces and acts on whatever the session is doing when the upload finishes. Press Enter again to send it.`,
      );
    case "refused":
      return refused(context, 409, answer.reason, false);
    case "mayHaveBeenSent":
      return refuse(409, "MayHaveBeenSent", answer.reason);
    case "unavailable":
      return refused(context, 400, answer.reason, false);
    default:
      return assertNever(answer);
  }
}

async function answerInterrupt(context: DrivingRouteContext, sessionId: string): Promise<Response> {
  const driving = context.driving;
  if (driving === undefined) return refused(context, 400, "Driving is off on this screen", true);
  const answer = await driving.stopRunningTurn(sessionId);
  // The TUI drops this call's answer, so the screen is told here.
  switch (answer.kind) {
    case "stopRecorded":
      notify(context, { title: "Stop sent", message: "The Router has the stop on record", variant: "info" });
      return Response.json({ interrupted: true });
    case "stopping":
      notify(context, { title: "Stopping…", message: answer.reason, variant: "warning" });
      return Response.json({ interrupted: false });
    case "refused":
    case "unavailable":
      return refused(context, 400, answer.reason, true);
    default:
      return assertNever(answer);
  }
}

/**
 * Our plugin's stop (R46): two presses counted against `turnId`, the turn the shim named as
 * running. Sent only while that turn is still the running one; the plugin shows the answer.
 */
export async function answerPluginInterrupt(
  context: DrivingRouteContext,
  sessionId: string,
  turnId: string,
): Promise<PluginInterruptResponse> {
  const driving = context.driving;
  if (driving === undefined) return { kind: "refused", message: "Driving is off on this screen" };
  if (!context.sessionAttached(sessionId)) return { kind: "refused", message: "Session is outside this attachment" };
  const answer = await driving.stopRunningTurn(sessionId, turnId);
  context.trace({ kind: "plugin-interrupt", sessionId, turnId, answer: answer.kind });
  switch (answer.kind) {
    case "stopRecorded":
      notify(context, { title: "Stop sent", message: "The Router has the stop on record", variant: "info" });
      return { kind: "stopRecorded" };
    case "stopping":
      return { kind: "stopping", message: answer.reason };
    case "refused":
    case "unavailable":
      context.countRefusal();
      return { kind: "refused", message: answer.reason };
    default:
      return assertNever(answer);
  }
}

async function answerRename(context: DrivingRouteContext, sessionId: string, request: Request): Promise<Response> {
  const body = await readBody(request, UpdateBody);
  if (body === undefined) return refused(context, 400, "The change could not be read", false);
  if (
    body.title === undefined ||
    body.metadata !== undefined ||
    body.permissions !== undefined ||
    body.archived !== undefined
  ) {
    return refused(context, 400, "Only the session's title can be changed from this screen", true);
  }
  const driving = context.driving;
  if (driving === undefined) return refused(context, 400, "Driving is off on this screen", true);
  const title = body.title.trim();
  const answer = await driving.rename(sessionId, title);
  if (answer.kind === "recorded") {
    context.applyRenamed(sessionId, title);
    return new Response(null, { status: 204 });
  }
  return commandFailure(context, answer);
}

async function answerFork(context: DrivingRouteContext, sessionId: string, request: Request): Promise<Response> {
  const body = await readBody(request, ForkBody);
  if (body === undefined) return refused(context, 400, "The fork could not be read", false);
  const driving = context.driving;
  if (driving === undefined) return refused(context, 400, "Driving is off on this screen", false);
  // The TUI names its own row; the Router cuts at its own item, which only the loaded page knows.
  const selectedRow = body.before ?? undefined;
  const cutItemId = selectedRow === undefined ? undefined : context.routerItemIdFor(sessionId, selectedRow);
  if (selectedRow !== undefined && cutItemId === undefined) {
    return refused(
      context,
      400,
      "The selected message is not one this screen loaded from the Router; nothing was sent. Reload the session or fork it whole",
      false,
    );
  }
  const answer = await driving.fork(sessionId, cutItemId);
  if (answer.kind !== "recorded") return commandFailure(context, answer);
  // R57: the TUI navigates into the session a fork answers with, so success is answered only with
  // a session the Router made and this screen has opened; never with one it cannot show.
  const onRecord = `The Router has the fork on record (event ${answer.receipt.toString()})`;
  if (answer.effect.kind !== "forked") {
    return refused(context, 400, `${onRecord}, but it named no new session; open it from the session list`, false);
  }
  const opened = await context.openForkedSession(answer.effect.sessionId).catch((): undefined => undefined);
  if (opened === undefined) {
    return refused(
      context,
      400,
      `${onRecord}, but this screen could not open the new session ${answer.effect.sessionId}; open it from the session list`,
      false,
    );
  }
  context.trace({ kind: "fork-opened", sessionId, forkedSessionId: opened.id });
  return Response.json({ data: opened });
}

function commandFailure(context: DrivingRouteContext, answer: Exclude<CommandAnswer, { kind: "recorded" }>): Response {
  switch (answer.kind) {
    case "refused":
    case "unavailable":
      return refused(context, 400, answer.reason, false);
    case "mayHaveBeenSent":
      return refuse(400, "MayHaveBeenSent", answer.reason);
    default:
      return assertNever(answer);
  }
}

function refused(
  context: DrivingRouteContext,
  status: number,
  message: string,
  showNotice: boolean,
  repeatNotice = false,
): Response {
  context.countRefusal();
  context.trace({ kind: "write-refused", status, message });
  if (showNotice) {
    const show = (): void => notify(context, { title: "Refused on this screen", message, variant: "warning" });
    show();
    if (repeatNotice) context.scheduleNotice?.(50, show);
  }
  return refuse(status, status === 404 ? "NotFound" : status === 409 ? "Conflict" : "BadRequest", message);
}

function notify(context: DrivingRouteContext, notice: DrivingNotice): void {
  context.events.showNotice(
    { ...notice, message: sanitizeTerminalText(notice.message, { singleLine: true }) },
    context.now(),
  );
}

async function readBody<S extends Schema.ConstraintDecoder<unknown>>(
  request: Request,
  schema: S,
): Promise<S["Type"] | undefined> {
  try {
    return Schema.decodeUnknownSync(schema)(await request.json());
  } catch {
    return undefined;
  }
}

function assertNever(value: never): never {
  throw new Error(`Unhandled driving answer: ${JSON.stringify(value)}`);
}
