import type { SessionInboxUser } from "#opencode-client";
import { Schema } from "#gateway/effect-runtime";
import type { CompositionTrace } from "#app/launch/launch-transport";
import type { OpenCodeStream } from "#app/opencode/open-code-stream";
import { refuse } from "#app/opencode/shim-plugin-rpc";
import type {
  CommandAnswer,
  DrivingNotice,
  SessionDrivingController,
} from "#app/driving/session-driving-controller";

/**
 * Every write the TUI makes to the shim (M4, gw/DEL-05 slice 3). The TUI's prompt, stop, rename
 * and fork go to the Router through the Gateway; its own model and agent selection is answered
 * only when it names the one Switchboard agent and model; rewind (R58), dangerous commands (R59)
 * and every other write are refused with a reason and nothing is forwarded.
 */
export interface DrivingRouteContext {
  /** Absent where the screen is built without driving (read-only tests). */
  readonly driving: SessionDrivingController | undefined;
  readonly events: OpenCodeStream;
  readonly trace: CompositionTrace;
  readonly sessionAttached: (sessionId: string) => boolean;
  /** The Router item behind a user row the screen loaded for the session, if it loaded it. */
  readonly routerItemIdFor: (sessionId: string, messageId: string) => string | undefined;
  /** Takes the Router's new title into the shim's session list and tells the screen (R56). */
  readonly applyRenamed: (sessionId: string, title: string) => void;
  readonly countRefusal: () => void;
  /** The screen's one clock. */
  readonly now: () => number;
}

const SWITCHBOARD = "switchboard";

const mention = Schema.Struct({
  start: Schema.Number,
  end: Schema.Number,
  text: Schema.String,
});
const PromptBody = Schema.Struct({
  id: Schema.optionalKey(Schema.NullOr(Schema.String)),
  text: Schema.String,
  files: Schema.optionalKey(Schema.Array(Schema.Unknown)),
  agents: Schema.optionalKey(Schema.Array(Schema.Struct({ name: Schema.String, mention: Schema.optionalKey(mention) }))),
  skills: Schema.optionalKey(Schema.Array(Schema.Unknown)),
  metadata: Schema.optionalKey(Schema.Unknown),
  delivery: Schema.optionalKey(Schema.Literals(["steer", "queue"])),
  resume: Schema.optionalKey(Schema.Unknown),
});
const UpdateBody = Schema.Struct({
  title: Schema.optionalKey(Schema.String),
  metadata: Schema.optionalKey(Schema.Unknown),
  permissions: Schema.optionalKey(Schema.Unknown),
  archived: Schema.optionalKey(Schema.Unknown),
});
const ForkBody = Schema.Struct({ before: Schema.optionalKey(Schema.NullOr(Schema.String)) });
const AgentBody = Schema.Struct({ agent: Schema.String });
const ModelBody = Schema.Struct({
  model: Schema.Struct({ id: Schema.String, providerID: Schema.String, variant: Schema.optionalKey(Schema.Unknown) }),
});

const REWIND = "Rewind (undo, redo and \"revert to here\") is refused in M4; no file or history was changed";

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
      return body?.agent === SWITCHBOARD
        ? new Response(null, { status: 204 })
        : refused(context, 400, "This session's agent is chosen on its Mac, not from this screen", false);
    }
    case "POST /model": {
      const body = await readBody(request, ModelBody);
      return body?.model.id === SWITCHBOARD && body.model.providerID === SWITCHBOARD
        ? new Response(null, { status: 204 })
        : refused(context, 400, "This session's model is chosen on its Mac, not from this screen", false);
    }
    case "POST /revert/stage":
    case "DELETE /revert":
    case "POST /revert/commit":
      return refused(context, 409, REWIND, true);
    case "DELETE ":
      return refused(context, 400, "Deleting a session is refused from this screen; the session was not removed", true);
    case "POST /shell":
      return refused(context, 400, "The shell is refused on this screen; nothing ran on either Mac", true);
    case "POST /command":
      return refused(context, 400, "Commands that run on the session's Mac are refused on this screen; nothing ran", true);
    case "POST /move":
    case "PUT /environment":
      return refused(context, 400, "Changing the session's folder, worktree or environment is refused on this screen", true);
    default:
      if (/^(PATCH|DELETE) \/inbox\/[^/]+$/.test(route)) {
        return refused(context, 409, "Changing the queue is not available on this screen yet; the queued prompt is unchanged", true);
      }
      return refused(context, 400, `${request.method} ${pathname} is not done from this screen in M4; nothing ran`, false);
  }
}

async function answerPrompt(context: DrivingRouteContext, sessionId: string, request: Request): Promise<Response> {
  const body = await readBody(request, PromptBody);
  if (body === undefined) return refused(context, 400, "The prompt could not be read", false);
  if ((body.files?.length ?? 0) > 0 || (body.skills?.length ?? 0) > 0) {
    return refused(context, 400, "Attachments and skills are not sent from this screen yet; send the text alone", false);
  }
  if (body.agents?.some((agent) => agent.name !== SWITCHBOARD) ?? false) {
    return refused(context, 400, "Agent mentions are not sent from this screen yet", false);
  }
  const driving = context.driving;
  if (driving === undefined) return refused(context, 400, "Driving is off on this screen", false);
  const rowId = body.id ?? undefined;
  if (rowId === undefined) return refused(context, 400, "The prompt carries no row id", false);
  const delivery = body.delivery === "queue" ? "queue" : "sendNow";
  const answer = await driving.sendPrompt({ sessionId, rowId, text: body.text, delivery });
  switch (answer.kind) {
    case "recorded": {
      const created = context.now();
      const row = {
        id: rowId,
        sessionID: sessionId,
        time: { created },
        type: "user",
        payload: { text: body.text },
        delivery: body.delivery ?? "steer",
      } satisfies SessionInboxUser;
      // "Queued" under the TUI's own id, so its outbox settles (P10.1b), unless the Router's row
      // already took the place of the TUI's row.
      if (answer.showQueuedRow) context.events.publishQueuedPrompt(sessionId, row);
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

async function answerRename(context: DrivingRouteContext, sessionId: string, request: Request): Promise<Response> {
  const body = await readBody(request, UpdateBody);
  if (body === undefined) return refused(context, 400, "The change could not be read", false);
  if (body.title === undefined || body.metadata !== undefined || body.permissions !== undefined || body.archived !== undefined) {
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
  if (answer.kind === "recorded") {
    // R57: the TUI opens the session a fork answers with. This screen cannot open a session the
    // Router made after it attached, so it never answers success with a session it cannot show.
    return refused(
      context,
      400,
      `The Router has the fork on record (event ${answer.receipt.toString()}), but this screen cannot open the new session yet; open it from the session list`,
      false,
    );
  }
  return commandFailure(context, answer);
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

function refused(context: DrivingRouteContext, status: number, message: string, showNotice: boolean): Response {
  context.countRefusal();
  context.trace({ kind: "write-refused", status, message });
  if (showNotice) notify(context, { title: "Refused on this screen", message, variant: "warning" });
  return refuse(status, status === 404 ? "NotFound" : status === 409 ? "Conflict" : "BadRequest", message);
}

function notify(context: DrivingRouteContext, notice: DrivingNotice): void {
  context.events.showNotice(notice, context.now());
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
