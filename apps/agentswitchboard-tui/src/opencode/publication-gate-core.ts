import type { TuiClockScheduler } from "#app/launch/tui-runtime-ports";
import type {
  FormInfo,
  PermissionRequest,
  SessionInboxUser,
  SessionMessageInfo,
} from "#opencode-client";
import {
  computeOwnedProjection,
  type OwnedSessionSnapshot,
} from "#app/plugins/canonical-projection";
import type {
  PluginSearchOpenEvent,
  PluginWitnessAnswerRequest,
} from "#app/plugins/generated-plugin-contract";
import type { TranscriptEvent } from "#app/session/session-attachment";
import { staleReasonEvicts } from "#app/plugins/switchboard-stage1/stale-reasons";
import {
  applyLiveEntryToScreenMessages,
  LiveEventBarrier,
  MessageReplacementTracker,
  type TextDeltaDecision,
} from "#app/opencode/publication-live-barrier";
import type { LoadGroup } from "#app/opencode/publication-load-group";
import { CursorLedger, type GatewayPageReader } from "#app/opencode/publication-paging";
import {
  WitnessTracker,
  type WitnessBinding,
  type WitnessChannel,
} from "#app/opencode/publication-witness";

export interface PublicationGateOptions {
  readonly scheduler: Pick<TuiClockScheduler, "setTimeout" | "sleep">;
  readonly sessionId: string;
  readonly sessionTitle: string;
  readonly binding: WitnessBinding;
  readonly pageReader: GatewayPageReader;
  readonly channel: WitnessChannel;
  readonly witnessTimeoutMs?: number;
  readonly fallbackPauseMs?: number;
  readonly onSearchOpenEvent?: (event: PluginSearchOpenEvent) => void;
  /** The app's one clock (epoch milliseconds), created once and passed down; tests own theirs. */
  readonly now: () => number;
}

/**
 * What the shim shows beside the transcript, read when the screen's projection is expected
 * (R53): Central's waiting approvals and questions, the queue bar's prompts and the session's
 * title, each as OpenCode's store holds it. OpenCode's TUI never sets a session's status (only
 * its desktop app does, `composer/submit.ts`), so the screen's status stays the gate's own.
 */
export interface ScreenOwnedOverlay {
  readonly permissions: readonly PermissionRequest[];
  readonly forms: readonly FormInfo[];
  readonly pending: readonly SessionInboxUser[];
  /** The session's title now; absent, the title the gate was opened with. */
  readonly sessionTitle?: string;
}

const noOverlay: ScreenOwnedOverlay = { permissions: [], forms: [], pending: [] };

/**
 * The publication barrier shared by every page load (R23, R24, R52, R53): the witness
 * handshake and markers, the confirmed position, the screen's expected projection, and the
 * live events held while any unwitnessed page body is in flight.
 */
export abstract class PublicationGateCore {
  protected nextGroupCounter = 0;
  protected activeFirstGroup?: LoadGroup;
  protected activeOlderGroup?: LoadGroup;
  protected readonly cursors = new CursorLedger();
  protected readonly liveBarrier = new LiveEventBarrier();
  protected readonly messageReplacements: MessageReplacementTracker;
  protected readonly witness: WitnessTracker;
  protected readonly gateChannel: WitnessChannel;
  protected historyEvicted = false;
  protected readonly loadedMessageIds = new Set<string>();
  /** The Router item behind each loaded user row, by its OpenCode id (a fork's cut). */
  protected readonly loadedRouterItemIds = new Map<string, string>();
  protected currentScreenMessagesAsc: SessionMessageInfo[] = [];
  protected currentScreenMore = false;
  protected currentScreenStatus: unknown = "idle";
  protected readOwnedOverlay: () => ScreenOwnedOverlay = () => noOverlay;

  // Serialize body release so at most one unwitnessed page body is in flight at once (R52).
  private bodyGate: Promise<void> = Promise.resolve();
  protected gatewayPageRequests = 0;

  constructor(protected readonly options: PublicationGateOptions) {
    this.messageReplacements = new MessageReplacementTracker(options.scheduler);
    this.gateChannel = {
      ...options.channel,
      emitStale: (sessionId, reason, refreshNow): void => {
        if (staleReasonEvicts(reason)) this.markHistoryEvicted();
        options.channel.emitStale(sessionId, reason, refreshNow);
      },
    };
    this.witness = new WitnessTracker({
      scheduler: options.scheduler,
      sessionId: options.sessionId,
      binding: options.binding,
      channel: this.gateChannel,
      witnessTimeoutMs: options.witnessTimeoutMs,
      fallbackPauseMs: options.fallbackPauseMs,
    });
  }

  getConfirmedPosition(): bigint {
    return this.witness.getConfirmedPosition();
  }

