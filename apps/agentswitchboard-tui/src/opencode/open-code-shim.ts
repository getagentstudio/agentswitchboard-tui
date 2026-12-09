import type {
  AgentInfo,
  ExperimentalMigrationV1StatusOutput,
  McpResourceCatalogOutput,
  LocationPublicInfo,
  ModelInfo,
  Project,
  ProviderInfo,
  ServerInfo,
  SessionInfo,
  SessionMessagesResponse,
  SessionsResponse,
  VcsGetOutput,
} from "#opencode-client";
import { Schema } from "#gateway/effect-runtime";
import { parseWireJson } from "#gateway/contract/exact-u64";
import {
  PluginHitContextRequest,
  PluginOpenHitRequest,
  PluginSearchRequest,
  PluginStatusRequest,
  PluginWitnessAckRequest,
  PluginWitnessAnswerRequest,
} from "#gateway/contract/generated-contract";
import type { CompositionTrace, InProcessFetch } from "#app/launch/launch-transport";
import type { OpenCodeStream } from "#app/opencode/open-code-stream";
import type { SessionPublicationGate } from "#app/opencode/publication-gate";
import { ORDINARY_PAGE_MESSAGE_LIMIT } from "#app/opencode/publication-paging";
import { ShimSearchRoutes, type GatewaySearchReader } from "#app/opencode/shim-search-routes";
import {
  SWITCHBOARD_PLUGIN_RPC_ID,
  type PluginApprovalState,
  type PluginLinkState,
  type PluginStatusResponse,
} from "#app/plugins/generated-plugin-contract";
import type { AttachedSession } from "#app/session/session-attachment";

export interface PluginEntryDescriptor {
  readonly id: string;
  readonly path: string;
}

export interface ShimStatusController {
  setLinkState(link: PluginLinkState): void;
  setApprovalState(approval: PluginApprovalState): void;
  markSessionStale(sessionId: string, reason: string, refreshNow?: boolean): void;
  clearSessionStale(sessionId: string): void;
  getStatus(): PluginStatusResponse;
  getRefusedWriteCount(): number;
}

export interface ShimOptions {
  readonly attached: AttachedSession;
  readonly additionalSessions?: readonly AttachedSession[];
  readonly temporaryDirectory: string;
  readonly publicationGate: SessionPublicationGate;
  readonly additionalGates?: ReadonlyMap<string, SessionPublicationGate>;
  readonly events: OpenCodeStream;
  readonly trace: CompositionTrace;
  readonly pluginDirectory?: string;
  readonly extraPlugins?: readonly PluginEntryDescriptor[];
  readonly initialLinkState?: PluginLinkState;
  readonly initialApprovalState?: PluginApprovalState;
  readonly onPluginRpcCall?: (method: string, payload: unknown) => void;
  readonly onWitnessConfirmed?: (sessionId: string) => void;
  /** The attached endpoint's search through the local Gateway, read at call time. */
  readonly searchReader?: () => GatewaySearchReader | undefined;
}

const switchboardModel = { id: "switchboard", providerID: "switchboard" };
const switchboardAgent = {
  id: "switchboard",
  name: "Switchboard",
  model: switchboardModel,
  request: { settings: {}, headers: {}, body: {} },
  mode: "primary",
  hidden: false,
  permissions: [],
} satisfies AgentInfo;
const switchboardCatalog = [
  {
    ...switchboardModel,
    modelID: switchboardModel.id,
    name: "Switchboard model",
    status: "active",
    enabled: true,
    capabilities: { tools: false, input: ["text"], output: ["text"] },
    limit: { context: 4096, output: 1024 },
    time: { released: 1_700_000_000_000 },
    variants: [],
    cost: [],
  },
] satisfies ModelInfo[];
const switchboardProviders = [
  {
    id: switchboardModel.providerID,
    name: "Switchboard Gateway",
    activation: "enabled",
    package: "switchboard",
  },
] satisfies ProviderInfo[];
const emptyLocationLists = new Set([
  "/api/command",
  "/api/skill",
  "/api/integration",
  "/api/mcp",
  "/api/reference",
  "/api/shell",
  "/api/form",
  "/api/vcs/status",
  "/api/vcs/branch",
  "/api/vcs/diff",
]);

