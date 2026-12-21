import type {
  PluginContextRow,
  PluginHitContextRequest,
  PluginHitContextResponse,
  PluginOpenHitRequest,
  PluginOpenHitResponse,
  PluginSearchHit,
  PluginSearchOpenEvent,
  PluginSearchRequest,
  PluginSearchResponse,
  PluginWitnessBeginEvent,
} from "./generated-plugin-contract.ts";

/** Hits deeper than this many whole messages are never offered for opening (`A16`). */
export const SEARCH_OPEN_DEPTH_LIMIT = 600;

/** The plugin RPC calls search needs; the shim answers them from the Gateway. */
export interface SearchRpc {
  readonly search: (input: PluginSearchRequest) => Promise<PluginSearchResponse>;
  readonly hitContext: (input: PluginHitContextRequest) => Promise<PluginHitContextResponse>;
  readonly openHit: (input: PluginOpenHitRequest) => Promise<PluginOpenHitResponse>;
}

/** One hit as the page shows it: whether it can be opened, or why not. */
export type HitView =
  | { readonly hit: PluginSearchHit; readonly open: "offered" }
  | { readonly hit: PluginSearchHit; readonly open: "tooDeep"; readonly message: string };

export type ResultsView =
  | { readonly kind: "idle" }
  | { readonly kind: "searching"; readonly words: string }
  | {
      readonly kind: "results";
      readonly words: string;
      readonly hits: readonly HitView[];
      readonly truncated: boolean;
    }
  | { readonly kind: "failed"; readonly words: string; readonly reason: string };

export type ContextView =
  | { readonly kind: "none" }
  | { readonly kind: "loading"; readonly itemId: string }
  | {
      readonly kind: "loaded";
      readonly itemId: string;
      readonly rows: readonly PluginContextRow[];
      readonly changed: boolean;
    }
  | { readonly kind: "expired"; readonly itemId: string }
  | { readonly kind: "failed"; readonly itemId: string; readonly reason: string };

export type OpenView =
  | { readonly kind: "none" }
  | { readonly kind: "tooDeep"; readonly depth: number; readonly message: string }
  | { readonly kind: "opening"; readonly loadToken: string; readonly messageId: string }
  | { readonly kind: "opened"; readonly messageId: string; readonly hitDepth: number }
  | { readonly kind: "declinedTooDeep"; readonly message: string }
  | { readonly kind: "notOpened"; readonly reason: string };

export function tooDeepMessage(depth: number): string {
  return `This hit is ${depth} messages deep; opening in the transcript is limited to the newest ${SEARCH_OPEN_DEPTH_LIMIT} messages.`;
}

interface PendingOpen {
  readonly sessionId: string;
  readonly loadToken: string;
  /** Set when the plugin started its own native first-page load for this open. */
  loadStartedAtTick?: number;
  boundGroupId?: string;
}

export interface SearchControllerHost {
  readonly rpc: SearchRpc;
  /** The session the search page was opened from. */
  readonly sessionId: () => string;
  readonly onChange: () => void;
  /** Show the session's transcript (OpenCode's own session route). */
  readonly showSession: (sessionId: string) => void;
  /**
   * Start one fresh native first-page load of the session after any load in flight ends,
   * calling `beforeLoad` right before the load starts.
   */
  readonly startNativeLoad: (sessionId: string, beforeLoad: () => void) => Promise<void>;
}

/**
 * The search page's state machine (`M13`, `R37`). Each query takes a larger generation; a
 * reply for an older generation is discarded on arrival, so "build" can never overwrite the
 * results of "builds".
 */
export class SearchController {
  private generation = 0;
  private tick = 0;
  private pending?: PendingOpen;
  results: ResultsView = { kind: "idle" };
  context: ContextView = { kind: "none" };
  open: OpenView = { kind: "none" };

  constructor(private readonly host: SearchControllerHost) {}

  currentGeneration(): number {
    return this.generation;
  }

  async query(words: string): Promise<void> {
    const trimmed = words.trim();
    this.generation += 1;
    const generation = this.generation;
    if (trimmed.length === 0) {
      this.results = { kind: "idle" };
      this.host.onChange();
      return;
    }
    this.results = { kind: "searching", words: trimmed };
    this.host.onChange();
    let response: PluginSearchResponse;
    try {
      response = await this.host.rpc.search({
        sessionId: this.host.sessionId(),
        generation,
        words: trimmed,
      });
    } catch (error) {
      if (generation !== this.generation) return;
      this.results = { kind: "failed", words: trimmed, reason: String(error) };
      this.host.onChange();
      return;
    }
    // A late answer for an older query never replaces the newer one's results.
    if (generation !== this.generation || response.generation !== generation) return;
    switch (response.outcome.kind) {
      case "hits":
        this.results = {
          kind: "results",
          words: trimmed,
          truncated: response.outcome.truncated,
          hits: response.outcome.hits.map(viewHit),
        };
        break;
      case "superseded":
        return;
      case "failed":
        this.results = { kind: "failed", words: trimmed, reason: response.outcome.reason };
        break;
    }
    this.host.onChange();
  }

  async showContext(hit: PluginSearchHit): Promise<void> {
    const itemId = hit.hit.itemId;
    this.context = { kind: "loading", itemId };
    this.host.onChange();
    const response = await this.host.rpc
      .hitContext({ sessionId: hit.sessionId, hit: hit.hit })
      .catch((error: unknown): PluginHitContextResponse => ({
        outcome: { kind: "failed", reason: String(error) },
      }));
    if (this.context.kind !== "loading" || this.context.itemId !== itemId) return;
    const outcome = response.outcome;
    this.context =
      outcome.kind === "context"
        ? { kind: "loaded", itemId, rows: outcome.rows, changed: outcome.hit === "changed" }
        : outcome.kind === "expired"
          ? { kind: "expired", itemId }
          : { kind: "failed", itemId, reason: outcome.reason };
    this.host.onChange();
  }

