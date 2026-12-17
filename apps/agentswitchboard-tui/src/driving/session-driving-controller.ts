import { createHash } from "node:crypto";
import type {
  GatewayCommandResult,
  RouterCommandRequest,
} from "#gateway/transport/gateway-client";
import type { CompositionTrace } from "#app/launch/launch-transport";
import {
  COMMAND_INLINE_MAX_BYTES,
  COMMAND_REQUEST_MAX_BYTES,
  deleteQueuedRequest,
  encodedRequestBytes,
  forkRequest,
  interruptRequest,
  mintCommandId,
  promptRequest,
  pullBackQueuedRequest,
  renameRequest,
  sendQueuedNowRequest,
  type PromptDelivery,
} from "#app/driving/command-request-builders";
import {
  readCommandVerdict,
  type CommandVerdict,
  type RecordedEffect,
} from "#app/driving/command-outcome-reading";
import { summarizeSessionDriving } from "#app/driving/driving-status-summary";
import type { PromptEchoRows } from "#app/driving/prompt-echo-rows";
import { QueuedPromptList, type QueuedPrompt } from "#app/driving/queued-prompt-list";
import type { PluginSessionDriving } from "#app/plugins/generated-plugin-contract";

/** A17: each call is answered within this bound, or answered "may have been sent". */
export const CALL_BOUND_MS = 10_000;

/** How long a person's "yes, send it in pieces" (a second Enter on the same text) holds (R50). */
const LARGE_SEND_ASK_HOLDS_MS = 60_000;

/** The Gateway's driving calls for one session of this attachment (`R42`–`R44`, `R49`). */
export interface SessionDrivingPort {
  submit(sessionId: string, request: RouterCommandRequest, signal: AbortSignal): Promise<GatewayCommandResult>;
  interrupt(sessionId: string, request: RouterCommandRequest, signal: AbortSignal): Promise<GatewayCommandResult>;
  status(sessionId: string, commandId: string, signal: AbortSignal): Promise<GatewayCommandResult>;
}

/** The screen's one clock, created where the attachment starts and passed down. */
export interface DrivingClock {
  now(): number;
  /** Resolves once `CALL_BOUND_MS` has passed from the call. */
  callBoundPassed(): Promise<void>;
}

export interface DrivingNotice {
  readonly title: string;
  readonly message: string;
  readonly variant: "info" | "success" | "warning" | "error";
}

export type CommandPurpose = "prompt" | "stop" | "rename" | "fork" | "queueChange";

/** What the person asked of a waiting prompt (R48). */
export type QueueChangeKind = "sendNow" | "delete" | "pullBack";

/** Where one command this screen sent stands (R43); a command is never resent by itself. */
export type CommandState = "sending" | "recorded" | "refused" | "notAdmitted" | "unknown";

export interface TrackedCommand {
  readonly commandId: string;
  readonly sessionId: string;
  readonly purpose: CommandPurpose;
  readonly state: CommandState;
}

export type PromptAnswer =
  | {
      readonly kind: "recorded";
      readonly commandId: string;
      readonly receipt: bigint;
      readonly showQueuedRow: boolean;
      /** When the screen sent the prompt: its row's one time, wherever the row is shown. */
      readonly queuedAtMs: number;
    }
  | { readonly kind: "askBeforeLargeSend"; readonly encodedBytes: number }
  | { readonly kind: "refused"; readonly reason: string }
  | { readonly kind: "mayHaveBeenSent"; readonly commandId: string; readonly reason: string }
  | { readonly kind: "unavailable"; readonly reason: string };

export type StopAnswer =
  | { readonly kind: "stopRecorded"; readonly turnId: string; readonly receipt: bigint }
  | { readonly kind: "stopping"; readonly turnId: string; readonly reason: string }
  | { readonly kind: "refused"; readonly reason: string }
  | { readonly kind: "unavailable"; readonly reason: string };

export type CommandAnswer =
  | {
      readonly kind: "recorded";
      readonly commandId: string;
      readonly receipt: bigint;
      /** What the Router says the command did: the session a fork made (R57), a queue change. */
      readonly effect: RecordedEffect;
    }
  | { readonly kind: "refused"; readonly reason: string }
  | { readonly kind: "mayHaveBeenSent"; readonly commandId: string; readonly reason: string }
  | { readonly kind: "unavailable"; readonly reason: string };