const pageQuery = Schema.Struct({
  limit: Schema.optionalKey(
    Schema.NumberFromString.check(
      Schema.isInt(),
      Schema.isGreaterThanOrEqualTo(1),
      // R35: an ordinary screen page holds at most 200 whole messages.
      Schema.isLessThanOrEqualTo(ORDINARY_PAGE_MESSAGE_LIMIT),
    ),
  ),
  order: Schema.optionalKey(Schema.Literals(["asc", "desc"])),
  type: Schema.optionalKey(
    Schema.Literals([
      "user",
      "synthetic",
      "agent-switched",
      "model-switched",
      "location-switched",
      "system",
      "skill",
      "shell",
      "assistant",
      "compaction",
      "idle",
    ]),
  ),
  cursor: Schema.optionalKey(Schema.String),
});

export interface OpenCodeShimHandle {
  readonly fetch: InProcessFetch;
  readonly status: ShimStatusController;
}

/**
 * Create the Stage 1 OpenCode HTTP/SSE shim (R20-R29, R52, R53):
 * - Keeps NO session history store of its own; every `/api/session/:id/message`
 *   request flows through `SessionPublicationGate` backed by the real local gateway.
 * - Lists our effect-free local plugins via `GET /api/plugin`.
 * - Allowlists ONLY our plugin's typed RPC routes (`POST /api/rpc/switchboard.stage1/*`)
 *   and refuses every other M3 write with zero gateway forwarding.
 */