  /**
   * Open a hit in the transcript: a hit the search measured at depth 601 or deeper is refused
   * without asking the shim. A hit without a measured depth is asked for; the Gateway decides.
   */
  async openInTranscript(hit: PluginSearchHit): Promise<void> {
    const depthAtCut = hit.depthAtCut ?? undefined;
    if (depthAtCut !== undefined && depthAtCut > SEARCH_OPEN_DEPTH_LIMIT) {
      this.open = { kind: "tooDeep", depth: depthAtCut, message: tooDeepMessage(depthAtCut) };
      this.host.onChange();
      return;
    }
    // The hit's own session, which may not be the one the search page was opened from.
    const sessionId = hit.sessionId;
    const response = await this.host.rpc
      .openHit({
        sessionId,
        hit: hit.hit,
        ...(depthAtCut !== undefined && hit.cut != null
          ? { depthAtCut, witnessedCutN: hit.cut.event }
          : {}),
      })
      .catch((error: unknown): PluginOpenHitResponse => ({
        outcome: { kind: "refused", reason: String(error) },
      }));
    const outcome = response.outcome;
    if (outcome.kind === "tooDeep") {
      this.open = { kind: "tooDeep", depth: outcome.depth, message: tooDeepMessage(outcome.depth) };
      this.host.onChange();
      return;
    }
    if (outcome.kind === "refused") {
      this.open = { kind: "notOpened", reason: outcome.reason };
      this.host.onChange();
      return;
    }
    this.pending = { sessionId, loadToken: outcome.loadToken };
    this.open = { kind: "opening", loadToken: outcome.loadToken, messageId: outcome.messageId };
    this.host.onChange();
    this.host.showSession(sessionId);
    const pending = this.pending;
    await this.host
      .startNativeLoad(sessionId, () => {
        // Only begins seen from here on can belong to the plugin's own load.
        if (this.pending === pending) pending.loadStartedAtTick = this.tick;
      })
      .catch((): void => {});
  }

  /**
   * The load token for a first-page witness begin, or nothing. Only a begin seen after the
   * plugin started its own native load is bound, and only once; a refresh that began earlier
   * is acknowledged without the token and gets an ordinary page.
   */
  loadTokenFor(begin: PluginWitnessBeginEvent): string | undefined {
    this.tick += 1;
    const pending = this.pending;
    if (
      begin.kind !== "first" ||
      !pending ||
      pending.sessionId !== begin.sessionId ||
      pending.boundGroupId !== undefined ||
      pending.loadStartedAtTick === undefined
    ) {
      return undefined;
    }
    pending.boundGroupId = begin.groupId;
    return pending.loadToken;
  }

  onSearchOpenEvent(event: PluginSearchOpenEvent): void {
    if (!this.pending || this.pending.loadToken !== event.loadToken) return;
    this.pending = undefined;
    switch (event.kind) {
      case "opened":
        this.open = { kind: "opened", messageId: event.messageId, hitDepth: event.hitDepth };
        break;
      case "declinedTooDeep":
        this.open = {
          kind: "declinedTooDeep",
          message: `The hit moved deeper than ${event.limit} messages; it was not opened.`,
        };
        break;
      case "retired":
        this.open = { kind: "notOpened", reason: event.reason };
        break;
    }
    this.host.onChange();
  }
}

export function isPluginSearchOpenEvent(value: unknown): value is PluginSearchOpenEvent {
  if (typeof value !== "object" || value === null || !("kind" in value)) return false;
  return (
    (value.kind === "opened" || value.kind === "declinedTooDeep" || value.kind === "retired") &&
    "sessionId" in value &&
    typeof value.sessionId === "string" &&
    "loadToken" in value &&
    typeof value.loadToken === "string"
  );
}

/** The OpenCode message store calls a fresh native load needs. */
export interface SessionRefreshTarget {
  readonly evict?: (sessionId: string) => void;
  readonly pendingSync?: (sessionId: string) => Promise<unknown>;
  readonly sync?: (sessionId: string) => Promise<unknown>;
  readonly invalidate?: (sessionId: string) => void;
}

/**
 * Wait for earlier loads before clearing history. Only the ensuing native load can claim
 * the search token, so do not yield between eviction, beforeLoad and sync.
 */
export async function startFreshFirstLoad(
  target: SessionRefreshTarget,
  firstLoadsSettled: (sessionId: string) => Promise<void>,
  sessionId: string,
  beforeLoad: () => void,
): Promise<void> {
  await firstLoadsSettled(sessionId);
  target.evict?.(sessionId);
  target.invalidate?.(sessionId);
  beforeLoad();
  const pending = target.pendingSync?.(sessionId);
  const synced = target.sync?.(sessionId);
  await Promise.all([synced, pending]);
}

function viewHit(hit: PluginSearchHit): HitView {
  const depthAtCut = hit.depthAtCut ?? undefined;
  return depthAtCut !== undefined && depthAtCut > SEARCH_OPEN_DEPTH_LIMIT
    ? { hit, open: "tooDeep", message: tooDeepMessage(depthAtCut) }
    : { hit, open: "offered" };
}

/** How the results list labels a hit's depth: measured at the search's cut, or not known. */
export function hitDepthLabel(hit: PluginSearchHit): string {
  return hit.depthAtCut == null ? "depth unknown" : `${hit.depthAtCut} deep`;
}
