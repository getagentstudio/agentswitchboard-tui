import type { SessionMessageInfo } from "#opencode-client";
import {
  computeOwnedProjection,
  type OwnedSessionSnapshot,
} from "#app/plugins/canonical-projection";
import type {
  PluginWitnessAckRequest,
  PluginWitnessAnswerRequest,
} from "#app/plugins/generated-plugin-contract";
import type { TranscriptEvent } from "#app/session/session-attachment";
import {
  applyLiveEntryToScreenMessages,
  LiveEventBarrier,
  MessageReplacementTracker,
  type TextDeltaDecision,
} from "#app/opencode/publication-live-barrier";
import {
  CursorLedger,
  fetchUniqueOlderStep,
  fetchWholeMessagePage,
  projectGatewayRecordsToMessages,
  type GatewayPageReader,
} from "#app/opencode/publication-paging";
import {
  DEFAULT_FALLBACK_PAUSE_MS,
  DEFAULT_WITNESS_TIMEOUT_MS,
  WitnessTracker,
  type WitnessBinding,
  type WitnessChannel,
} from "#app/opencode/publication-witness";

export {
  DEFAULT_FALLBACK_PAUSE_MS,
  DEFAULT_WITNESS_TIMEOUT_MS,
  projectGatewayRecordsToMessages,
  type GatewayPageReader,
  type TextDeltaDecision,
  type WitnessBinding,
  type WitnessChannel,
};

export interface PageAnswer {
  readonly status: 200 | 409 | 503;
  readonly data?: readonly SessionMessageInfo[];
  readonly nextCursor?: string;
  readonly error?: string;
  readonly groupId?: string;
  readonly cutSequence?: bigint;
}

interface LoadGroup {
  readonly id: string;
  readonly kind: "first" | "older";
  readonly cutSequence: bigint;
  readonly generation: number;
  state: "awaitingAck" | "streaming" | "awaitingWitness" | "witnessed" | "retired";
  step: number;
  readonly seenMessageIds: Set<string>;
  readonly emittedMessagesAsc: SessionMessageInfo[];
  endedHistory: boolean;
  moreAfterLoad: boolean;
}

export interface PublicationGateOptions {
  readonly sessionId: string;
  readonly sessionTitle: string;
  readonly binding: WitnessBinding;
  readonly pageReader: GatewayPageReader;
  readonly channel: WitnessChannel;
  readonly witnessTimeoutMs?: number;
  readonly fallbackPauseMs?: number;
  readonly maxGatewayPageCalls?: number;
}

/**
 * Shim publication gate (R20, R21, R22, R23, R24, R52, R53, A14, A15, A30, A32):
 * - Keeps NO session history store of its own; every page request queries `pageReader`.
 * - Assembles whole OpenCode messages and never emits an empty page with `cursor.next`.
 * - Mints opaque per-group/cut/step cursors and tracks first-page sync apart from older chains.
 * - Holds live events across every unwitnessed page body and releases only after witness or retirement.
 * - Enforces a strict one-use bound marker receiver with complete R53 projection digests.
 */
export class SessionPublicationGate {
  private nextGroupCounter = 0;
  private currentEpoch = 1n;

  private activeFirstGroup?: LoadGroup;
  private activeOlderGroup?: LoadGroup;
  private readonly cursors = new CursorLedger();
  private readonly liveBarrier = new LiveEventBarrier();
  private readonly messageReplacements = new MessageReplacementTracker();
  private readonly witness: WitnessTracker;
  private readonly loadedMessageIds = new Set<string>();
  private currentScreenMessagesAsc: SessionMessageInfo[] = [];
  private currentScreenMore = false;
  private currentScreenStatus: unknown = "idle";

  // Serialize body release so at most one unwitnessed page body is in flight at once (R52).
  private bodyGate: Promise<void> = Promise.resolve();
  private gatewayPageRequests = 0;

