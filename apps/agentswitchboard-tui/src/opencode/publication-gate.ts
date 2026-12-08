import type { SessionMessageInfo } from "#opencode-client";
import type { GatewayPageResult } from "#gateway/transport/gateway-client";
import type { GatewayRecord } from "#gateway/transport/gateway-frames";
import { projectRouterItemsToOpenCodeMessages, stableMessageId } from "#app/session/item-mapping";
import {
  computeOwnedProjection,
  type OwnedSessionSnapshot,
} from "#app/plugins/canonical-projection";
import type {
  PluginWitnessAckRequest,
  PluginWitnessAnswerRequest,
  PluginWitnessBeginEvent,
  PluginWitnessCheckEvent,
} from "#app/plugins/generated-plugin-contract";
import type { TranscriptEvent } from "#app/session/session-attachment";

export const DEFAULT_WITNESS_TIMEOUT_MS = 600; // A14
export const DEFAULT_FALLBACK_PAUSE_MS = 30; // A15

export interface GatewayPageReader {
  readPage(query: { readonly beforeSequence?: bigint; readonly limit: number }, signal?: AbortSignal): Promise<GatewayPageResult>;
}

export interface WitnessBinding {
  readonly machineId: string;
  readonly consumerId: string;
  readonly linkId: string;
  readonly attachmentId: string;
  readonly historyId: string;
}

export interface WitnessChannel {
  readonly enabled: () => boolean;
  readonly emitBegin: (event: PluginWitnessBeginEvent) => void;
  readonly emitCheck: (event: PluginWitnessCheckEvent) => void;
  readonly emitStale: (sessionId: string, reason: string, refreshNow: boolean) => void;
  readonly publishLiveEvent: (sessionId: string, event: TranscriptEvent) => void;
}

export interface TextDeltaDecision {
  readonly kind: "delta" | "full";
  readonly text: string;
}

export interface PageAnswer {
  readonly status: 200 | 409 | 503;
  readonly data?: readonly SessionMessageInfo[];
  readonly nextCursor?: string;
  readonly error?: string;
  readonly groupId?: string;
  readonly cutSequence?: bigint;
}

interface MintedCursor {
  readonly token: string;
  readonly role: "published" | "continuation";
  readonly groupId: string;
  readonly cutSequence: bigint;
  readonly step: number;
  readonly beforeSequence: bigint;
  consumed: boolean;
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

interface OutstandingMarker {
  readonly groupId?: string;
  readonly nonce: string;
  readonly generation: number;
  readonly rangeStart: bigint;
  readonly rangeEnd: bigint;
  readonly expectDigest: string;
  readonly resolve: (accepted: boolean) => void;
  readonly timer: ReturnType<typeof setTimeout>;
}

interface PendingAck {
  readonly groupId: string;
  readonly generation: number;
  readonly resolve: (accepted: boolean) => void;
  readonly timer: ReturnType<typeof setTimeout>;
}

interface HeldLiveEvent {
  readonly sequence: bigint;
  readonly event: TranscriptEvent;
}

export interface PublicationGateOptions {
  readonly sessionId: string;
  readonly sessionTitle: string;
  readonly binding: WitnessBinding;
  readonly pageReader: GatewayPageReader;
  readonly channel: WitnessChannel;
  readonly witnessTimeoutMs?: number;
  readonly fallbackPauseMs?: number;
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
  private generation = 1;
  private nextGroupCounter = 0;
  private nextNonceCounter = 0;
  private confirmedPosition = 0n;
  private positionFrozen = false;
  private currentEpoch = 1n;

  private activeFirstGroup?: LoadGroup;
  private activeOlderGroup?: LoadGroup;
  private readonly retiredGroupIds = new Set<string>();
  private readonly cursors = new Map<string, MintedCursor>();
  private readonly loadedMessageIds = new Set<string>();
  private currentScreenMessagesAsc: SessionMessageInfo[] = [];
  private currentScreenMore = false;
  private currentScreenStatus: unknown = "idle";

  private pendingAck?: PendingAck;
  private outstandingMarker?: OutstandingMarker;
  private readonly heldLive: HeldLiveEvent[] = [];
  private readonly sentTextByMessage = new Map<string, { readonly text: string; readonly safeForDelta: boolean }>();