export interface SessionDrivingOptions {
  /** Absent where no Gateway stands behind the screen (the in-process fixture). */
  readonly port: SessionDrivingPort | undefined;
  readonly clock: DrivingClock;
  readonly randomBytes: (count: number) => Uint8Array;
  readonly echoRows: PromptEchoRows;
  readonly notify: (notice: DrivingNotice) => void;
  readonly trace: CompositionTrace;
  /** Ends every call still running when the screen closes. */
  readonly lifetime: AbortSignal;
}

type BoundedCall =
  | { readonly kind: "answered"; readonly verdict: CommandVerdict }
  | { readonly kind: "boundPassed"; readonly later: Promise<CommandVerdict> };

interface PendingStop {
  readonly turnId: string;
  readonly commandId: string;
  state: "sending" | "recorded" | "unknown";
}

const NO_GATEWAY = "Driving needs the Gateway; this screen has none behind it";

/**
 * The screen's driving (M4, gw/DEL-05 slice 3): one request id per thing the person does, saved
 * before it is sent and sent once (R42); every call answered within the bound, honestly (R44);
 * a command whose fate is unknown asked about by its id after a reconnect, never resent (R43);
 * a stop only for the Router-named running turn, and never a second while one is unanswered (R46).
 */
export class SessionDrivingController {
  private readonly commands = new Map<string, TrackedCommand>();
  private readonly runningTurns = new Map<string, string>();
  private readonly pendingStops = new Map<string, PendingStop>();
  private readonly largeSendAsks = new Map<string, { readonly textDigest: string; readonly holdsUntilMs: number }>();
  private readonly waiting = new QueuedPromptList();
  private readonly changeListeners: ((sessionId: string) => void)[] = [];
  /** Each queue change not yet settled, by its command id: the entry it names and what it asks. */
  private readonly queueChanges = new Map<string, PendingQueueChange>();
  private readonly queueRemovedListeners: QueueEntryRemovedListener[] = [];

  constructor(private readonly options: SessionDrivingOptions) {
    // A queued prompt whose Router row landed is no longer waiting (R48).
    options.echoRows.onRowLanded((sessionId, rowId) => {
      if (this.waiting.remove(sessionId, rowId)) this.changed(sessionId);
    });
  }

  get drivingAvailable(): boolean {
    return this.options.port !== undefined;
  }

  commandStates(): readonly TrackedCommand[] {
    return [...this.commands.values()];
  }

  runningTurn(sessionId: string): string | undefined {
    return this.runningTurns.get(sessionId);
  }

  /** The prompts this screen queued that still wait in the session's waiting list (R48). */
  waitingPrompts(sessionId: string): readonly QueuedPrompt[] {
    return this.waiting.list(sessionId);
  }

  /** Where the screen's commands for the session stand, for our plugin's status bar (R44, R46, R48). */
  drivingState(sessionId: string): PluginSessionDriving {
    const stop = this.pendingStops.get(sessionId);
    return summarizeSessionDriving({
      sessionId,
      commands: [...this.commands.values()].filter((command) => command.sessionId === sessionId),
      pendingStop: stop === undefined ? undefined : { state: stop.state },
      queuedCount: this.waiting.count(sessionId),
      runningTurnId: this.runningTurns.get(sessionId),
    });
  }

  /** Tells `listener` each time a session's driving state may have changed. */
  onDrivingChange(listener: (sessionId: string) => void): void {
    this.changeListeners.push(listener);
  }

  /** Follows the Router's turn for a session from its observation (R46). */
  noteTurn(sessionId: string, status: "busy" | "idle", turnId: string | undefined): void {
    if (status === "idle") {
      this.runningTurns.delete(sessionId);
      this.pendingStops.delete(sessionId);
      this.changed(sessionId);
      return;
    }
    if (turnId === undefined) return;
    this.runningTurns.set(sessionId, turnId);
    if (this.pendingStops.get(sessionId)?.turnId !== turnId) this.pendingStops.delete(sessionId);
    this.changed(sessionId);
  }

  /** After a reconnect a stop is refused until the session's running turn is named again (R46). */
  forgetRunningTurn(sessionId: string): void {
    this.runningTurns.delete(sessionId);
    this.changed(sessionId);
  }

