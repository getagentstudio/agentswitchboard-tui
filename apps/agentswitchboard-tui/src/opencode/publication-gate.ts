import {
  PAGE_MAX_BYTES,
  type GatewayPageReply,
  type PageSelectorQuery,
} from "#gateway/transport/gateway-client-core";
import type {
  PluginOpenHitOutcome,
  PluginOpenHitRequest,
  PluginWitnessAckRequest,
} from "#app/plugins/generated-plugin-contract";
import type { TextDeltaDecision } from "#app/opencode/publication-live-barrier";
import {
  PublicationGateCore,
  type PublicationGateOptions,
} from "#app/opencode/publication-gate-core";
import {
  newLoadGroup,
  type LoadGroup,
  type PageAnswer,
} from "#app/opencode/publication-load-group";
import {
  fetchUniqueOlderStep,
  ORDINARY_PAGE_MESSAGE_LIMIT,
  projectGatewayRecordsToMessages,
  type GatewayPageReader,
  type WholeMessagePageResult,
} from "#app/opencode/publication-paging";
import { fetchFirstPageForLoad, SearchOpenArms } from "#app/opencode/publication-search-open";
import {
  DEFAULT_FALLBACK_PAUSE_MS,
  DEFAULT_WITNESS_TIMEOUT_MS,
  type WitnessBinding,
  type WitnessChannel,
} from "#app/opencode/publication-witness";

export {
  DEFAULT_FALLBACK_PAUSE_MS,
  DEFAULT_WITNESS_TIMEOUT_MS,
  projectGatewayRecordsToMessages,
  type GatewayPageReader,
  type PageAnswer,
  type PublicationGateOptions,
  type TextDeltaDecision,
  type WitnessBinding,
  type WitnessChannel,
};

/**
 * Shim publication gate (R20, R21, R22, R23, R24, R35, R36, R37, R52, R53, A14, A15, A30, A32):
 * - Keeps NO session history store of its own; every page request queries the Gateway, which
 *   answers in whole messages; the shim maps them to OpenCode rows.
 * - Answers ordinary pages of at most 200 messages on demand and never prefetches.
 * - Mints opaque per-group/cut/step cursors and tracks first-page sync apart from older chains.
 * - Holds live events across every unwitnessed page body and releases only after witness or retirement.
 * - Serves one bounded search-open first response to the one load that claims its arm.
 */
export class SessionPublicationGate extends PublicationGateCore {
  private readonly searchOpenArms: SearchOpenArms;

  constructor(options: PublicationGateOptions) {
    super(options);
    this.searchOpenArms = new SearchOpenArms(
      options.sessionId,
      (event) => options.onSearchOpenEvent?.(event),
      options.now,
    );
  }

  /**
   * Arm one bounded search-open first response (`R37`, `A16`) for the native first-page load
   * the plugin acknowledges with the returned load token. Refuses hits deeper than 600.
   */
  armSearchOpen(request: PluginOpenHitRequest, hitMessageId: string): PluginOpenHitOutcome {
    if (!this.options.channel.enabled()) {
      return { kind: "refused", reason: "Search-open needs the witness plugin" };
    }
    return this.searchOpenArms.armOpen(request, hitMessageId, this.nextGroupCounter);
  }

  hasSearchOpenArm(): boolean {
    return this.searchOpenArms.hasArm();
  }

  /**
   * A page for the search plugin's own view (a hit's context). It is never published to the
   * screen, so it takes no witness handshake and does not touch the confirmed position.
   */
  readPluginPage(
    query: { readonly selector: PageSelectorQuery; readonly messageLimit: number },
    signal?: AbortSignal,
  ): Promise<GatewayPageReply> {
    return this.options.pageReader.readPage({ ...query, maxBytes: PAGE_MAX_BYTES }, signal);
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
    this.gateChannel.emitStale(this.options.sessionId, "screen-stream-reconnected", true);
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
    // Only the first-page load acknowledged with the arm's token claims it (R22); any other
    // load (a concurrent refresh) gets an ordinary page and leaves the arm untouched.
    const group = this.activeFirstGroup;
    if (
      ack.accepted &&
      ack.loadToken &&
      group?.id === ack.groupId &&
      group.state === "awaitingAck" &&
      group.searchOpen === undefined
    ) {
      group.searchOpen = this.searchOpenArms.claim(ack.loadToken, group.serial);
    }
    return this.witness.receiveWitnessAck(ack);
  }