export function createOpenCodeShimWithController(options: ShimOptions): OpenCodeShimHandle {
  const { attached } = options;
  const { directory, projectId, name } = attached.workspace;
  const fixtureLocation = { directory };
  const fixtureProject = {
    id: projectId,
    canonical: directory,
    name,
    time: { created: attached.created, updated: attached.created, active: attached.created },
    sandboxes: [],
  } satisfies Project;
  const location = {
    ...fixtureLocation,
    project: { id: projectId, directory, canonical: directory },
  } satisfies LocationPublicInfo;
  const atLocation = <ResponseData>(data: ResponseData): Response =>
    Response.json({ location: fixtureLocation, data });

  const toSessionInfo = (item: AttachedSession): SessionInfo => ({
    id: item.id,
    projectID: item.workspace.projectId,
    location: { directory: item.workspace.directory },
    agent: switchboardAgent.id,
    model: switchboardModel,
    title: item.title,
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: item.created, updated: item.created },
  });

  const allSessions = [attached, ...(options.additionalSessions ?? [])];
  const sessionsById = new Map<string, SessionInfo>(
    allSessions.map((item) => [item.id, toSessionInfo(item)]),
  );
  const gatesById = new Map<string, SessionPublicationGate>([[attached.id, options.publicationGate]]);
  if (options.additionalGates) {
    for (const [id, gate] of options.additionalGates) gatesById.set(id, gate);
  }
  const searchRoutes = new ShimSearchRoutes({
    searchReader: options.searchReader ?? ((): undefined => undefined),
    gates: gatesById,
    trace: options.trace,
  });

  let currentLink: PluginLinkState = options.initialLinkState ?? { kind: "connected" };
  let currentApproval: PluginApprovalState = options.initialApprovalState ?? { kind: "none" };
  const staleIds = new Set<string>();
  let refusedWriteCount = 0;

  const statusPayload = (): PluginStatusResponse => ({
    link: currentLink,
    approval: currentApproval,
    staleSessionIds: [...staleIds],
  });

  const broadcastStatus = (): void => {
    options.events.emitRpcEvent(SWITCHBOARD_PLUGIN_RPC_ID, "statusChanged", statusPayload());
  };

  const statusController: ShimStatusController = {
    setLinkState(link): void {
      currentLink = link;
      broadcastStatus();
    },
    setApprovalState(approval): void {
      currentApproval = approval;
      broadcastStatus();
    },
    markSessionStale(sessionId, reason, refreshNow = false): void {
      staleIds.add(sessionId);
      options.events.emitRpcEvent(SWITCHBOARD_PLUGIN_RPC_ID, "stale", {
        sessionId,
        reason,
        refreshNow,
      });
      broadcastStatus();
    },
    clearSessionStale(sessionId): void {
      if (staleIds.delete(sessionId)) broadcastStatus();
    },
    getStatus: statusPayload,
    getRefusedWriteCount: (): number => refusedWriteCount,
  };

  const pluginInventory = (): readonly Record<string, unknown>[] => {
    const entries: Record<string, unknown>[] = [];
    for (const extra of options.extraPlugins ?? []) {
      entries.push({
        id: extra.id,
        source: { type: "local", path: extra.path },
        features: { tui: true },
        state: { status: "active" },
      });
    }
    if (options.pluginDirectory) {
      entries.push({
        id: SWITCHBOARD_PLUGIN_RPC_ID,
        source: { type: "local", path: options.pluginDirectory },
        features: { tui: true },
        state: { status: "active" },
      });
    }
    return entries;
  };

  const routeFetch: InProcessFetch = async (request): Promise<Response> => {
    const url = new URL(request.url);
    const pathname = url.pathname;
    const query = url.searchParams;
    const response = await respond();
    options.trace({
      kind: "route",
      method: request.method,
      path: pathname,
      status: response.status,
    });
    return response;

    async function respond(): Promise<Response> {
      if (request.method === "POST" && pathname === "/api/rpc/opencode.goal/get") {
        return unavailable();
      }

      // Allowlist ONLY our typed Stage 1 plugin RPC calls in M3 (R25, R28).
      const rpcPrefix = `/api/rpc/${SWITCHBOARD_PLUGIN_RPC_ID}/`;
      if (request.method === "POST" && pathname.startsWith(rpcPrefix)) {
        const method = pathname.slice(rpcPrefix.length);
        return handlePluginRpc(method, request);
      }

      // Refuse EVERY other non-GET write in M3 read-only mode (R28).
      if (request.method !== "GET") {
        refusedWriteCount += 1;
        options.trace({ kind: "m3-write-refused", method: request.method, path: pathname });
        return refuse(400, "BadRequest", "Session mutations are disabled in M3 read-only mode");
      }

      const sessionMatch = /^\/api\/session\/([^/]+)(\/.*)?$/.exec(pathname);
      if (sessionMatch && pathname !== "/api/session/active") {
        const rawSessionId = sessionMatch[1];
        if (!rawSessionId) return unavailable();
        const sessionId = decodeURIComponent(rawSessionId);
        const subroute = sessionMatch[2] ?? "";
        const info = sessionsById.get(sessionId);
        if (!info) {
          return refuse(404, "NotFound", "Session is outside this attachment");
        }
        if (subroute === "") {
          return Response.json({ data: info });
        }
        if (subroute === "/message") {
          const gate = gatesById.get(sessionId);
          if (!gate) return refuse(404, "NotFound", "Session gate unavailable");
          return handleTranscriptPage(sessionId, gate, options.events, options.trace, query, request.signal);
        }
        if (subroute.startsWith("/message/")) {
          const rawMsgId = subroute.slice("/message/".length);
          if (!rawMsgId) return unavailable();
          const messageId = decodeURIComponent(rawMsgId);
          const gate = gatesById.get(sessionId);
          const found = gate?.getLoadedMessage(messageId);
          if (!found) return refuse(404, "NotFound", "Message is not loaded in this session");
          gate?.notifyMessageReplaced(messageId);
          return Response.json({ data: found });
        }
        if (subroute === "/inbox" || subroute === "/form" || subroute === "/permission") {
          // R28: Never list waiting approvals or forms to OpenCode's composer-blocking prompt in M3.
          return Response.json({ data: [] });
        }
        return unavailable();
      }

      const requestedSession = query.get("sessionID");
      if (requestedSession !== null && !sessionsById.has(requestedSession)) {
        return refuse(404, "NotFound", "Session is outside this attachment");
      }

      switch (pathname) {
        case "/api/info":
          return Response.json({
            version: "0.1.0",
            pid: process.pid,
            urls: [],
            paths: { tmp: options.temporaryDirectory },
            capabilities: { persistentPty: false },
          } satisfies ServerInfo);
        case "/api/fs/list":
          return query.has("path")
            ? unavailable()
            : Response.json({ location: fixtureLocation, data: [] });
        case "/api/location":
          return Response.json(location);
        case "/api/event":
          return options.events.open(request.signal);
        case "/api/plugin":
          return Response.json({
            location,
            data: pluginInventory(),
          });
        case "/api/session": {
          const matched = [...sessionsById.values()].filter((item) => sessionMatches(query, item));
          return Response.json({
            data: matched,
            cursor: {},
          } satisfies SessionsResponse);
        }
        case "/api/session/active":
          return Response.json({ data: {} });
        case "/api/permission/request":
        case "/api/permission/saved":
          return Response.json({ data: [] });
        case "/api/project":
          return Response.json([fixtureProject]);
        case "/api/vcs":
          return atLocation({ branch: {} } satisfies VcsGetOutput["data"]);
        case "/api/vcs/base":
        case "/api/experimental/usage/limits":
          return atLocation(null);
        case "/api/config":
          return Response.json([]);
        case "/api/mcp/resource":
          return Response.json({
            location: fixtureLocation,
            data: { resources: [], templates: [] },
          } satisfies McpResourceCatalogOutput);
        case "/api/experimental/migration/v1":
          return Response.json({
            status: "completed",
          } satisfies ExperimentalMigrationV1StatusOutput);
        case "/api/agent":
          return atLocation([switchboardAgent]);
        case "/api/model":
          return atLocation(switchboardCatalog);
        case "/api/provider":
          return atLocation(switchboardProviders);
        default:
          return emptyLocationLists.has(pathname) ? atLocation([]) : unavailable();
      }
    }

    async function handlePluginRpc(method: string, req: Request): Promise<Response> {
      let bodyText: string;
      let parsed: unknown;
      try {
        bodyText = await req.text();
        parsed = parseWireJson(bodyText);
      } catch {
        return refuse(400, "BadRequest", "Invalid plugin RPC JSON payload");
      }
      // OpenCode's RPC channel wraps method inputs in `{ input: <payload> }` (protocol/src/groups/rpc.ts).
      if (
        typeof parsed !== "object" ||
        parsed === null ||
        Array.isArray(parsed) ||
        !("input" in parsed)
      ) {
        return refuse(400, "BadRequest", "Expected OpenCode RpcInput envelope { input }");
      }
      const raw = parsed.input;
      const strict = { onExcessProperty: "error" } as const;
      switch (method) {
        case "status": {
          let decoded: typeof PluginStatusRequest.Type;
          try {
            decoded = Schema.decodeUnknownSync(PluginStatusRequest, strict)(raw);
          } catch {
            return refuse(400, "BadRequest", "Invalid plugin status request");
          }
          options.onPluginRpcCall?.("status", decoded);
          return Response.json({ output: statusPayload() });
        }
        case "witnessAck": {
          let decoded: typeof PluginWitnessAckRequest.Type;
          try {
            decoded = Schema.decodeUnknownSync(PluginWitnessAckRequest, strict)(raw);
          } catch {
            return refuse(400, "BadRequest", "Invalid witnessAck payload");
          }
          options.onPluginRpcCall?.("witnessAck", decoded);
          const gate = gatesById.get(decoded.sessionId);
          const recorded = gate
            ? gate.receiveWitnessAck({
                ...decoded,
                generation: Number(decoded.generation),
              })
            : false;
          options.trace({
            kind: "witness-ack",
            sessionId: decoded.sessionId,
            groupId: decoded.groupId,
            accepted: decoded.accepted,
            recorded,
            generation: Number(decoded.generation),
          });
          return Response.json({ output: { recorded } });
        }
        case "witnessAnswer": {
          let decoded: typeof PluginWitnessAnswerRequest.Type;
          try {
            decoded = Schema.decodeUnknownSync(PluginWitnessAnswerRequest, strict)(raw);
          } catch {
            return refuse(400, "BadRequest", "Invalid witnessAnswer payload");
          }
          options.onPluginRpcCall?.("witnessAnswer", decoded);
          const gate = gatesById.get(decoded.sessionId);
          const accepted = gate
            ? gate.receiveWitnessAnswer({
                ...decoded,
                generation: Number(decoded.generation),
              })
            : false;
          const confirmed = accepted && decoded.matched && !(gate?.isPositionFrozen() ?? true);
          if (confirmed) {
            statusController.clearSessionStale(decoded.sessionId);
          }
          options.trace({
            kind: "witness-answer",
            sessionId: decoded.sessionId,
            groupId: decoded.groupId ?? "",
            markerNonce: decoded.markerNonce,
            matched: decoded.matched,
            accepted,
            actualDigest: decoded.actualDigest,
            confirmedPosition: gate ? gate.getConfirmedPosition().toString() : "0",
            positionFrozen: gate ? gate.isPositionFrozen() : true,
            generation: gate ? gate.getGeneration() : 0,
          });
          if (confirmed) {
            options.onWitnessConfirmed?.(decoded.sessionId);
          }
          return Response.json({ output: { accepted } });
        }
        case "search": {
          let decoded: typeof PluginSearchRequest.Type;
          try {
            decoded = Schema.decodeUnknownSync(PluginSearchRequest, strict)(raw);
          } catch {
            return refuse(400, "BadRequest", "Invalid search payload");
          }
          options.onPluginRpcCall?.("search", decoded);
          return Response.json({ output: await searchRoutes.search(decoded) });
        }
        case "hitContext": {
          let decoded: typeof PluginHitContextRequest.Type;
          try {
            decoded = Schema.decodeUnknownSync(PluginHitContextRequest, strict)(raw);
          } catch {
            return refuse(400, "BadRequest", "Invalid hitContext payload");
          }
          options.onPluginRpcCall?.("hitContext", decoded);
          return Response.json({ output: await searchRoutes.hitContext(decoded, req.signal) });
        }
        case "openHit": {
          let decoded: typeof PluginOpenHitRequest.Type;
          try {
            decoded = Schema.decodeUnknownSync(PluginOpenHitRequest, strict)(raw);
          } catch {
            return refuse(400, "BadRequest", "Invalid openHit payload");
          }
          options.onPluginRpcCall?.("openHit", decoded);
          return Response.json({ output: searchRoutes.openHit(decoded) });
        }
        default:
          return refuse(404, "NotFound", `Unknown plugin RPC method: ${method}`);
      }
    }
  };

  return { fetch: routeFetch, status: statusController };
}