  async sendPrompt(input: {
    readonly sessionId: string;
    readonly rowId: string;
    readonly text: string;
    readonly delivery: PromptDelivery;
  }): Promise<PromptAnswer> {
    const port = this.options.port;
    if (port === undefined) return { kind: "unavailable", reason: NO_GATEWAY };
    if (input.text.trim().length === 0) return { kind: "refused", reason: "The prompt is empty" };
    const nowMs = this.options.clock.now();
    const commandId = mintCommandId(nowMs, this.options.randomBytes);
    const request = promptRequest({ ...input, commandId, displayAlias: input.rowId, nowMs });
    const encodedBytes = encodedRequestBytes(request);
    if (encodedBytes > COMMAND_REQUEST_MAX_BYTES) {
      return {
        kind: "refused",
        reason: `The prompt is ${mebibytes(encodedBytes)} MiB; the largest this screen sends is ${mebibytes(COMMAND_REQUEST_MAX_BYTES)} MiB. Nothing was sent.`,
      };
    }
    if (encodedBytes > COMMAND_INLINE_MAX_BYTES && !this.largeSendConfirmed(input.sessionId, input.text, nowMs)) {
      return { kind: "askBeforeLargeSend", encodedBytes };
    }
    this.options.echoRows.expect(input.sessionId, input.rowId, input.text);
    this.track(commandId, input.sessionId, "prompt", "sending");
    const call = await this.callWithinBound(() => port.submit(input.sessionId, request, this.options.lifetime));
    if (call.kind === "boundPassed") {
      this.options.echoRows.forget(input.sessionId, input.rowId);
      this.track(commandId, input.sessionId, "prompt", "unknown");
      this.settleLater(commandId, input.sessionId, "prompt", call.later);
      return { kind: "mayHaveBeenSent", commandId, reason: mayHaveBeenSent("no answer within 10 s") };
    }
    const verdict = call.verdict;
    if (verdict.kind === "recorded") {
      // False when the Router's row for it already landed before this answer: it is no longer
      // waiting anywhere, so it never joins the waiting list (R47, R48).
      const showQueuedRow = this.options.echoRows.markRecorded(input.sessionId, input.rowId);
      if (showQueuedRow && input.delivery === "queue" && verdict.effect.kind === "queued") {
        this.waiting.add(input.sessionId, {
          inboxId: input.rowId,
          targetRequestId: commandId,
          version: verdict.effect.version,
          text: input.text,
          queuedAtMs: nowMs,
        });
      }
      this.track(commandId, input.sessionId, "prompt", "recorded");
      return { kind: "recorded", commandId, receipt: verdict.receipt, showQueuedRow, queuedAtMs: nowMs };
    }
    // The TUI rolls its own row back on any failure; a later Router row shows as itself.
    this.options.echoRows.forget(input.sessionId, input.rowId);
    switch (verdict.kind) {
      case "notAdmitted":
        this.track(commandId, input.sessionId, "prompt", "notAdmitted");
        return { kind: "refused", reason: "Not sent: the Router did not admit this prompt. Your text is back in the composer." };
      case "refused":
        this.track(commandId, input.sessionId, "prompt", "refused");
        return { kind: "refused", reason: `Not sent: ${verdict.reason}. Your text is back in the composer.` };
      case "unknown":
        this.track(commandId, input.sessionId, "prompt", "unknown");
        return { kind: "mayHaveBeenSent", commandId, reason: mayHaveBeenSent(verdict.reason) };
      default:
        return assertNever(verdict);
    }
  }