  isPositionFrozen(): boolean {
    return this.witness.isPositionFrozen();
  }

  getGeneration(): number {
    return this.witness.getGeneration();
  }

  getGatewayPageRequestCount(): number {
    return this.gatewayPageRequests;
  }

  hasLoadedMessage(messageId: string): boolean {
    return this.loadedMessageIds.has(messageId);
  }

  getLoadedMessage(messageId: string): SessionMessageInfo | undefined {
    if (!this.loadedMessageIds.has(messageId)) return undefined;
    return this.currentScreenMessagesAsc.find((msg) => msg.id === messageId);
  }

  /** The Router item behind a loaded user row, or nothing when the screen has not loaded it. */
  routerItemIdFor(messageId: string): string | undefined {
    if (!this.loadedMessageIds.has(messageId)) return undefined;
    return this.loadedRouterItemIds.get(messageId);
  }

  waitForMessageReplacement(messageId: string, timeoutMs?: number): Promise<boolean> {
    return this.messageReplacements.waitFor(messageId, timeoutMs);
  }

  notifyMessageReplaced(messageId: string): void {
    // A page refresh can also read an unsettled kept message while live events are held.
    if (this.hasActiveUnwitnessedBody()) return;
    this.messageReplacements.notify(messageId);
  }

  markHistoryEvicted(): void {
    this.historyEvicted = true;
    if (this.activeFirstGroup?.state === "awaitingWitness") {
      this.retireGroup(this.activeFirstGroup);
      this.activeFirstGroup = undefined;
    }
  }

  hasActiveUnwitnessedBody(): boolean {
    return (
      this.activeFirstGroup !== undefined ||
      this.activeOlderGroup !== undefined ||
      this.witness.hasPendingHandshakeOrMarker()
    );
  }

  getHeldLiveCount(): number {
    return this.liveBarrier.getHeldCount();
  }

  /**
   * Handle an incoming live event from the gateway (R52, R23).
   * Held whenever any page body is in flight or confirmed position is frozen pending repair.
   */
  onLiveEvent(event: TranscriptEvent): void {
    if (this.hasActiveUnwitnessedBody() || this.witness.isPositionFrozen() || this.liveBarrier.getHeldCount() > 0) {
      this.liveBarrier.enqueue(event);
      return;
    }
    this.deliverLiveEvent(event);
  }

  /** Reads what the shim shows beside the transcript; unset, the screen shows nothing there. */
  setOwnedOverlayReader(reader: () => ScreenOwnedOverlay): void {
    this.readOwnedOverlay = reader;
  }

  /** Mirror inbox admission without granting Router-loaded status to a local row. */
  admitQueuedPrompt(row: SessionInboxUser): void {
    const message: SessionMessageInfo = {
      id: row.id, type: "user", ...row.payload, time: { created: row.time.created },
    };
    const index = this.currentScreenMessagesAsc.findIndex((item) => item.id === row.id);
    if (index < 0) this.currentScreenMessagesAsc.push(message);
    else this.currentScreenMessagesAsc[index] = message;
  }

  retractQueuedPrompt(inboxId: string): void {
    if (this.loadedMessageIds.has(inboxId)) return;
    const index = this.currentScreenMessagesAsc.findIndex((item) => item.id === inboxId);
    if (index >= 0) this.currentScreenMessagesAsc.splice(index, 1);
  }

  currentExpectedSnapshot(): OwnedSessionSnapshot {
    const overlay = this.readOwnedOverlay();
    return {
      messages: [...this.currentScreenMessagesAsc],
      more: this.currentScreenMore,
      status: this.currentScreenStatus,
      pending: overlay.pending,
      sessionInfo: {
        id: this.options.sessionId,
        title: overlay.sessionTitle ?? this.options.sessionTitle,
        revert: null,
      },
      permissions: overlay.permissions,
      forms: overlay.forms,
    };
  }

  planTextUpdate(
    messageId: string,
    fullText: string,
    isLastTextPart: boolean,
  ): TextDeltaDecision {
    return this.liveBarrier.planTextUpdate(messageId, fullText, isLastTextPart);
  }

  markTextUnsafeForDelta(messageId?: string): void {
    this.liveBarrier.markTextUnsafeForDelta(messageId);
  }

  receiveWitnessAnswer(answer: PluginWitnessAnswerRequest): boolean {
    return this.witness.receiveWitnessAnswer(answer);
  }

  async issueBatchMarker(params: {
    readonly rangeStart: bigint;
    readonly rangeEnd: bigint;
    readonly expectedSnapshot: OwnedSessionSnapshot;
  }): Promise<boolean> {
    const confirmed = await this.witness.issueBatchMarker(params);
    if (confirmed && !this.hasActiveUnwitnessedBody() && !this.witness.isPositionFrozen()) {
      this.drainAndRewitness(this.witness.getConfirmedPosition());
    }
    return confirmed;
  }