  // Serialize body release so at most one unwitnessed page body is in flight at once (R52).
  private bodyGate: Promise<void> = Promise.resolve();
  private gatewayPageRequests = 0;

  private readonly witnessTimeoutMs: number;
  private readonly fallbackPauseMs: number;

  constructor(private readonly options: PublicationGateOptions) {
    this.witnessTimeoutMs = options.witnessTimeoutMs ?? DEFAULT_WITNESS_TIMEOUT_MS;
    this.fallbackPauseMs = options.fallbackPauseMs ?? DEFAULT_FALLBACK_PAUSE_MS;
  }

  getConfirmedPosition(): bigint {
    return this.confirmedPosition;
  }

  isPositionFrozen(): boolean {
    return this.positionFrozen;
  }

  getGeneration(): number {
    return this.generation;
  }

  getGatewayPageRequestCount(): number {
    return this.gatewayPageRequests;
  }

  hasLoadedMessage(messageId: string): boolean {
    return this.loadedMessageIds.has(messageId);
  }

  hasActiveUnwitnessedBody(): boolean {
    return (
      this.activeFirstGroup !== undefined ||
      this.activeOlderGroup !== undefined ||
      this.pendingAck !== undefined ||
      this.outstandingMarker !== undefined
    );
  }

  getHeldLiveCount(): number {
    return this.heldLive.length;
  }

  /**
   * Handle an incoming live event from the gateway (R52, R23).
   * Held whenever any page body is in flight or position is awaiting a witness.
   */
  onLiveEvent(event: TranscriptEvent): void {
    if (this.hasActiveUnwitnessedBody()) {
      this.heldLive.push({ sequence: event.cursor.sequence, event });
      return;
    }
    this.deliverLiveEvent(event);
  }

  /**
   * Decide whether a text update may be sent as a `session.text.delta` or must
   * send the full text so far (R23).
   */
  planTextUpdate(
    messageId: string,
    fullText: string,
    isLastTextPart: boolean,
  ): TextDeltaDecision {
    const prior = this.sentTextByMessage.get(messageId);
    if (
      isLastTextPart &&
      prior !== undefined &&
      prior.safeForDelta &&
      fullText.length > prior.text.length &&
      fullText.startsWith(prior.text)
    ) {
      const addition = fullText.slice(prior.text.length);
      this.sentTextByMessage.set(messageId, { text: fullText, safeForDelta: true });
      return { kind: "delta", text: addition };
    }
    this.sentTextByMessage.set(messageId, { text: fullText, safeForDelta: true });
    return { kind: "full", text: fullText };
  }

  /**
   * Invalidate text delta continuity after a page, reconnect, or gap so the next
   * text update sends full text safely (R23).
   */
  markTextUnsafeForDelta(messageId?: string): void {
    if (messageId !== undefined) {
      const prior = this.sentTextByMessage.get(messageId);
      if (prior) {
        this.sentTextByMessage.set(messageId, { text: prior.text, safeForDelta: false });
      }
      return;
    }
    for (const [id, prior] of this.sentTextByMessage) {
      this.sentTextByMessage.set(id, { text: prior.text, safeForDelta: false });
    }
  }