  /**
   * A stop for the session's running turn (R46). With `countedTurnId`, the turn our plugin
   * counted both presses against: refused unless it is still the running turn, so a press for
   * an earlier turn never stops a later one.
   */
  async stopRunningTurn(sessionId: string, countedTurnId?: string): Promise<StopAnswer> {
    const port = this.options.port;
    if (port === undefined) return { kind: "unavailable", reason: NO_GATEWAY };
    const turnId = this.runningTurns.get(sessionId);
    if (turnId === undefined) {
      return { kind: "refused", reason: "The running turn is not known yet; no stop was sent" };
    }
    if (countedTurnId !== undefined && countedTurnId !== turnId) {
      return { kind: "refused", reason: "The running turn changed between the presses; no stop was sent" };
    }
    const pending = this.pendingStops.get(sessionId);
    if (pending !== undefined && pending.turnId === turnId) {
      return pending.state === "recorded"
        ? { kind: "stopping", turnId, reason: "A stop for this turn is already on record; no second stop was sent" }
        : { kind: "stopping", turnId, reason: "Stopping… (not confirmed); no second stop was sent" };
    }
    const nowMs = this.options.clock.now();
    const commandId = mintCommandId(nowMs, this.options.randomBytes);
    const stop: PendingStop = { turnId, commandId, state: "sending" };
    this.pendingStops.set(sessionId, stop);
    this.track(commandId, sessionId, "stop", "sending");
    const request = interruptRequest(commandId, turnId, nowMs);
    const call = await this.callWithinBound(() => port.interrupt(sessionId, request, this.options.lifetime));
    const verdict = call.kind === "answered" ? call.verdict : undefined;
    if (verdict?.kind === "recorded") {
      stop.state = "recorded";
      this.track(commandId, sessionId, "stop", "recorded");
      return { kind: "stopRecorded", turnId, receipt: verdict.receipt };
    }
    if (verdict?.kind === "refused" || verdict?.kind === "notAdmitted") {
      if (this.pendingStops.get(sessionId) === stop) this.pendingStops.delete(sessionId);
      this.track(commandId, sessionId, "stop", verdict.kind);
      const reason = verdict.kind === "refused" ? verdict.reason : "the Router did not admit it";
      return { kind: "refused", reason: `Stop refused: ${reason}` };
    }
    // A stop whose answer is unknown stays "stopping (not confirmed)": never shown as stopped or
    // refused, and never sent again (R46).
    stop.state = "unknown";
    this.track(commandId, sessionId, "stop", "unknown");
    if (call.kind === "boundPassed") this.settleLater(commandId, sessionId, "stop", call.later);
    return { kind: "stopping", turnId, reason: "Stopping… (not confirmed)" };
  }

  async rename(sessionId: string, title: string): Promise<CommandAnswer> {
    const trimmed = title.trim();
    if (trimmed.length === 0) {
      return {
        kind: "refused",
        reason: "An empty title is refused: the session's title is the Router's, and this screen does not generate one",
      };
    }
    return this.sendCommand(sessionId, "rename", (commandId, nowMs) => renameRequest(commandId, trimmed, nowMs));
  }

  async fork(sessionId: string, cutMessageId: string | undefined): Promise<CommandAnswer> {
    return this.sendCommand(sessionId, "fork", (commandId, nowMs) => forkRequest(commandId, cutMessageId, nowMs));
  }

  /**
   * Sends now, deletes or pulls back a prompt this screen queued, naming the entry and the
   * version the screen holds (R48). The entry leaves the list only once the change is on
   * record; a refusal, an unknown fate or an entry this screen does not hold leaves it as it is.
   */
  async changeQueuedPrompt(sessionId: string, inboxId: string, change: QueueChangeKind): Promise<CommandAnswer> {
    const entry = this.waiting.find(sessionId, inboxId);
    if (entry === undefined) {
      return {
        kind: "refused",
        reason: "That queued prompt is not one this screen holds in the waiting list; nothing was sent",
      };
    }
    const build = QUEUE_CHANGE_REQUESTS[change];
    // The change's effect is applied when it is on record, whether that answer comes at once,
    // after the call bound, or from a status question after a reconnect (R43).
    return this.sendCommand(
      sessionId,
      "queueChange",
      (commandId, nowMs) => build(commandId, entry.targetRequestId, entry.version, nowMs),
      { inboxId, change },
    );
  }

  /** Tells `listener` each time a recorded queue change took an entry off the waiting list. */
  onQueueEntryRemoved(listener: QueueEntryRemovedListener): void {
    this.queueRemovedListeners.push(listener);
  }

  /**
   * Asks what happened to every command whose fate is unknown (R43), once each: a question, never
   * a send. "Cannot tell yet" and no answer keep it unknown, to ask again at the next reconnect.
   */
  async recheckUnknownCommands(): Promise<void> {
    const port = this.options.port;
    if (port === undefined) return;
    const unknown = [...this.commands.values()].filter((command) => command.state === "unknown");
    for (const command of unknown) {
      const call = await this.callWithinBound(() =>
        port.status(command.sessionId, command.commandId, this.options.lifetime),
      );
      if (call.kind === "answered") this.settle(command.commandId, command.sessionId, command.purpose, call.verdict);
    }
  }