  protected drainAndRewitness(cut: bigint): void {
    const confirmed = this.witness.getConfirmedPosition();
    const effectiveCut = cut > confirmed ? cut : confirmed;
    const drainedMax = this.releaseHeldLiveEvents(effectiveCut);
    if (drainedMax !== undefined && drainedMax > effectiveCut && this.options.channel.enabled()) {
      void this.issueBatchMarker({
        rangeStart: confirmed,
        rangeEnd: drainedMax,
        expectedSnapshot: this.currentExpectedSnapshot(),
      });
    }
  }

  protected isGroupLive(group: LoadGroup): boolean {
    return group.state !== "retired" && group.generation === this.witness.getGeneration();
  }

  protected scheduleGroupWitness(group: LoadGroup, cutSequence: bigint): void {
    if (!this.isGroupLive(group)) return;
    group.state = "awaitingWitness";
    const expected = computeOwnedProjection(this.currentExpectedSnapshot());
    queueMicrotask(() => {
      void this.completeGroupWitness(group, cutSequence, expected.ok ? expected.digest : "");
    });
  }

  private async completeGroupWitness(
    group: LoadGroup,
    cutSequence: bigint,
    expectDigest: string,
  ): Promise<void> {
    if (!this.isGroupLive(group)) {
      if (group.kind === "first" && this.activeFirstGroup?.id === group.id) {
        this.activeFirstGroup = undefined;
      }
      if (group.kind === "older" && this.activeOlderGroup?.id === group.id) {
        this.activeOlderGroup = undefined;
      }
      return;
    }
    const confirmed = await this.witness.awaitMarker({
      groupId: group.id,
      rangeStart: this.witness.getConfirmedPosition(),
      rangeEnd: cutSequence,
      expectDigest,
    });
    if (confirmed && this.isGroupLive(group)) group.state = "witnessed";
    else this.retireGroup(group);
    if (group.kind === "first" && this.activeFirstGroup?.id === group.id) this.activeFirstGroup = undefined;
    if (group.kind === "older" && this.activeOlderGroup?.id === group.id) this.activeOlderGroup = undefined;
    if (confirmed && !this.hasActiveUnwitnessedBody() && !this.witness.isPositionFrozen()) {
      this.drainAndRewitness(cutSequence);
    }
  }

  protected releaseHeldLiveEvents(witnessedCut: bigint): bigint | undefined {
    const confirmed = this.witness.getConfirmedPosition();
    const effectiveCut = witnessedCut > confirmed ? witnessedCut : confirmed;
    let maxSeq: bigint | undefined;
    for (const event of this.liveBarrier.drainEventsAfterCut(effectiveCut)) {
      if (maxSeq === undefined || event.cursor.sequence > maxSeq) {
        maxSeq = event.cursor.sequence;
      }
      this.deliverLiveEvent(event);
    }
    return maxSeq;
  }

  private deliverLiveEvent(event: TranscriptEvent): void {
    if (event.kind === "entry") {
      if (event.entry.isUpdate === true && !this.loadedMessageIds.has(event.entry.id)) {
        // R21: Never publish live text/step updates for an unloaded message row.
        return;
      }
      this.loadedMessageIds.add(event.entry.id);
      if (event.entry.kind === "user" && event.entry.routerItemId !== undefined) {
        this.loadedRouterItemIds.set(event.entry.id, event.entry.routerItemId);
      }
      if (event.entry.kind === "assistant" && event.entry.isLastTextPart === false) {
        this.liveBarrier.markTextUnsafeForDelta(event.entry.id);
      }
      applyLiveEntryToScreenMessages(this.currentScreenMessagesAsc, event.entry);
    }
    this.options.channel.publishLiveEvent(this.options.sessionId, event);
  }

  protected retireOlderGroup(group: LoadGroup, drainIfUnblocked: boolean): void {
    this.retireGroup(group);
    if (this.activeOlderGroup?.id === group.id) this.activeOlderGroup = undefined;
    if (drainIfUnblocked && !this.hasActiveUnwitnessedBody() && !this.witness.isPositionFrozen() && this.liveBarrier.getHeldCount() > 0) {
      this.drainAndRewitness(this.witness.getConfirmedPosition());
    }
  }

  protected retireGroup(group: LoadGroup | undefined): void {
    if (!group) return;
    group.state = "retired";
    this.cursors.retireGroup(group.id);
    this.witness.retireGroup(group.id);
  }

  protected async runSerializedBody<TResult>(task: () => Promise<TResult>): Promise<TResult> {
    const previous = this.bodyGate;
    let release: () => void = () => {};
    this.bodyGate = new Promise<void>((resolve) => {
      release = resolve;
    });
    await previous;
    try {
      return await task();
    } finally {
      release();
    }
  }
}
