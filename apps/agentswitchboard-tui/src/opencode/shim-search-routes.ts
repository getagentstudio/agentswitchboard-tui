import type { SessionMessageInfo } from "#opencode-client";
import type {
  PluginHitContextRequest,
  PluginOpenHitRequest,
  PluginSearchRequest,
} from "#gateway/contract/generated-contract";
import type { GatewaySearchReply, SearchQuery } from "#gateway/transport/gateway-client";
import type { CompositionTrace } from "#app/launch/launch-transport";
import type { SessionPublicationGate } from "#app/opencode/publication-gate";
import { messageIdForItem } from "#app/opencode/publication-paging";
import type {
  PluginContextRole,
  PluginContextRow,
  PluginHitContextResponse,
  PluginOpenHitResponse,
  PluginSearchResponse,
} from "#app/plugins/generated-plugin-contract";
import { projectRouterItemsToOpenCodeMessages, stableMessageId } from "#app/session/item-mapping";

/** Searches the attached endpoint's sessions through the local Gateway. */
export interface GatewaySearchReader {
  search(query: SearchQuery, signal: AbortSignal): Promise<GatewaySearchReply>;
}

/** Most hits one plugin search shows. */
export const PLUGIN_SEARCH_HIT_LIMIT = 50;
/** Whole messages read around a hit for the plugin's context view. */
const HIT_CONTEXT_MESSAGES = 7;

type DecodedSearchRequest = typeof PluginSearchRequest.Type;
type DecodedHitContextRequest = typeof PluginHitContextRequest.Type;
type DecodedOpenHitRequest = typeof PluginOpenHitRequest.Type;

/**
 * The shim side of the search plugin (`M13`, `R30`, `R37`): one search at a time per newest
 * generation, the hit's context, and arming the one-shot search open. Router items become
 * plugin rows here, in the shim, and nowhere else.
 */
export class ShimSearchRoutes {
  private latestGeneration = -1n;
  private inFlight?: AbortController;

  constructor(
    private readonly deps: {
      readonly searchReader: () => GatewaySearchReader | undefined;
      readonly gates: ReadonlyMap<string, SessionPublicationGate>;
      readonly trace: CompositionTrace;
    },
  ) {}

  /**
   * Run the newest search. A newer generation aborts the older search's Gateway call (which
   * cancels its source search) and the older one is answered as superseded, never as hits.
   */
  async search(request: DecodedSearchRequest): Promise<PluginSearchResponse> {
    const generation = request.generation;
    const reply = (outcome: PluginSearchResponse["outcome"]): PluginSearchResponse => ({
      generation: Number(generation),
      outcome,
    });
    if (generation <= this.latestGeneration) return reply({ kind: "superseded" });
    this.latestGeneration = generation;
    this.inFlight?.abort(new Error("Superseded by a newer search"));
    const controller = new AbortController();
    this.inFlight = controller;
    const reader = this.deps.searchReader();
    if (!reader) return reply({ kind: "failed", reason: "Search is unavailable" });
    try {
      const result = await reader.search(
        { words: request.words, limit: PLUGIN_SEARCH_HIT_LIMIT },
        controller.signal,
      );
      if (generation !== this.latestGeneration) {
        this.deps.trace({ kind: "search-late-discarded", generation: Number(generation) });
        return reply({ kind: "superseded" });
      }
      return reply({
        kind: "hits",
        truncated: result.truncated,
        // A Router search over the link measures no depth or cut and may send no snippet;
        // the hit then carries neither, and opening it lets the Gateway measure at a fresh cut.
        // Each hit names its own session: a search over the link spans every readable session.
        hits: result.hits.map((hit) => ({
          sessionId: hit.target.sessionId,
          hit: hit.hit,
          matchedField: hit.matchedField,
          snippet: hit.snippet ?? "",
          ...(hit.depthAtCut != null && hit.cut != null
            ? { depthAtCut: hit.depthAtCut, cut: hit.cut }
            : {}),
        })),
      });
    } catch (error) {
      if (generation !== this.latestGeneration) return reply({ kind: "superseded" });
      return reply({ kind: "failed", reason: error instanceof Error ? error.message : String(error) });
    } finally {
      if (this.inFlight === controller) this.inFlight = undefined;
    }
  }

  async hitContext(request: DecodedHitContextRequest, signal: AbortSignal): Promise<PluginHitContextResponse> {
    const gate = this.deps.gates.get(request.sessionId);
    if (!gate) return { outcome: { kind: "failed", reason: "Session is outside this attachment" } };
    try {
      const reply = await gate.readPluginPage(
        { selector: { kind: "around", hit: request.hit }, messageLimit: HIT_CONTEXT_MESSAGES },
        signal,
      );
      if (reply.kind === "hitExpired") return { outcome: { kind: "expired" } };
      if (reply.kind !== "ok") return { outcome: { kind: "failed", reason: reply.kind } };
      const items = reply.page.messages.flatMap((message) => message.items);
      const hitItem = items.find((item) => item.id === request.hit.itemId);
      const hitMessageId = hitItem ? messageIdForItem(hitItem) : stableMessageId(request.hit.itemId);
      const rows = projectRouterItemsToOpenCodeMessages(items).map(
        (message): PluginContextRow => ({
          messageId: message.id,
          role: contextRole(message),
          text: contextText(message),
          isHit: message.id === hitMessageId,
        }),
      );
      return { outcome: { kind: "context", rows, hit: reply.page.hit ?? "unchanged" } };
    } catch (error) {
      return {
        outcome: { kind: "failed", reason: error instanceof Error ? error.message : String(error) },
      };
    }
  }

  openHit(request: DecodedOpenHitRequest): PluginOpenHitResponse {
    const gate = this.deps.gates.get(request.sessionId);
    if (!gate) return { outcome: { kind: "refused", reason: "Session is outside this attachment" } };
    const outcome = gate.armSearchOpen(request, stableMessageId(request.hit.itemId));
    this.deps.trace({
      kind: "search-open-armed",
      sessionId: request.sessionId,
      outcome: outcome.kind,
      ...(request.depthAtCut != null ? { depthAtCut: request.depthAtCut } : {}),
    });
    return { outcome };
  }
}

function contextRole(message: SessionMessageInfo): PluginContextRole {
  if (message.type === "user") return "user";
  if (message.type === "assistant") return "assistant";
  return "notice";
}

function contextText(message: SessionMessageInfo): string {
  if (message.type === "assistant") {
    return message.content
      .flatMap((part) => (part.type === "text" || part.type === "reasoning" ? [part.text] : []))
      .join("\n");
  }
  if ("text" in message && typeof message.text === "string") return message.text;
  return "";
}