  /**
   * Called when the screen's own SSE stream drops and reconnects (P29 / R27):
   * voids outstanding tags, freezes position until a fresh witnessed first page,
   * and marks all text unsafe for bare deltas.
   */
  onScreenStreamReconnect(): void {
    this.generation += 1;
    this.positionFrozen = true;
    this.retireGroup(this.activeFirstGroup);
    this.activeFirstGroup = undefined;
    this.retireGroup(this.activeOlderGroup);
    this.activeOlderGroup = undefined;
    this.cancelPendingAck(false);
    this.cancelOutstandingMarker(false);
    this.markTextUnsafeForDelta();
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

  /**
   * Receive plugin ACK for a load begin (R22).
   */
  receiveWitnessAck(ack: PluginWitnessAckRequest): boolean {
    const pending = this.pendingAck;
    if (!pending) return false;
    if (
      ack.groupId !== pending.groupId ||
      ack.sessionId !== this.options.sessionId ||
      ack.machineId !== this.options.binding.machineId ||
      ack.consumerId !== this.options.binding.consumerId ||
      ack.linkId !== this.options.binding.linkId ||
      ack.attachmentId !== this.options.binding.attachmentId ||
      ack.historyId !== this.options.binding.historyId ||
      ack.generation !== pending.generation
    ) {
      return false;
    }
    clearTimeout(pending.timer);
    this.pendingAck = undefined;
    pending.resolve(ack.accepted);
    return true;
  }

  /**
   * Receive plugin witness answer for a marker check (R24, R53, V12).
   * Strict one-use bound receiver:
   * - Rejects unknown/duplicate/late/wrong-binding/wrong-range nonces.
   * - A `matched: false` or digest mismatch NEVER advances `confirmedPosition`; freezes it and triggers repair.
   */
  receiveWitnessAnswer(answer: PluginWitnessAnswerRequest): boolean {
    const marker = this.outstandingMarker;
    if (!marker) return false;
    if (
      answer.markerNonce !== marker.nonce ||
      answer.sessionId !== this.options.sessionId ||
      answer.machineId !== this.options.binding.machineId ||
      answer.consumerId !== this.options.binding.consumerId ||
      answer.linkId !== this.options.binding.linkId ||
      answer.attachmentId !== this.options.binding.attachmentId ||
      answer.historyId !== this.options.binding.historyId ||
      answer.generation !== marker.generation ||
      answer.rangeStart !== marker.rangeStart.toString() ||
      answer.rangeEnd !== marker.rangeEnd.toString() ||
      (marker.groupId !== undefined && answer.groupId !== marker.groupId)
    ) {
      return false;
    }
    clearTimeout(marker.timer);
    this.outstandingMarker = undefined;

    const validYes = answer.matched && answer.actualDigest === marker.expectDigest;
    if (!validYes) {
      this.positionFrozen = true;
      this.generation += 1;
      marker.resolve(false);
      this.options.channel.emitStale(this.options.sessionId, "witness-mismatch", true);
      return true;
    }

    // Never rewind confirmedPosition (R24).
    if (marker.rangeEnd > this.confirmedPosition) {
      this.confirmedPosition = marker.rangeEnd;
    }
    this.positionFrozen = false;
    marker.resolve(true);
    return true;
  }

  /**
   * Issue a standalone live-batch marker (R24, V12) bound to `[rangeStart, rangeEnd]`.
   * Only one marker is outstanding at a time; returns true only if confirmed `yes`
   * with an exact R53 complete-projection digest match.
   */
  async issueBatchMarker(params: {
    readonly rangeStart: bigint;
    readonly rangeEnd: bigint;
    readonly expectedSnapshot: OwnedSessionSnapshot;
  }): Promise<boolean> {
    if (this.outstandingMarker !== undefined) {
      // Missed middle marker / overlapping range: freeze position and refuse advance (R24).
      this.positionFrozen = true;
      return false;
    }
    if (params.rangeEnd <= this.confirmedPosition || this.positionFrozen) {
      return false;
    }
    const projection = computeOwnedProjection(params.expectedSnapshot);
    if (!projection.ok || projection.duplicateIds) {
      this.positionFrozen = true;
      return false;
    }
    if (!this.options.channel.enabled()) return false;
    return this.awaitMarker({
      rangeStart: params.rangeStart,
      rangeEnd: params.rangeEnd,
      expectDigest: projection.digest,
    });
  }

  private async handleFirstPage(
    limit: number,
    order: "asc" | "desc",
    typeFilter: string | undefined,
    signal: AbortSignal | undefined,
  ): Promise<PageAnswer> {
    // R22: A first-page refresh NEVER clears an active older chain group G!
    // Instead, serialize the body release behind any in-flight unwitnessed body (R52).
    return this.runSerializedBody(async () => {
      const groupId = `F${++this.nextGroupCounter}`;
      const group: LoadGroup = {
        id: groupId,
        kind: "first",
        cutSequence: 0n,
        generation: this.generation,
        state: "awaitingAck",
        step: 1,
        seenMessageIds: new Set(),
        emittedMessagesAsc: [],
        endedHistory: false,
        moreAfterLoad: false,
      };
      this.activeFirstGroup = group;

      try {
        const acked = await this.beginLoadHandshake(group);
        if (!acked) {
          this.retireGroup(group);
          this.activeFirstGroup = undefined;
          this.positionFrozen = true;
          this.options.channel.emitStale(this.options.sessionId, "first-load-ack-declined", true);
          return { status: 503, error: "Witness declined or timed out before first page body" };
        }

        const fetched = await this.fetchWholeMessagePage(undefined, limit, signal);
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

        // Publish a minted cursor good for starting an older chain from this cut (R22).
        let nextCursor: string | undefined;
        if (fetched.hasMore && fetched.oldestSequence !== undefined) {
          const token = this.mintCursor({
            role: "published",
            groupId: group.id,
            cutSequence: fetched.asOfSequence,
            step: 0,
            beforeSequence: fetched.oldestSequence,
          });
          nextCursor = token;
        }

        // Update tracked screen state & loaded IDs.
        this.currentScreenMessagesAsc = [...messagesAsc];
        this.currentScreenMore = fetched.hasMore;
        this.loadedMessageIds.clear();
        for (const msg of messagesAsc) this.loadedMessageIds.add(msg.id);
        this.markTextUnsafeForDelta();

        const data = order === "desc" ? [...messagesAsc].reverse() : [...messagesAsc];

        // Schedule witness check asynchronously right after response delivery when plugin is active.
        if (this.options.channel.enabled()) {
          group.state = "awaitingWitness";
          const expected = computeOwnedProjection({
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
          });
          queueMicrotask(() => {
            void this.completeGroupWitness(group, fetched.asOfSequence, expected.ok ? expected.digest : "");
          });
        } else {
          group.state = "witnessed";
          this.activeFirstGroup = undefined;
          if (fetched.asOfSequence > this.confirmedPosition) {
            this.confirmedPosition = fetched.asOfSequence;
          }
          this.releaseHeldLiveEvents(fetched.asOfSequence);
        }

        return {
          status: 200,
          data,
          nextCursor,
          groupId: group.id,
          cutSequence: fetched.asOfSequence,
        };
      } catch (error) {
        this.retireGroup(group);
        this.activeFirstGroup = undefined;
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
    const cursor = this.cursors.get(cursorToken);
    if (!cursor || cursor.consumed || this.retiredGroupIds.has(cursor.groupId)) {
      return { status: 409, error: "Stale or unknown page cursor" };
    }

    if (cursor.role === "published") {
      // Starting a brand-new older chain G from a published cursor retires any aborted prior older chain (R22 / P27.3).
      cursor.consumed = true;
      if (this.activeOlderGroup) {
        this.retireGroup(this.activeOlderGroup);
        this.activeOlderGroup = undefined;
      }
      return this.runSerializedBody(async () => {
        const groupId = `G${++this.nextGroupCounter}`;
        const group: LoadGroup = {
          id: groupId,
          kind: "older",
          cutSequence: cursor.cutSequence,
          generation: this.generation,
          state: "awaitingAck",
          step: 1,
          seenMessageIds: new Set(this.loadedMessageIds),
          emittedMessagesAsc: [],
          endedHistory: false,
          moreAfterLoad: true,
        };
        this.activeOlderGroup = group;
        const acked = await this.beginLoadHandshake(group);
        if (!acked) {
          this.retireGroup(group);
          this.activeOlderGroup = undefined;
          this.options.channel.emitStale(this.options.sessionId, "older-load-ack-declined", true);
          return { status: 503, error: "Witness declined or timed out before older page body" };
        }
        group.state = "streaming";
        return this.serveOlderGroupStep(group, cursor.beforeSequence, limit, order, typeFilter, signal);
      });
    }

    // Continuation cursor: MUST match the currently active older group G (never misgrouped by an intervening refresh F!).
    const group = this.activeOlderGroup;
    if (!group || group.id !== cursor.groupId || group.state !== "streaming") {
      return { status: 409, error: `Stale continuation cursor for retired group ${cursor.groupId}` };
    }
    cursor.consumed = true;
    group.step += 1;
    return this.serveOlderGroupStep(group, cursor.beforeSequence, limit, order, typeFilter, signal);
  }

  private async serveOlderGroupStep(
    group: LoadGroup,
    beforeSequence: bigint,
    limit: number,
    order: "asc" | "desc",
    typeFilter: string | undefined,
    signal: AbortSignal | undefined,
  ): Promise<PageAnswer> {
    // R21: Never hand over an empty page that says more exists, and ensure each older page
    // either adds at least one whole new message or ends the history, with unique IDs across the chain.
    let currentBefore: bigint | undefined = beforeSequence;
    let accumulated: SessionMessageInfo[] = [];
    let hasMore = false;
    let oldestSeq: bigint | undefined;

    while (currentBefore !== undefined) {
      const fetched = await this.fetchWholeMessagePage(currentBefore, limit, signal);
      const filtered = typeFilter
        ? fetched.messagesAsc.filter((msg) => msg.type === typeFilter)
        : fetched.messagesAsc;

      // Filter out any already-seen message IDs to enforce chain uniqueness (R21).
      const fresh: SessionMessageInfo[] = [];
      for (const msg of filtered) {
        if (group.seenMessageIds.has(msg.id)) continue;
        group.seenMessageIds.add(msg.id);
        fresh.push(msg);
      }

      accumulated = [...fresh, ...accumulated];
      hasMore = fetched.hasMore;
      oldestSeq = fetched.oldestSequence;

      if (accumulated.length > 0 || !hasMore) {
        break;
      }
      currentBefore = oldestSeq;
    }

    for (const msg of accumulated) {
      this.loadedMessageIds.add(msg.id);
    }
    group.emittedMessagesAsc.unshift(...accumulated);
    this.currentScreenMessagesAsc = [...accumulated, ...this.currentScreenMessagesAsc];
    this.currentScreenMore = hasMore;

    let nextCursor: string | undefined;
    if (hasMore && oldestSeq !== undefined) {
      nextCursor = this.mintCursor({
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
        group.state = "awaitingWitness";
        const expected = computeOwnedProjection({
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
        });
        queueMicrotask(() => {
          void this.completeGroupWitness(group, group.cutSequence, expected.ok ? expected.digest : "");
        });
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

  /**
   * Fetch item pages from the real local gateway until the resulting OpenCode messages
   * end on a whole assistant group boundary (R20, R21).
   */
  private async fetchWholeMessagePage(
    beforeSequence: bigint | undefined,
    messageLimit: number,
    signal: AbortSignal | undefined,
  ): Promise<{
    readonly epoch: bigint;
    readonly asOfSequence: bigint;
    readonly messagesAsc: readonly SessionMessageInfo[];
    readonly hasMore: boolean;
    readonly oldestSequence?: bigint;
  }> {
    let cursorBefore = beforeSequence;
    let collectedRecords: GatewayRecord[] = [];
    let hasMore = false;
    let epoch = this.currentEpoch;
    let asOfSequence = this.confirmedPosition;
    let oldestSequence: bigint | undefined;

    // Pull item pages from the real gateway until we have at least `messageLimit` whole messages
    // or history is exhausted, never splitting an assistant group across the older boundary.
    const maxGatewayCalls = 8;
    for (let attempt = 0; attempt < maxGatewayCalls; attempt++) {
      this.gatewayPageRequests += 1;
      const page = await this.options.pageReader.readPage(
        {
          ...(cursorBefore !== undefined ? { beforeSequence: cursorBefore } : {}),
          limit: Math.min(64, Math.max(messageLimit * 3, 12)),
        },
        signal,
      );
      epoch = page.epoch;
      asOfSequence = page.asOfSequence;
      collectedRecords = [...page.items, ...collectedRecords];
      hasMore = page.hasMore;
      oldestSequence = page.oldestSequence ?? undefined;

      const projected = projectGatewayRecordsToMessages(collectedRecords);
      if (!hasMore || oldestSequence === undefined) {
        // History exhausted: all groups are whole.
        return {
          epoch,
          asOfSequence,
          messagesAsc: projected.slice(-messageLimit),
          hasMore: projected.length > messageLimit,
          oldestSequence:
            projected.length > messageLimit
              ? findOldestSequenceForSuffix(collectedRecords, projected.slice(-messageLimit))
              : undefined,
        };
      }

      // Check whether we have > messageLimit whole messages (guaranteeing the oldest kept
      // message is complete and not cut at `oldestSequence`).
      if (projected.length > messageLimit) {
        const suffix = projected.slice(-messageLimit);
        return {
          epoch,
          asOfSequence,
          messagesAsc: suffix,
          hasMore: true,
          oldestSequence: findOldestSequenceForSuffix(collectedRecords, suffix) ?? oldestSequence,
        };
      }

      cursorBefore = oldestSequence;
    }

    const projected = projectGatewayRecordsToMessages(collectedRecords);
    const suffix = projected.slice(-messageLimit);
    return {
      epoch,
      asOfSequence,
      messagesAsc: suffix,
      hasMore: hasMore || projected.length > messageLimit,
      oldestSequence:
        projected.length > messageLimit
          ? findOldestSequenceForSuffix(collectedRecords, suffix) ?? oldestSequence
          : oldestSequence,
    };
  }

  private async beginLoadHandshake(group: LoadGroup): Promise<boolean> {
    if (!this.options.channel.enabled()) {
      // Fallback pause when no witness plugin is connected (A15: 30 ms).
      if (this.fallbackPauseMs > 0) {
        await Bun.sleep(this.fallbackPauseMs);
      }
      return true;
    }

    return new Promise<boolean>((resolve) => {
      const timer = setTimeout(() => {
        if (this.pendingAck?.groupId === group.id) {
          this.pendingAck = undefined;
          resolve(false);
        }
      }, this.witnessTimeoutMs);

      this.pendingAck = {
        groupId: group.id,
        generation: group.generation,
        resolve,
        timer,
      };

      this.options.channel.emitBegin({
        groupId: group.id,
        kind: group.kind,
        sessionId: this.options.sessionId,
        machineId: this.options.binding.machineId,
        consumerId: this.options.binding.consumerId,
        linkId: this.options.binding.linkId,
        attachmentId: this.options.binding.attachmentId,
        historyId: this.options.binding.historyId,
        generation: group.generation,
      });
    });
  }

  private async completeGroupWitness(
    group: LoadGroup,
    cutSequence: bigint,
    expectDigest: string,
  ): Promise<void> {
    if (group.state === "retired") return;
    const confirmed = await this.awaitMarker({
      groupId: group.id,
      rangeStart: this.confirmedPosition,
      rangeEnd: cutSequence,
      expectDigest,
    });
    if (confirmed) {
      group.state = "witnessed";
    } else {
      group.state = "retired";
      this.retiredGroupIds.add(group.id);
    }
    if (group.kind === "first" && this.activeFirstGroup?.id === group.id) {
      this.activeFirstGroup = undefined;
    }
    if (group.kind === "older" && this.activeOlderGroup?.id === group.id) {
      this.activeOlderGroup = undefined;
    }
    // R52: Release held live events ONLY when ALL open page loads are witnessed or retired!
    if (!this.hasActiveUnwitnessedBody()) {
      this.releaseHeldLiveEvents(cutSequence);
    }
  }

  private awaitMarker(params: {
    readonly groupId?: string;
    readonly rangeStart: bigint;
    readonly rangeEnd: bigint;
    readonly expectDigest: string;
  }): Promise<boolean> {
    const nonce = `mk_${this.generation}_${++this.nextNonceCounter}`;
    return new Promise<boolean>((resolve) => {
      const timer = setTimeout(() => {
        if (this.outstandingMarker?.nonce === nonce) {
          this.outstandingMarker = undefined;
          this.positionFrozen = true;
          this.generation += 1;
          this.options.channel.emitStale(this.options.sessionId, "witness-timeout", true);
          resolve(false);
        }
      }, this.witnessTimeoutMs);

      this.outstandingMarker = {
        groupId: params.groupId,
        nonce,
        generation: this.generation,
        rangeStart: params.rangeStart,
        rangeEnd: params.rangeEnd,
        expectDigest: params.expectDigest,
        resolve,
        timer,
      };

      this.options.channel.emitCheck({
        ...(params.groupId !== undefined ? { groupId: params.groupId } : {}),
        markerNonce: nonce,
        sessionId: this.options.sessionId,
        machineId: this.options.binding.machineId,
        consumerId: this.options.binding.consumerId,
        linkId: this.options.binding.linkId,
        attachmentId: this.options.binding.attachmentId,
        historyId: this.options.binding.historyId,
        generation: this.generation,
        rangeStart: params.rangeStart.toString(),
        rangeEnd: params.rangeEnd.toString(),
        expectDigest: params.expectDigest,
      });
    });
  }

  private releaseHeldLiveEvents(witnessedCut: bigint): void {
    const queued = this.heldLive.splice(0, this.heldLive.length);
    for (const item of queued) {
      // Skip any event already included in the witnessed snapshot (R52).
      if (item.sequence <= witnessedCut) continue;
      this.deliverLiveEvent(item.event);
    }
  }

  private deliverLiveEvent(event: TranscriptEvent): void {
    if (event.kind === "entry") {
      this.loadedMessageIds.add(event.entry.id);
    }
    this.options.channel.publishLiveEvent(this.options.sessionId, event);
  }

  private mintCursor(input: Omit<MintedCursor, "token" | "consumed">): string {
    const token = `cur_${input.role}_${input.groupId}_c${input.cutSequence}_s${input.step}_b${input.beforeSequence}`;
    this.cursors.set(token, { ...input, token, consumed: false });
    return token;
  }

  private retireGroup(group: LoadGroup | undefined): void {
    if (!group) return;
    group.state = "retired";
    this.retiredGroupIds.add(group.id);
    for (const cursor of this.cursors.values()) {
      if (cursor.groupId === group.id) cursor.consumed = true;
    }
  }

  private cancelPendingAck(accepted: boolean): void {
    if (!this.pendingAck) return;
    const pending = this.pendingAck;
    this.pendingAck = undefined;
    clearTimeout(pending.timer);
    pending.resolve(accepted);
  }

  private cancelOutstandingMarker(accepted: boolean): void {
    if (!this.outstandingMarker) return;
    const marker = this.outstandingMarker;
    this.outstandingMarker = undefined;
    clearTimeout(marker.timer);
    marker.resolve(accepted);
  }

  private async runSerializedBody<TResult>(task: () => Promise<TResult>): Promise<TResult> {
    const previous = this.bodyGate;
    let release!: () => void;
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

/**
 * Project Gateway `OrderedRecord`s (either Router v1-r4 `sessionItem` or legacy `itemStarted/Updated`)
 * into OpenCode `SessionMessageInfo` rows.
 */
export function projectGatewayRecordsToMessages(
  records: readonly GatewayRecord[],
): SessionMessageInfo[] {
  const routerItems = records.flatMap((record) =>
    record.event.kind === "sessionItem" ? [record.event.item] : [],
  );
  if (routerItems.length > 0) {
    return projectRouterItemsToOpenCodeMessages(routerItems);
  }

  // Fallback for legacy fixture records (used by PR #4 tests / simple notices).
  const byId = new Map<string, SessionMessageInfo>();
  for (const record of records) {
    const event = record.event;
    if (event.kind === "itemStarted" || event.kind === "itemUpdated") {
      if (event.item.text === undefined || event.item.text === null) continue;
      const id = stableMessageId(event.item.itemId);
      const created = 1_700_000_000_000;
      if (event.item.kind.kind === "userMessage") {
        byId.set(id, { id, type: "user", time: { created }, text: event.item.text });
      } else if (event.item.kind.kind === "agentMessage") {
        byId.set(id, {
          id,
          type: "assistant",
          agent: "switchboard",
          model: { id: "switchboard", providerID: "switchboard" },
          time: { created },
          content: [{ type: "text", text: event.item.text }],
        });
      } else {
        byId.set(id, {
          id,
          type: "synthetic",
          time: { created },
          text: event.item.text,
          description: event.item.text,
        });
      }
    } else if (event.kind === "itemCompleted") {
      const id = stableMessageId(event.itemId);
      const existing = byId.get(id);
      if (existing?.type === "assistant") {
        byId.set(id, {
          ...existing,
          time: { ...existing.time, completed: existing.time.created },
          finish: "stop",
        });
      }
    }
  }
  return [...byId.values()];
}

function findOldestSequenceForSuffix(
  records: readonly GatewayRecord[],
  suffix: readonly SessionMessageInfo[],
): bigint | undefined {
  const firstKeptId = suffix[0]?.id;
  if (!firstKeptId) return undefined;
  for (const record of records) {
    if (record.event.kind === "sessionItem") {
      const item = record.event.item;
      const msgId =
        item.body.kind === "assistant"
          ? stableMessageId(item.body.group.id)
          : stableMessageId(item.id);
      if (msgId === firstKeptId) return record.sequence;
    } else if (
      (record.event.kind === "itemStarted" || record.event.kind === "itemUpdated") &&
      stableMessageId(record.event.item.itemId) === firstKeptId
    ) {
      return record.sequence;
    }
  }
  return undefined;
}
