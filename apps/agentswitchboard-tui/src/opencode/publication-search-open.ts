import { decodeDecimalCursor } from "#gateway/contract/exact-u64";
import type {
  PluginOpenHitOutcome,
  PluginOpenHitRequest,
  PluginSearchOpenEvent,
  SearchHitRef,
} from "#app/plugins/generated-plugin-contract";
import {
  fetchWholeMessagePage,
  ORDINARY_PAGE_MESSAGE_LIMIT,
  SEARCH_OPEN_MESSAGE_LIMIT,
  type GatewayPageReader,
  type WholeMessagePageResult,
} from "#app/opencode/publication-paging";

/**
 * The first page for one load: an ordinary page of at most 200 whole messages, or, for the
 * load that claimed the search-open arm, every whole message down to the hit (at most 600),
 * falling back to an ordinary page when the hit moved too deep or expired.
 */
export async function fetchFirstPageForLoad(params: {
  readonly pageReader: GatewayPageReader;
  readonly sessionId: string;
  readonly group: { readonly searchOpen?: SearchOpenArm; searchOpenSettled?: boolean };
  readonly limit: number;
  readonly signal: AbortSignal | undefined;
  readonly isStillLive: () => boolean;
  readonly emit: (event: PluginSearchOpenEvent) => void;
}): Promise<{ readonly result: WholeMessagePageResult; readonly gatewayCalls: number }> {
  const { group, sessionId } = params;
  const ordinary = (): Promise<WholeMessagePageResult> =>
    fetchWholeMessagePage({
      pageReader: params.pageReader,
      selector: { kind: "newest" },
      messageLimit: Math.min(params.limit, ORDINARY_PAGE_MESSAGE_LIMIT),
      signal: params.signal,
      isStillLive: params.isStillLive,
    });
  const arm = group.searchOpen;
  if (!arm) {
    const result = await ordinary();
    return { result, gatewayCalls: result.gatewayCalls };
  }
  const opened = await fetchWholeMessagePage({
    pageReader: params.pageReader,
    selector: { kind: "newestThroughHit", hit: arm.hit },
    messageLimit: SEARCH_OPEN_MESSAGE_LIMIT,
    signal: params.signal,
    isStillLive: params.isStillLive,
  });
  if (opened.ok) {
    group.searchOpenSettled = true;
    // The Gateway measures the depth at its fresh cut; the search's own depth, when it had
    // one, stands in only if the Gateway's page left it out.
    const hitDepth = opened.hitDepth ?? arm.depthAtCut;
    params.emit(
      hitDepth === undefined
        ? { kind: "retired", sessionId, loadToken: arm.loadToken, reason: "hit-depth-unreported" }
        : {
            kind: "opened",
            sessionId,
            loadToken: arm.loadToken,
            messageId: opened.hitMessageId ?? arm.hitMessageId,
            hitDepth,
          },
    );
    return { result: opened, gatewayCalls: opened.gatewayCalls };
  }
  if (opened.refusal !== "hitTooDeep" && opened.refusal !== "hitExpired") {
    return { result: opened, gatewayCalls: opened.gatewayCalls };
  }
  group.searchOpenSettled = true;
  params.emit(
    opened.refusal === "hitTooDeep"
      ? { kind: "declinedTooDeep", sessionId, loadToken: arm.loadToken, limit: SEARCH_OPEN_MESSAGE_LIMIT }
      : { kind: "retired", sessionId, loadToken: arm.loadToken, reason: "hit-expired" },
  );
  const result = await ordinary();
  return { result, gatewayCalls: opened.gatewayCalls + result.gatewayCalls };
}

/** How long an arm waits for the native first-page load it was made for. */
export const SEARCH_OPEN_ARM_TTL_MS = 10_000;

/**
 * One armed search-open (`R22`, `R37`, `A16`): bound to the load token the plugin will put on
 * the witness acknowledgement of the one native first-page load it starts.
 */
export interface SearchOpenArm {
  readonly loadToken: string;
  readonly sessionId: string;
  readonly hit: SearchHitRef;
  readonly hitMessageId: string;
  /** The search's cut and the hit's depth there, when the search measured them. */
  readonly witnessedCutN?: bigint;
  readonly depthAtCut?: number;
  readonly expiresAtMs: number;
  /** Only first-page loads that began after the arm (a larger serial) may claim it. */
  readonly armedAfterLoadSerial: number;
}

/**
 * Holds at most one search-open arm per session. Claiming retires the arm at once, so an
 * aborted or late load can never reuse it, and a load without the matching token never sees it.
 */
export class SearchOpenArms {
  private arm?: SearchOpenArm;
  private nextToken = 0;

  constructor(
    private readonly sessionId: string,
    private readonly emit: (event: PluginSearchOpenEvent) => void,
    /** The app's one clock, passed down; the arm's expiry reads nothing else. */
    private readonly now: () => number,
  ) {}

  /**
   * Arm one open, or refuse a hit the search measured deeper than the search-open limit. A hit
   * without a measured depth is armed; the newest-through-hit read decides at its fresh cut.
   */
  armOpen(
    request: PluginOpenHitRequest,
    hitMessageId: string,
    currentLoadSerial: number,
  ): PluginOpenHitOutcome {
    if (request.sessionId !== this.sessionId) {
      return { kind: "refused", reason: "Hit belongs to another session" };
    }
    const depthAtCut = request.depthAtCut ?? undefined;
    if (depthAtCut !== undefined && depthAtCut > SEARCH_OPEN_MESSAGE_LIMIT) {
      return { kind: "tooDeep", depth: depthAtCut, limit: SEARCH_OPEN_MESSAGE_LIMIT };
    }
    this.retire("replaced-by-newer-open");
    this.nextToken += 1;
    const loadToken = `open_${this.sessionId}_${this.nextToken}_${this.now()}`;
    this.arm = {
      loadToken,
      sessionId: this.sessionId,
      hit: request.hit,
      hitMessageId,
      ...(request.witnessedCutN != null
        ? { witnessedCutN: decodeDecimalCursor(request.witnessedCutN) }
        : {}),
      ...(depthAtCut !== undefined ? { depthAtCut } : {}),
      expiresAtMs: this.now() + SEARCH_OPEN_ARM_TTL_MS,
      armedAfterLoadSerial: currentLoadSerial,
    };
    return { kind: "armed", loadToken, messageId: hitMessageId };
  }

  /**
   * Claim the arm for the first-page load `loadSerial` acknowledged with `loadToken`; retires
   * it immediately. A load that began before the arm, or carries another token, gets nothing.
   */
  claim(loadToken: string | null | undefined, loadSerial: number): SearchOpenArm | undefined {
    const arm = this.arm;
    if (!arm || !loadToken || arm.loadToken !== loadToken) return undefined;
    if (loadSerial <= arm.armedAfterLoadSerial) return undefined;
    this.arm = undefined;
    if (arm.expiresAtMs < this.now()) {
      this.emit({ kind: "retired", sessionId: arm.sessionId, loadToken, reason: "arm-expired" });
      return undefined;
    }
    return arm;
  }

  hasArm(): boolean {
    return this.arm !== undefined;
  }

  retire(reason: string): void {
    const arm = this.arm;
    if (!arm) return;
    this.arm = undefined;
    this.emit({ kind: "retired", sessionId: arm.sessionId, loadToken: arm.loadToken, reason });
  }
}