export function createOpenCodeShim(options: ShimOptions): InProcessFetch {
  return createOpenCodeShimWithController(options).fetch;
}

function sessionMatches(query: URLSearchParams, session: SessionInfo): boolean {
  const directory = query.get("directory");
  const projectId = query.get("projectID");
  const parentId = query.get("parentID");
  const search = query.get("search");
  return (
    (directory === null || directory === session.location.directory) &&
    (projectId === null || projectId === session.projectID) &&
    (parentId === null || parentId === "null") &&
    (search === null ||
      search.trim().length === 0 ||
      (session.title ?? "").toLowerCase().includes(search.trim().toLowerCase())) &&
    query.get("archived") !== "true"
  );
}

async function handleTranscriptPage(
  sessionId: string,
  gate: SessionPublicationGate,
  events: OpenCodeStream,
  trace: CompositionTrace,
  query: URLSearchParams,
  signal: AbortSignal,
): Promise<Response> {
  let decoded: typeof pageQuery.Type;
  try {
    decoded = Schema.decodeUnknownSync(pageQuery)(Object.fromEntries(query));
  } catch {
    return refuse(400, "BadRequest", "Invalid transcript page");
  }
  const { limit = 20, order = "desc", cursor, type } = decoded;
  const answer = await gate.handlePageRequest({ limit, order, cursor, type, signal });
  trace({
    kind: "page-served",
    sessionId,
    status: answer.status,
    rows: answer.data?.length ?? 0,
    hasNextCursor: answer.nextCursor !== undefined,
    groupId: answer.groupId ?? "",
    cutSequence: answer.cutSequence?.toString() ?? "",
    confirmedPosition: gate.getConfirmedPosition().toString(),
    heldLive: gate.getHeldLiveCount(),
  });
  if (answer.status === 409) {
    return refuse(409, "Conflict", answer.error ?? "Stale transcript cursor");
  }
  if (answer.status === 503) {
    return refuse(503, "ServiceUnavailable", answer.error ?? "Witness declined page load");
  }
  for (const msg of answer.data ?? []) {
    events.markMessageLoaded(msg.id, msg.type === "assistant" && msg.time.completed !== undefined);
  }
  return Response.json({
    data: [...(answer.data ?? [])],
    cursor: answer.nextCursor !== undefined ? { next: answer.nextCursor } : {},
  } satisfies SessionMessagesResponse);
}

function unavailable(): Response {
  return refuse(404, "NotFound", "Capability unavailable in this fixture");
}

function refuse(status: number, tag: string, message: string): Response {
  return Response.json({ _tag: tag, message }, { status });
}