  private async sendCommand(
    sessionId: string,
    purpose: "rename" | "fork" | "queueChange",
    build: (commandId: string, nowMs: number) => RouterCommandRequest,
    queueChange?: PendingQueueChange,
  ): Promise<CommandAnswer> {
    const port = this.options.port;
    if (port === undefined) return { kind: "unavailable", reason: NO_GATEWAY };
    const nowMs = this.options.clock.now();
    const commandId = mintCommandId(nowMs, this.options.randomBytes);
    const request = build(commandId, nowMs);
    if (queueChange !== undefined) this.queueChanges.set(commandId, queueChange);
    this.track(commandId, sessionId, purpose, "sending");
    const call = await this.callWithinBound(() => port.submit(sessionId, request, this.options.lifetime));
    if (call.kind === "boundPassed") {
      this.track(commandId, sessionId, purpose, "unknown");
      this.settleLater(commandId, sessionId, purpose, call.later);
      return { kind: "mayHaveBeenSent", commandId, reason: mayHaveBeenSent("no answer within 10 s") };
    }
    const verdict = call.verdict;
    switch (verdict.kind) {
      case "recorded":
        this.track(commandId, sessionId, purpose, "recorded");
        this.applyRecordedQueueChange(commandId, sessionId);
        return { kind: "recorded", commandId, receipt: verdict.receipt, effect: verdict.effect };
      case "notAdmitted":
        this.queueChanges.delete(commandId);
        this.track(commandId, sessionId, purpose, "notAdmitted");
        return { kind: "refused", reason: `Not done: the Router did not admit the ${purposeNoun(purpose)}` };
      case "refused":
        this.queueChanges.delete(commandId);
        this.track(commandId, sessionId, purpose, "refused");
        return { kind: "refused", reason: `The ${purposeNoun(purpose)} was refused: ${verdict.reason}` };
      case "unknown":
        this.track(commandId, sessionId, purpose, "unknown");
        return { kind: "mayHaveBeenSent", commandId, reason: mayHaveBeenSent(verdict.reason) };
      default:
        return assertNever(verdict);
    }
  }

  /** The call's answer, or "bound passed" with the answer still to come; a failed call is unknown. */
  private async callWithinBound(call: () => Promise<GatewayCommandResult>): Promise<BoundedCall> {
    const answer = call().then(
      readCommandVerdict,
      (error: unknown): CommandVerdict => ({
        kind: "unknown",
        reason: `the Gateway call failed (${error instanceof Error ? error.message : String(error)})`,
      }),
    );
    const bound = this.options.clock.callBoundPassed().then(() => undefined);
    const first = await Promise.race([answer, bound]);
    return first === undefined ? { kind: "boundPassed", later: answer } : { kind: "answered", verdict: first };
  }

  private settleLater(
    commandId: string,
    sessionId: string,
    purpose: CommandPurpose,
    later: Promise<CommandVerdict>,
  ): void {
    void later.then((verdict) => {
      if (!this.options.lifetime.aborted) this.settle(commandId, sessionId, purpose, verdict);
    });
  }

  /** Records a late or asked-for answer and tells the person what became of the command. */
  private settle(commandId: string, sessionId: string, purpose: CommandPurpose, verdict: CommandVerdict): void {
    const label = purposeLabel(purpose);
    const stop = this.pendingStops.get(sessionId);
    const isPendingStop = purpose === "stop" && stop?.commandId === commandId;
    switch (verdict.kind) {
      case "recorded":
        if (isPendingStop && stop !== undefined) stop.state = "recorded";
        this.track(commandId, sessionId, purpose, "recorded");
        this.applyRecordedQueueChange(commandId, sessionId);
        this.options.notify({
          title: `${label} reached the Router`,
          message: `It is on record (event ${verdict.receipt.toString()}); it was not sent again.`,
          variant: "success",
        });
        return;
      case "notAdmitted":
      case "refused":
        if (isPendingStop) this.pendingStops.delete(sessionId);
        this.queueChanges.delete(commandId);
        this.track(commandId, sessionId, purpose, verdict.kind);
        this.options.notify({
          title: `${label} was not sent`,
          message: verdict.kind === "refused" ? verdict.reason : "The Router did not admit it; send it again if you want it.",
          variant: "warning",
        });
        return;
      case "unknown":
        return;
      default:
        assertNever(verdict);
    }
  }

