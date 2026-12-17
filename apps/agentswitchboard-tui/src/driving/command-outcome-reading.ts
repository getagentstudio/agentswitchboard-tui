import { Schema } from "#gateway/effect-runtime";
import type { GatewayCommandResult } from "#gateway/transport/gateway-client";

/**
 * What one Gateway answer means for the person (R43, R44). Only `recorded` is success: the Router
 * saved the request and did not refuse it. `notAdmitted` is final and proves nothing was sent.
 * `refused` proves no effect and carries the reason, including a refusal the Router recorded (a
 * recorded refusal is a receipt, so the Gateway answers it "on record"). Everything else is
 * `unknown`: it may have been sent, is never resent by itself, and is asked about again by its id.
 */
export type CommandVerdict =
  | { readonly kind: "recorded"; readonly receipt: bigint; readonly effect: RecordedEffect }
  | { readonly kind: "notAdmitted" }
  | { readonly kind: "refused"; readonly reason: string }
  | { readonly kind: "unknown"; readonly reason: string };

/**
 * What a recorded command did, as the Router's ending names it (`command_reply.rs`
 * `CommandEnding`): a queued prompt's entry version (R48), a queue change (R48), or the session
 * a fork made (R57). Everything else the screen needs nothing more from.
 */
export type RecordedEffect =
  | { readonly kind: "none" }
  | { readonly kind: "queued"; readonly version: number }
  | { readonly kind: "queueReleased" }
  | { readonly kind: "queueDeleted" }
  | { readonly kind: "queuePulledBack"; readonly text: string }
  | { readonly kind: "forked"; readonly sessionId: string };

type Outcome = GatewayCommandResult["outcome"];

export function readCommandVerdict(result: GatewayCommandResult): CommandVerdict {
  const outcome = result.outcome;
  switch (outcome.kind) {
    case "onRecord":
      return (
        readRecordedReply(result.routerReply) ?? {
          kind: "recorded",
          receipt: outcome.receipt,
          effect: readRecordedEffect(result.routerReply),
        }
      );
    case "notAdmitted":
      return { kind: "notAdmitted" };
    case "refused":
      return { kind: "refused", reason: refusalReason(outcome.reason) };
    case "notTaken":
      return { kind: "refused", reason: notTakenReason(outcome.reason) };
    case "cancelled":
      return { kind: "refused", reason: "cancelled before the Router admitted it" };
    case "unknown":
      return { kind: "unknown", reason: unknownCause(outcome.cause) };
    case "unknownCommand":
      // No record is never taken as "not sent" by itself (R43): only "not admitted" proves that.
      return { kind: "unknown", reason: "the Gateway has no record of it yet" };
    case "cannotTellYet":
      return { kind: "unknown", reason: "the Router cannot tell yet" };
    case "unreachable":
      return { kind: "unknown", reason: "the Router is unreachable" };
    case "inFlight":
    case "waiting":
    case "staging":
    case "checkingStatus":
      return { kind: "unknown", reason: "still on its way to the Router" };
    case "read":
      return { kind: "refused", reason: "the Gateway answered with a read, not a command" };
    default:
      return assertNever(outcome);
  }
}

/** A command's reply, `CommandResponse::Answered` (Router `command_reply.rs`). */
const AnsweredCommand = Schema.Struct({
  kind: Schema.Literal("answered"),
  ending: Schema.Struct({
    kind: Schema.String,
    reason: Schema.optionalKey(Schema.String),
    next: Schema.optionalKey(Schema.String),
  }),
});

/** A status question's reply on record, `RequestStatusOutcome::OnRecord` (Router `command_reply.rs`). */
const AnsweredStanding = Schema.Struct({
  kind: Schema.Literal("answered"),
  outcome: Schema.Struct({
    kind: Schema.Literal("onRecord"),
    standing: Schema.String,
    refusal: Schema.optionalKey(Schema.String),
  }),
});

/**
 * What the Router's own reply says beneath an "on record" answer, when it says anything other than
 * success: a refusal it recorded, a request that expired, was cancelled, failed before it took
 * effect or was pulled back, or a claim whose answer was lost ("may have happened"). `undefined`
 * leaves the Gateway's "on record" standing as success.
 */
function readRecordedReply(routerReply: unknown): CommandVerdict | undefined {
  const command = decodeOrUndefined(AnsweredCommand, routerReply);
  if (command !== undefined) {
    const ending = command.ending;
    if (ending.kind === "refused") {
      return { kind: "refused", reason: routerRefusal(ending.reason, ending.next) };
    }
    if (ending.kind === "mayHaveHappened") return { kind: "unknown", reason: MAY_HAVE_HAPPENED };
    if (ending.kind === "beingDelivered") {
      return { kind: "refused", reason: "the queued prompt is already being delivered" };
    }
    if (ending.kind === "alreadyPlaced") {
      return { kind: "refused", reason: "the queued prompt is already in the session's history" };
    }
    return undefined;
  }
  const status = decodeOrUndefined(AnsweredStanding, routerReply);
  if (status === undefined) return undefined;
  switch (status.outcome.standing) {
    case "refused":
      return { kind: "refused", reason: routerRefusal(status.outcome.refusal, undefined) };
    case "expired":
      return { kind: "refused", reason: "it expired before the Router ran it" };
    case "cancelled":
      return { kind: "refused", reason: "it was cancelled before it ran" };
    case "failedBeforeEffect":
      return { kind: "refused", reason: "it failed before it took effect" };
    case "pulledBack":
      return { kind: "refused", reason: "it was pulled back from the queue" };
    case "mayHaveHappened":
      return { kind: "unknown", reason: MAY_HAVE_HAPPENED };
    default:
      return undefined;
  }
}