  private createLoadGroup(kind: "first" | "older", cutSequence: bigint, seedIds?: ReadonlySet<string>): LoadGroup {
    const serial = ++this.nextGroupCounter;
    return newLoadGroup({ kind, serial, cutSequence, generation: this.witness.getGeneration(), seedIds });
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
          this.gateChannel.emitStale(this.options.sessionId, "first-load-ack-declined", true);
          return { status: 503, error: "Witness declined or timed out before first page body" };
        }
        const fetched = await this.fetchFirstPage(group, limit, signal);
        if (!this.isGroupLive(group)) {
          this.retireFirstGroup(group);
          return { status: 503, error: "First page load retired before body release" };
        }
        if (!fetched.ok) {
          this.retireFirstGroup(group);
          this.witness.freezePosition();
          return { status: 503, error: fetched.error };
        }
        group.pinId = fetched.pinId;
        const messagesAsc = typeFilter
          ? fetched.messagesAsc.filter((msg) => msg.type === typeFilter)
          : fetched.messagesAsc;
        for (const msg of messagesAsc) {
          group.seenMessageIds.add(msg.id);
          group.emittedMessagesAsc.push(msg);
        }
        const hasMore = fetched.olderFrom !== undefined;
        group.moreAfterLoad = hasMore;
        group.endedHistory = !hasMore;
        const nextCursor =
          fetched.olderFrom !== undefined
            ? this.cursors.mint({
                role: "published",
                groupId: group.id,
                cutSequence: fetched.cutSequence,
                step: 0,
                pinId: fetched.pinId,
                before: fetched.olderFrom,
              })
            : undefined;
        // OpenCode keeps history before the first overlapping row, including its cursor.
        // A queued input isn't history. Reapply it after the delivered rows below.
        const replaceHistory = this.historyEvicted || group.searchOpen !== undefined ||
          this.currentScreenMessagesAsc.length === 0;
        const history = replaceHistory ? [] : this.currentScreenMessagesAsc.filter((item) =>
          this.loadedMessageIds.has(item.id),
        );
        const at = messagesAsc.length > 0 ? history.findIndex((item) => item.id === messagesAsc[0]?.id) : -1;
        this.historyEvicted = false;
        if (at < 0) {
          this.currentScreenMessagesAsc = [...messagesAsc];
          this.currentScreenMore = hasMore;
          this.loadedMessageIds.clear();
          this.loadedRouterItemIds.clear();
        } else {
          this.currentScreenMessagesAsc = [...history.slice(0, at), ...messagesAsc];
          for (const item of history.slice(at)) {
            this.loadedMessageIds.delete(item.id);
            this.loadedRouterItemIds.delete(item.id);
          }
        }
        for (const msg of messagesAsc) {
          this.loadedMessageIds.add(msg.id);
          const routerItemId = fetched.routerItemIds.get(msg.id);
          if (routerItemId !== undefined) this.loadedRouterItemIds.set(msg.id, routerItemId);
        }
        for (const item of this.readOwnedOverlay().pending) {
          if (!this.loadedMessageIds.has(item.id)) this.admitQueuedPrompt(item);
        }
        this.liveBarrier.markTextUnsafeForDelta();
        this.liveBarrier.seedLoadedTextBaselines(messagesAsc);
        const data = order === "desc" ? [...messagesAsc].reverse() : [...messagesAsc];
        if (this.options.channel.enabled()) {
          this.scheduleGroupWitness(group, fetched.cutSequence);
        } else {
          group.state = "witnessed";
          this.activeFirstGroup = undefined;
          this.witness.advanceConfirmedWithoutPlugin(fetched.cutSequence);
          this.releaseHeldLiveEvents(fetched.cutSequence);
        }
        return { status: 200, data, nextCursor, groupId: group.id, cutSequence: fetched.cutSequence };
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
      // A load that served no page (the reader cancelled it, or it failed) leaves the reader's
      // cursor usable, so the retry starts the load again; a pin that must start again freezes
      // the position and refreshes instead, and its cursor stays spent.
      const releaseUnserved = (): void => {
        if (!this.isPositionFrozen()) cursor.consumed = false;
      };
      const answer = await this.runSerializedBody<PageAnswer>(async () => {
        const group = this.createLoadGroup("older", cursor.cutSequence, this.loadedMessageIds);
        group.pinId = cursor.pinId;
        this.activeOlderGroup = group;
        try {
          const acked = await this.witness.beginLoadHandshake(group);
          if (!this.isGroupLive(group)) {
            this.retireOlderGroup(group, true);
            return { status: 503, error: "Older page load retired during handshake" };
          }
          if (!acked) {
            this.retireOlderGroup(group, true);
            this.gateChannel.emitStale(this.options.sessionId, "older-load-ack-declined", true);
            return { status: 503, error: "Witness declined or timed out before older page body" };
          }
          group.state = "streaming";
          return await this.serveOlderGroupStep(group, cursor.before, limit, order, typeFilter, signal);
        } catch (error) {
          this.retireOlderGroup(group, true);
          releaseUnserved();
          throw error;
        }
      });
      if (answer.status !== 200) releaseUnserved();
      return answer;
    }

    // Continuation cursor: MUST match the currently active older group G (never misgrouped by an intervening refresh F!).
    const group = this.activeOlderGroup;
    if (!group || group.id !== cursor.groupId || group.state !== "streaming") {
      return { status: 409, error: `Stale continuation cursor for retired group ${cursor.groupId}` };
    }
    cursor.consumed = true;
    group.step += 1;
    try {
      return await this.serveOlderGroupStep(group, cursor.before, limit, order, typeFilter, signal);
    } catch (error) {
      this.retireOlderGroup(group, true);
      throw error;
    }
  }

  private async serveOlderGroupStep(
    group: LoadGroup,
    before: string,
    limit: number,
    order: "asc" | "desc",
    typeFilter: string | undefined,
    signal: AbortSignal | undefined,
  ): Promise<PageAnswer> {
    const stepResult = await fetchUniqueOlderStep({
      pageReader: this.options.pageReader,
      pinId: group.pinId ?? "",
      before,
      messageLimit: Math.min(limit, ORDINARY_PAGE_MESSAGE_LIMIT),
      typeFilter,
      existingSeenIds: group.seenMessageIds,
      signal,
      isStillLive: () => this.isGroupLive(group),
    });
    this.gatewayPageRequests += stepResult.gatewayCalls;
    if (!stepResult.ok && stepResult.refusal === "startAgain") {
      // The pin can no longer continue (range dirty or pin expired): hold later live events
      // and take a fresh witnessed baseline cut before anything else is published (R36).
      this.retireOlderGroup(group, false);
      this.witness.freezePosition();
      this.gateChannel.emitStale(this.options.sessionId, "older-range-start-again", true);
      return { status: 503, error: stepResult.error };
    }
    if (!stepResult.ok || !this.isGroupLive(group)) {
      this.retireOlderGroup(group, true);
      return {
        status: 503,
        error: stepResult.ok ? "Older page load retired before body release" : stepResult.error,
      };
    }

    const accumulated = stepResult.messagesAsc;
    const olderFrom = stepResult.olderFrom;
    const hasMore = olderFrom !== undefined;

    for (const msg of accumulated) {
      group.seenMessageIds.add(msg.id);
      this.loadedMessageIds.add(msg.id);
      const routerItemId = stepResult.routerItemIds.get(msg.id);
      if (routerItemId !== undefined) this.loadedRouterItemIds.set(msg.id, routerItemId);
    }
    group.emittedMessagesAsc.unshift(...accumulated);
    this.currentScreenMessagesAsc = [...accumulated, ...this.currentScreenMessagesAsc];
    this.currentScreenMore = hasMore;

    // A page that fills its limit finishes this older load; the next scroll starts a new
    // witnessed older chain (published cursor). A short page continues the same chain.
    const finishesLoad = !hasMore || accumulated.length >= limit;
    let nextCursor: string | undefined;
    if (olderFrom !== undefined) {
      nextCursor = this.cursors.mint({
        role: finishesLoad ? "published" : "continuation",
        groupId: group.id,
        cutSequence: group.cutSequence,
        step: group.step,
        pinId: group.pinId ?? "",
        before: olderFrom,
      });
    } else {
      group.endedHistory = true;
      group.moreAfterLoad = false;
    }

    const data = order === "desc" ? [...accumulated].reverse() : [...accumulated];

    // If this page finishes the older load (or reaches the requested limit), finalize group witness.
    if (finishesLoad) {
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

  private retireFirstGroup(group: LoadGroup): void {
    this.retireGroup(group);
    if (this.activeFirstGroup?.id === group.id) this.activeFirstGroup = undefined;
    if (group.searchOpen && !group.searchOpenSettled) {
      group.searchOpenSettled = true;
      this.options.onSearchOpenEvent?.({
        kind: "retired",
        sessionId: this.options.sessionId,
        loadToken: group.searchOpen.loadToken,
        reason: "load-retired",
      });
    }
  }

  private async fetchFirstPage(
    group: LoadGroup,
    limit: number,
    signal: AbortSignal | undefined,
  ): Promise<WholeMessagePageResult> {
    const fetched = await fetchFirstPageForLoad({
      pageReader: this.options.pageReader,
      sessionId: this.options.sessionId,
      group,
      limit,
      signal,
      isStillLive: () => this.isGroupLive(group),
      emit: (event) => this.options.onSearchOpenEvent?.(event),
    });
    this.gatewayPageRequests += fetched.gatewayCalls;
    return fetched.result;
  }
}