  private largeSendConfirmed(sessionId: string, text: string, nowMs: number): boolean {
    const textDigest = createHash("sha256").update(text).digest("hex");
    const asked = this.largeSendAsks.get(sessionId);
    if (asked !== undefined && asked.textDigest === textDigest && nowMs <= asked.holdsUntilMs) {
      this.largeSendAsks.delete(sessionId);
      return true;
    }
    this.largeSendAsks.set(sessionId, { textDigest, holdsUntilMs: nowMs + LARGE_SEND_ASK_HOLDS_MS });
    return false;
  }

  private track(commandId: string, sessionId: string, purpose: CommandPurpose, state: CommandState): void {
    this.commands.set(commandId, { commandId, sessionId, purpose, state });
    this.options.trace({ kind: "driving-command", commandId, sessionId, purpose, state });
    this.changed(sessionId);
  }

  private changed(sessionId: string): void {
    for (const listener of this.changeListeners) listener(sessionId);
  }

  /**
   * The one place a recorded queue change takes effect (R48), however its answer arrived: the
   * entry leaves the waiting list once, and a deleted or pulled-back prompt's TUI row is forgotten
   * (a prompt sent now lands as the Router's row and settles the TUI's row then).
   */
  private applyRecordedQueueChange(commandId: string, sessionId: string): void {
    const pending = this.queueChanges.get(commandId);
    if (pending === undefined) return;
    this.queueChanges.delete(commandId);
    if (pending.change !== "sendNow") this.options.echoRows.forget(sessionId, pending.inboxId);
    if (!this.waiting.remove(sessionId, pending.inboxId)) return;
    this.changed(sessionId);
    for (const listener of this.queueRemovedListeners) listener(sessionId, pending.inboxId, pending.change);
  }
}

interface PendingQueueChange {
  readonly inboxId: string;
  readonly change: QueueChangeKind;
}

/** A recorded change took `inboxId` off the session's waiting list. */
export type QueueEntryRemovedListener = (sessionId: string, inboxId: string, change: QueueChangeKind) => void;

const QUEUE_CHANGE_REQUESTS: Readonly<
  Record<QueueChangeKind, (commandId: string, target: string, version: number, nowMs: number) => RouterCommandRequest>
> = {
  sendNow: sendQueuedNowRequest,
  delete: deleteQueuedRequest,
  pullBack: pullBackQueuedRequest,
};

function purposeNoun(purpose: "rename" | "fork" | "queueChange"): string {
  return purpose === "queueChange" ? "change to the queued prompt" : purpose;
}

/**
 * The screen's driving as the app runs it: the call bound waits on the screen's one clock, ids
 * draw on the platform's random source, and notices go to the screen's stream.
 */
export function createScreenDriving(options: {
  readonly port: SessionDrivingPort | undefined;
  readonly now: () => number;
  readonly echoRows: PromptEchoRows;
  readonly showNotice: (notice: DrivingNotice, created: number) => void;
  readonly trace: CompositionTrace;
  readonly lifetime: AbortSignal;
}): SessionDrivingController {
  const clock: DrivingClock = {
    now: options.now,
    callBoundPassed: () => Bun.sleep(CALL_BOUND_MS),
  };
  return new SessionDrivingController({
    port: options.port,
    clock,
    randomBytes: (count) => crypto.getRandomValues(new Uint8Array(count)),
    echoRows: options.echoRows,
    notify: (notice) => options.showNotice(notice, options.now()),
    trace: options.trace,
    lifetime: options.lifetime,
  });
}

function mayHaveBeenSent(reason: string): string {
  return `May have been sent: ${reason}. It will not be sent again by itself; the screen asks what happened after a reconnect.`;
}

function mebibytes(bytes: number): string {
  return (bytes / (1024 * 1024)).toFixed(1);
}

function purposeLabel(purpose: CommandPurpose): string {
  switch (purpose) {
    case "prompt":
      return "Your earlier prompt";
    case "stop":
      return "The stop";
    case "rename":
      return "The rename";
    case "fork":
      return "The fork";
    case "queueChange":
      return "The change to the queued prompt";
    default:
      return assertNever(purpose);
  }
}

function assertNever(value: never): never {
  throw new Error(`Unhandled driving variant: ${JSON.stringify(value)}`);
}