const MAY_HAVE_HAPPENED = "the Router handed it on but lost the agent's answer, so it may have happened";

/** The endings that say more than "saved" (Router `CommandEnding`, `QueueChange`, `ForkedSession`). */
const QueuedEnding = Schema.Struct({
  kind: Schema.Literal("queued"),
  version: Schema.Int.check(Schema.isGreaterThanOrEqualTo(1)),
});
const QueueChangedEnding = Schema.Struct({
  kind: Schema.Literal("queueChanged"),
  change: Schema.Union([
    Schema.Struct({ kind: Schema.Literals(["released", "deleted", "resumed"]) }),
    Schema.Struct({
      kind: Schema.Literal("pulledBack"),
      parts: Schema.Array(
        Schema.Union([
          Schema.Struct({ kind: Schema.Literal("text"), text: Schema.String }),
          Schema.Struct({ kind: Schema.Literal("byReference"), preview: Schema.String }),
        ]),
      ),
    }),
  ]),
});
const ForkedEnding = Schema.Struct({
  kind: Schema.Literal("forked"),
  child: Schema.Struct({ sessionId: Schema.String.check(Schema.isMinLength(1)) }),
});
const RecordedEnding = Schema.Struct({
  kind: Schema.Literal("answered"),
  ending: Schema.Union([QueuedEnding, QueueChangedEnding, ForkedEnding]),
});

/** What a recorded command did, from its Router reply; `none` when the reply names nothing more. */
function readRecordedEffect(routerReply: unknown): RecordedEffect {
  const reply = decodeOrUndefined(RecordedEnding, routerReply);
  if (reply === undefined) return { kind: "none" };
  const ending = reply.ending;
  switch (ending.kind) {
    case "queued":
      return { kind: "queued", version: ending.version };
    case "forked":
      return { kind: "forked", sessionId: ending.child.sessionId };
    case "queueChanged": {
      const change = ending.change;
      switch (change.kind) {
        case "released":
          return { kind: "queueReleased" };
        case "deleted":
          return { kind: "queueDeleted" };
        case "resumed":
          return { kind: "none" };
        case "pulledBack":
          // A body kept by reference returns as its preview; the whole body is a later read (R78).
          return {
            kind: "queuePulledBack",
            text: change.parts.map((part) => (part.kind === "text" ? part.text : part.preview)).join(""),
          };
        default:
          return assertNever(change);
      }
    }
    default:
      return assertNever(ending);
  }
}

/** The Router's refusal code and next move, kept as the Router named them. */
function routerRefusal(code: string | undefined, next: string | undefined): string {
  const refused = `the Router refused it (${code ?? "no reason given"})`;
  const move = next === undefined ? undefined : NEXT_MOVES[next] ?? next;
  return move === undefined ? refused : `${refused}; ${move}`;
}

/** The Router's `CommandNextMove`, in the person's words. */
const NEXT_MOVES: Readonly<Record<string, string>> = {
  refreshAndResend: "read the session again and send again",
  steerOrQueue: "a turn is running: steer it or queue",
  sendNewPrompt: "no turn is running: send a new prompt",
  queuePrompt: "queue the prompt instead",
  askAgainLater: "ask what happened again later",
  sendInPieces: "send the prompt in pieces",
  newRequestId: "send it again as a new request",
  sendMissingFirst: "send the missing prompt first",
  nothing: "nothing you can do changes this",
};

function decodeOrUndefined<S extends Schema.ConstraintDecoder<unknown>>(
  schema: S,
  raw: unknown,
): S["Type"] | undefined {
  try {
    return Schema.decodeUnknownSync(schema)(raw);
  } catch {
    return undefined;
  }
}

function refusalReason(reason: Extract<Outcome, { kind: "refused" }>["reason"]): string {
  switch (reason) {
    case "notAdmitted":
      return "the Router did not admit it";
    case "ticketRequired":
      return "this screen holds no permission to drive the session";
    case "badRequest":
      return "the Router could not read the request";
    case "identityNotCurrent":
      return "the session changed identity";
    case "noRoom":
      return "there is no room for it on the session's Mac";
    default:
      return assertNever(reason);
  }
}

function notTakenReason(reason: Extract<Outcome, { kind: "notTaken" }>["reason"]): string {
  switch (reason) {
    case "badRequest":
      return "the Gateway could not read the request";
    case "conflictingContent":
      return "its request id was already used with other content";
    case "alreadySettled":
      return "it was already settled";
    case "tooManyCommands":
      return "too many commands are on their way";
    case "emptyPrompt":
      return "the prompt is empty";
    case "tooManyStages":
      return "too many large prompts are being sent";
    case "noRoom":
      return "there is no room for it on the link";
    case "inlineSized":
      return "it is small enough to send in one call";
    default:
      return assertNever(reason);
  }
}

function unknownCause(cause: Extract<Outcome, { kind: "unknown" }>["cause"]): string {
  switch (cause) {
    case "linkDropped":
      return "the link dropped while it was sent";
    case "callBoundPassed":
      return "the Router did not answer in time";
    case "routerUnavailable":
      return "the Router was unavailable";
    case "stageAbandoned":
      return "its upload was abandoned";
    default:
      return assertNever(cause);
  }
}

function assertNever(value: never): never {
  throw new Error(`Unhandled command outcome: ${JSON.stringify(value)}`);
}
