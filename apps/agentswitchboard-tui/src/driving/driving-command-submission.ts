import { portableSha256Hex } from "#app/session/portable-sha256-digest";
import {
  COMMAND_INLINE_MAX_BYTES,
  COMMAND_REQUEST_MAX_BYTES,
  encodedRequestBytes,
  mintCommandId,
  promptRequest,
  slashCommandRequest,
  type PromptSelection,
  type PromptDelivery,
} from "#app/driving/command-request-builders";
import { checkPromptAgainstSizeBounds, type AgentSizeBounds } from "#app/driving/agent-size-bounds";
import { formatPromptDisplayText, type ValidatedParts } from "#app/driving/prompt-parts-validation";
import { sanitizeTerminalText } from "#app/session/terminal-text-sanitizer";
import type {
  PromptAnswer,
  SessionDrivingOptions,
  CommandAnswer,
  CommandState,
  BoundedCall,
} from "#app/driving/session-driving-controller";
import type { QueuedPromptList } from "#app/driving/queued-prompt-list";
import type { CommandVerdict } from "#app/driving/command-outcome-reading";
import type { RouterCommandRequest, GatewayCommandResult } from "#gateway/transport/gateway-client";
export interface PromptSubmission {
  readonly sessionId: string;
  readonly rowId: string;
  readonly text: string;
  readonly delivery: PromptDelivery;
  readonly content?: ValidatedParts;
  readonly selection?: PromptSelection;
  readonly bounds?: AgentSizeBounds;
}
export type SlashSubmission = Omit<PromptSubmission, "rowId" | "delivery"> & { readonly name: string };
interface SubmissionHooks {
  readonly waiting: QueuedPromptList;
  track(id: string, sessionId: string, purpose: "prompt", state: CommandState): void;
  callWithinBound(send: () => Promise<GatewayCommandResult>): Promise<BoundedCall>;
  settleLater(id: string, sessionId: string, purpose: "prompt", later: Promise<CommandVerdict>): void;
  submitSlash(sessionId: string, request: RouterCommandRequest): Promise<CommandAnswer>;
}
const LARGE_SEND_ASK_HOLDS_MS = 60_000;
export class DrivingCommandSubmission {
  private readonly largeSendAsks = new Map<string, { readonly textDigest: string; readonly holdsUntilMs: number }>();
  constructor(
    private readonly options: SessionDrivingOptions,
    private readonly hooks: SubmissionHooks,
  ) {}
  async sendSlash(input: SlashSubmission): Promise<CommandAnswer> {
    const nowMs = this.options.clock.now();
    const request = slashCommandRequest({
      ...input,
      parts: input.content?.parts,
      commandId: mintCommandId(nowMs, this.options.randomBytes),
      nowMs,
    });
    const encodedBytes = encodedRequestBytes(request);
    if (encodedBytes > COMMAND_INLINE_MAX_BYTES)
      return { kind: "refused", reason: "Slash commands must fit in 384 KiB" };
    const reason = checkPromptAgainstSizeBounds(
      {
        encodedBytes,
        attachmentBytes: input.content?.attachmentBytes ?? 0,
        partCount: input.content?.parts.length ?? 1,
      },
      input.bounds,
    );
    if (reason) return { kind: "refused", reason };
    return this.hooks.submitSlash(input.sessionId, request);
  }
  async sendPrompt(input: PromptSubmission): Promise<PromptAnswer> {
    const port = this.options.port;
    if (port === undefined)
      return { kind: "unavailable", reason: "Driving needs the Gateway; this screen has none behind it" };
    if (input.text.trim().length === 0 && (input.content?.parts.length ?? 1) === 1)
      return { kind: "refused", reason: "The prompt is empty" };
    const nowMs = this.options.clock.now();
    const commandId = mintCommandId(nowMs, this.options.randomBytes);
    const request = promptRequest({
      ...input,
      parts: input.content?.parts,
      commandId,
      displayAlias: input.rowId,
      nowMs,
    });
    const encodedBytes = encodedRequestBytes(request);
    if (encodedBytes > COMMAND_REQUEST_MAX_BYTES) {
      return {
        kind: "refused",
        reason: `The prompt is ${mebibytes(encodedBytes)} MiB; the largest this screen sends is ${mebibytes(COMMAND_REQUEST_MAX_BYTES)} MiB. Nothing was sent.`,
      };
    }
    const hasStructuredParts = request.action.parts.some((part) => part.kind !== "text");
    if (input.bounds || hasStructuredParts) {
      const reason = checkPromptAgainstSizeBounds(
        { encodedBytes, partCount: request.action.parts.length, attachmentBytes: input.content?.attachmentBytes ?? 0 },
        input.bounds,
      );
      if (reason) return { kind: "refused", reason };
    }
    const display = input.content ? formatPromptDisplayText(input.content.parts) : input.text;
    if (
      encodedBytes > COMMAND_INLINE_MAX_BYTES &&
      !this.largeSendConfirmed(input.sessionId, JSON.stringify(request.action), nowMs)
    ) {
      return { kind: "askBeforeLargeSend", encodedBytes };
    }
    const { settings, parts } = request.action;
    this.options.trace({
      kind: "prompt-submission",
      commandId,
      sessionId: input.sessionId,
      model: settings.model ?? "",
      mode: settings.mode ?? "",
      effort: settings.effort ?? "",
      parts: parts.map((part) => part.kind).join(","),
    });
    this.options.echoRows.expect(input.sessionId, input.rowId, sanitizeTerminalText(display));
    this.hooks.track(commandId, input.sessionId, "prompt", "sending");
    const call = await this.hooks.callWithinBound(() => port.submit(input.sessionId, request, this.options.lifetime));
    if (call.kind === "boundPassed") {
      this.options.echoRows.forget(input.sessionId, input.rowId);
      this.hooks.track(commandId, input.sessionId, "prompt", "unknown");
      this.hooks.settleLater(commandId, input.sessionId, "prompt", call.later);
      return { kind: "mayHaveBeenSent", commandId, reason: mayHaveBeenSent("no answer within 10 s") };
    }
    const verdict = call.verdict;
    if (verdict.kind === "recorded") {
      // False when the Router's row for it already landed before this answer: it is no longer
      // waiting anywhere, so it never joins the waiting list (R47, R48).
      const showQueuedRow = this.options.echoRows.markRecorded(input.sessionId, input.rowId);
      if (showQueuedRow && input.delivery === "queue" && verdict.effect.kind === "queued") {
        this.hooks.waiting.add(input.sessionId, {
          inboxId: input.rowId,
          targetRequestId: commandId,
          version: verdict.effect.version,
          text: display,
          queuedAtMs: nowMs,
        });
      }
      this.hooks.track(commandId, input.sessionId, "prompt", "recorded");
      return { kind: "recorded", commandId, receipt: verdict.receipt, showQueuedRow, queuedAtMs: nowMs };
    }
    // The TUI rolls its own row back on any failure; a later Router row shows as itself.
    this.options.echoRows.forget(input.sessionId, input.rowId);
    switch (verdict.kind) {
      case "notAdmitted":
        this.hooks.track(commandId, input.sessionId, "prompt", "notAdmitted");
        return {
          kind: "refused",
          reason: "Not sent: the Router did not admit this prompt. Your text is back in the composer.",
        };
      case "refused":
        this.hooks.track(commandId, input.sessionId, "prompt", "refused");
        return { kind: "refused", reason: `Not sent: ${verdict.reason}. Your text is back in the composer.` };
      case "unknown":
        this.hooks.track(commandId, input.sessionId, "prompt", "unknown");
        return { kind: "mayHaveBeenSent", commandId, reason: mayHaveBeenSent(verdict.reason) };
      default:
        return assertNever(verdict);
    }
  }

  private largeSendConfirmed(sessionId: string, text: string, nowMs: number): boolean {
    const textDigest = portableSha256Hex(text);
    const asked = this.largeSendAsks.get(sessionId);
    if (asked !== undefined && asked.textDigest === textDigest && nowMs <= asked.holdsUntilMs) {
      this.largeSendAsks.delete(sessionId);
      return true;
    }
    this.largeSendAsks.set(sessionId, { textDigest, holdsUntilMs: nowMs + LARGE_SEND_ASK_HOLDS_MS });
    return false;
  }
}
export function mayHaveBeenSent(reason: string): string {
  return `May have been sent: ${reason}. It will not be sent again by itself; the screen asks what happened after a reconnect.`;
}

function mebibytes(bytes: number): string {
  return (bytes / (1024 * 1024)).toFixed(1);
}

function assertNever(value: never): never {
  throw new Error(`Unhandled driving variant: ${JSON.stringify(value)}`);
}
