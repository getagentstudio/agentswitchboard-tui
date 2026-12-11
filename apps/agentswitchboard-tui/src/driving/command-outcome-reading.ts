import type { GatewayCommandResult } from "#gateway/transport/gateway-client";

/**
 * What one Gateway answer means for the person (R43, R44). Only `recorded` is success: the Router
 * saved the request. `notAdmitted` is final and proves nothing was sent. `refused` proves no effect
 * and carries the reason. Everything else is `unknown`: it may have been sent, is never resent by
 * itself, and is asked about again by its id.
 */
export type CommandVerdict =
  | { readonly kind: "recorded"; readonly receipt: bigint }
  | { readonly kind: "notAdmitted" }
  | { readonly kind: "refused"; readonly reason: string }
  | { readonly kind: "unknown"; readonly reason: string };

type Outcome = GatewayCommandResult["outcome"];

export function readCommandVerdict(result: GatewayCommandResult): CommandVerdict {
  const outcome = result.outcome;
  switch (outcome.kind) {
    case "onRecord":
      return { kind: "recorded", receipt: outcome.receipt };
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