  constructor(private readonly options: PublicationGateOptions) {
    this.witness = new WitnessTracker({
      sessionId: options.sessionId,
      binding: options.binding,
      channel: options.channel,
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

  waitForMessageReplacement(messageId: string, timeoutMs?: number): Promise<boolean> {
    return this.messageReplacements.waitFor(messageId, timeoutMs);
  }

  notifyMessageReplaced(messageId: string): void {
    this.messageReplacements.notify(messageId);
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

  currentExpectedSnapshot(): OwnedSessionSnapshot {
    return {
      messages: this.currentScreenMessagesAsc,
      more: this.currentScreenMore,
      status: this.currentScreenStatus,
      pending: [],
      sessionInfo: {
        id: this.options.sessionId,
        title: this.options.sessionTitle,
        revert: null,
      },
      permissions: [],
      forms: [],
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

  /**
   * Called when the screen's own SSE stream drops and reconnects (P29 / R27):
   * voids outstanding tags, freezes position until a fresh witnessed first page,
   * and marks all text unsafe for bare deltas.
   */
  onScreenStreamReconnect(): void {
    this.retireGroup(this.activeFirstGroup);
    this.activeFirstGroup = undefined;
    this.retireGroup(this.activeOlderGroup);
    this.activeOlderGroup = undefined;
    this.witness.onScreenStreamReconnect();
    this.liveBarrier.markTextUnsafeForDelta();
    this.options.channel.emitStale(this.options.sessionId, "screen-stream-reconnected", true);
  }

  /**
   * Handle a page request from OpenCode (`GET /api/session/:id/message`) (R20, R21, R22, R52).
   */
  async handlePageRequest(params: {
    readonly limit: number;
    readonly order: "asc" | "desc";
    readonly cursor?: string;
    readonly type?: string;
    readonly signal?: AbortSignal;
  }): Promise<PageAnswer> {
    if (params.cursor === undefined) {
      return this.handleFirstPage(params.limit, params.order, params.type, params.signal);
    }
    return this.handleOlderPage(params.cursor, params.limit, params.order, params.type, params.signal);
  }

  receiveWitnessAck(ack: PluginWitnessAckRequest): boolean {
    return this.witness.receiveWitnessAck(ack);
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

  private drainAndRewitness(cut: bigint): void {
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

  private isGroupLive(group: LoadGroup): boolean {
    return group.state !== "retired" && group.generation === this.witness.getGeneration();
  }

  private createLoadGroup(kind: "first" | "older", cutSequence: bigint, seedIds?: ReadonlySet<string>): LoadGroup {
    const prefix = kind === "first" ? "F" : "G";
    return {
      id: `${prefix}${++this.nextGroupCounter}`,
      kind,
      cutSequence,
      generation: this.witness.getGeneration(),
      state: "awaitingAck",
      step: 1,
      seenMessageIds: new Set(seedIds),
      emittedMessagesAsc: [],
      endedHistory: false,
      moreAfterLoad: kind === "older",
    };
  }

  private async handleFirstPage(
    limit: number,
    order: "asc" | "desc",
    typeFilter: string | undefined,
    signal: AbortSignal | undefined,
  ): Promise<PageAnswer> {
    // R22: A first-page refresh NEVER clears an active older chain group G; serialize body release (R52).
    return this.runSerializedBody(async () => {
      const group = this.createLoadGroup("first", 0n);
      this.activeFirstGroup = group;
      try {
        const acked = await this.witness.beginLoadHandshake(group);
        if (!this.isGroupLive(group)) {
          this.retireFirstGroup(group);
          return { status: 503, error: "First page load retired during handshake" };
        }
        if (!acked) {
          this.retireFirstGroup(group);
          this.witness.freezePosition();
          this.options.channel.emitStale(this.options.sessionId, "first-load-ack-declined", true);
          return { status: 503, error: "Witness declined or timed out before first page body" };
        }
        const fetched = await fetchWholeMessagePage({
          pageReader: this.options.pageReader,
          defaultEpoch: this.currentEpoch,
          defaultAsOfSequence: this.witness.getConfirmedPosition(),
          beforeSequence: undefined,
          messageLimit: limit,
          signal,
          maxGatewayCalls: this.options.maxGatewayPageCalls,
          isStillLive: () => this.isGroupLive(group),
        });
        this.gatewayPageRequests += fetched.gatewayCalls;
        if (!this.isGroupLive(group)) {
          this.retireFirstGroup(group);
          return { status: 503, error: "First page load retired before body release" };
        }
        if (!fetched.ok) {
          this.retireFirstGroup(group);
          this.witness.freezePosition();
          return { status: 503, error: fetched.error };
        }
        this.currentEpoch = fetched.epoch;
        const messagesAsc = typeFilter
          ? fetched.messagesAsc.filter((msg) => msg.type === typeFilter)
          : fetched.messagesAsc;
        for (const msg of messagesAsc) {
          group.seenMessageIds.add(msg.id);
          group.emittedMessagesAsc.push(msg);
        }
        group.moreAfterLoad = fetched.hasMore;
        group.endedHistory = !fetched.hasMore;
        const nextCursor =
          fetched.hasMore && fetched.oldestSequence !== undefined
            ? this.cursors.mint({
                role: "published",
                groupId: group.id,
                cutSequence: fetched.asOfSequence,
                step: 0,
                beforeSequence: fetched.oldestSequence,
              })
            : undefined;
        this.currentScreenMessagesAsc = [...messagesAsc];
        this.currentScreenMore = fetched.hasMore;
        this.loadedMessageIds.clear();
        for (const msg of messagesAsc) this.loadedMessageIds.add(msg.id);
        this.liveBarrier.markTextUnsafeForDelta();
        this.liveBarrier.seedLoadedTextBaselines(messagesAsc);
        const data = order === "desc" ? [...messagesAsc].reverse() : [...messagesAsc];
        if (this.options.channel.enabled()) {
          this.scheduleGroupWitness(group, fetched.asOfSequence);
        } else {
          group.state = "witnessed";
          this.activeFirstGroup = undefined;
          this.witness.advanceConfirmedWithoutPlugin(fetched.asOfSequence);
          this.releaseHeldLiveEvents(fetched.asOfSequence);
        }
        return { status: 200, data, nextCursor, groupId: group.id, cutSequence: fetched.asOfSequence };
      } catch (error) {
        this.retireFirstGroup(group);
        throw error;
      }
    });
  }

  private async handleOlderPage(
    cursorToken: string,
    limit: number,
    order: "asc" | "desc",
    typeFilter: string | undefined,
    signal: AbortSignal | undefined,
  ): Promise<PageAnswer> {
    const cursor = this.cursors.lookupActive(cursorToken);
    if (!cursor) return { status: 409, error: "Stale or unknown page cursor" };

    if (cursor.role === "published") {
      cursor.consumed = true;
      if (this.activeOlderGroup) this.retireOlderGroup(this.activeOlderGroup, false);
      return this.runSerializedBody(async () => {
        const group = this.createLoadGroup("older", cursor.cutSequence, this.loadedMessageIds);
        this.activeOlderGroup = group;
        try {
          const acked = await this.witness.beginLoadHandshake(group);
          if (!this.isGroupLive(group)) {
            this.retireOlderGroup(group, true);
            return { status: 503, error: "Older page load retired during handshake" };
          }
          if (!acked) {
            this.retireOlderGroup(group, true);
            this.options.channel.emitStale(this.options.sessionId, "older-load-ack-declined", true);
            return { status: 503, error: "Witness declined or timed out before older page body" };
          }
          group.state = "streaming";
          return await this.serveOlderGroupStep(group, cursor.beforeSequence, limit, order, typeFilter, signal);
        } catch (error) {
          this.retireOlderGroup(group, true);
          throw error;
        }
      });
    }

    // Continuation cursor: MUST match the currently active older group G (never misgrouped by an intervening refresh F!).
    const group = this.activeOlderGroup;
    if (!group || group.id !== cursor.groupId || group.state !== "streaming") {
      return { status: 409, error: `Stale continuation cursor for retired group ${cursor.groupId}` };
    }
    cursor.consumed = true;
    group.step += 1;
    try {
      return await this.serveOlderGroupStep(group, cursor.beforeSequence, limit, order, typeFilter, signal);
    } catch (error) {
      this.retireOlderGroup(group, true);
      throw error;
    }
  }

  private async serveOlderGroupStep(
    group: LoadGroup,
    beforeSequence: bigint,
    limit: number,
    order: "asc" | "desc",
    typeFilter: string | undefined,
    signal: AbortSignal | undefined,
  ): Promise<PageAnswer> {
    const stepResult = await fetchUniqueOlderStep({
      pageReader: this.options.pageReader,
      defaultEpoch: this.currentEpoch,
      defaultAsOfSequence: this.witness.getConfirmedPosition(),
      beforeSequence,
      messageLimit: limit,
      typeFilter,
      existingSeenIds: group.seenMessageIds,
      signal,
      maxGatewayCalls: this.options.maxGatewayPageCalls,
      isStillLive: () => this.isGroupLive(group),
    });
    this.gatewayPageRequests += stepResult.gatewayCalls;
    if (!stepResult.ok || !this.isGroupLive(group)) {
      this.retireOlderGroup(group, true);
      return {
        status: 503,
        error: stepResult.ok ? "Older page load retired before body release" : stepResult.error,
      };
    }

    this.currentEpoch = stepResult.epoch;
    const accumulated = stepResult.messagesAsc;
    const hasMore = stepResult.hasMore;
    const oldestSeq = stepResult.oldestSequence;

    for (const msg of accumulated) {
      group.seenMessageIds.add(msg.id);
      this.loadedMessageIds.add(msg.id);
    }
    group.emittedMessagesAsc.unshift(...accumulated);
    this.currentScreenMessagesAsc = [...accumulated, ...this.currentScreenMessagesAsc];
    this.currentScreenMore = hasMore;

    let nextCursor: string | undefined;
    if (hasMore && oldestSeq !== undefined) {
      nextCursor = this.cursors.mint({
        role: "continuation",
        groupId: group.id,
        cutSequence: group.cutSequence,
        step: group.step,
        beforeSequence: oldestSeq,
      });
    } else {
      group.endedHistory = true;
      group.moreAfterLoad = false;
    }

    const data = order === "desc" ? [...accumulated].reverse() : [...accumulated];

    // If this page finishes the older load (or reaches the requested limit), finalize group witness.
    if (!hasMore || accumulated.length >= limit) {
      if (this.options.channel.enabled()) {
        this.scheduleGroupWitness(group, group.cutSequence);
      } else {
        group.state = "witnessed";
        if (this.activeOlderGroup?.id === group.id) this.activeOlderGroup = undefined;
        this.releaseHeldLiveEvents(group.cutSequence);
      }
    }

    return {
      status: 200,
      data,
      nextCursor,
      groupId: group.id,
      cutSequence: group.cutSequence,
    };
  }

  private scheduleGroupWitness(group: LoadGroup, cutSequence: bigint): void {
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

  private releaseHeldLiveEvents(witnessedCut: bigint): bigint | undefined {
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
      if (event.entry.kind === "assistant" && event.entry.isLastTextPart === false) {
        this.liveBarrier.markTextUnsafeForDelta(event.entry.id);
      }
      applyLiveEntryToScreenMessages(this.currentScreenMessagesAsc, event.entry);
    }
    this.options.channel.publishLiveEvent(this.options.sessionId, event);
  }

  private retireFirstGroup(group: LoadGroup): void {
    this.retireGroup(group);
    if (this.activeFirstGroup?.id === group.id) this.activeFirstGroup = undefined;
  }

  private retireOlderGroup(group: LoadGroup, drainIfUnblocked: boolean): void {
    this.retireGroup(group);
    if (this.activeOlderGroup?.id === group.id) this.activeOlderGroup = undefined;
    if (drainIfUnblocked && !this.hasActiveUnwitnessedBody() && !this.witness.isPositionFrozen() && this.liveBarrier.getHeldCount() > 0) {
      this.drainAndRewitness(this.witness.getConfirmedPosition());
    }
  }

  private retireGroup(group: LoadGroup | undefined): void {
    if (!group) return;
    group.state = "retired";
    this.cursors.retireGroup(group.id);
    this.witness.retireGroup(group.id);
  }

  private async runSerializedBody<TResult>(task: () => Promise<TResult>): Promise<TResult> {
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
