import type { TextMetrics } from "#app/session/text-width-metrics";
import { DailyRoutes, switchboardModel, type OpenCreatedSession } from "#app/opencode/shim-daily-routes";
import { SessionAliasMap } from "#app/opencode/shim-session-aliases";
import type { WorkspaceExt } from "#app/session/session-attachment";
import { sanitizeTerminalText } from "#app/session/terminal-text-sanitizer";
import type {
  ExperimentalMigrationV1StatusOutput,
  McpResourceCatalogOutput,
  LocationPublicInfo,
  Project,
  ServerInfo,
  SessionInboxUser,
  SessionInfo,
  SessionsResponse,
  VcsGetOutput,
} from "#opencode-client";
import { answerApprovalWrite, createShimApprovals, legacyApprovalRandomBytes, type ShimApprovalWiring } from "#app/approvals/shim-approval-routes";
import type { CompositionTrace, InProcessFetch } from "#app/launch/launch-transport";
import type { OpenCodeStream } from "#app/opencode/open-code-stream";
import type { SessionPublicationGate } from "#app/opencode/publication-gate";
import type { SessionDrivingController } from "#app/driving/session-driving-controller";
import { answerPluginInterrupt, answerScreenWrite, type DrivingRouteContext } from "#app/opencode/shim-driving-routes";
import { answerPluginRpc, refuse } from "#app/opencode/shim-plugin-rpc";
import { ShimSearchRoutes, type GatewaySearchReader } from "#app/opencode/shim-search-routes";
import {
  createShimStatusController,
  type ScreenFocusGateway,
  type ShimStatusController,
} from "#app/opencode/shim-status-controller";
import { answerTranscriptPage } from "#app/opencode/shim-transcript-page";
import {
  SWITCHBOARD_PLUGIN_RPC_ID,
  type PluginApprovalState,
  type PluginInterruptResponse,
  type PluginLinkState,
} from "#app/plugins/generated-plugin-contract";
import type { AttachedSession } from "#app/session/session-attachment";
import { staleReasonEvicts } from "#app/plugins/switchboard-stage1/stale-reasons";

export interface PluginEntryDescriptor {
  readonly id: string;
  readonly path: string;
}

export type ShimOptions = SharedShimOptions &
  (
    | {
        readonly attached: AttachedSession;
        readonly publicationGate: SessionPublicationGate;
        readonly initialListedSessions?: never;
        readonly ensureSessionAttached?: never;
      }
    | {
        readonly attached?: never;
        readonly publicationGate?: never;
        readonly initialListedSessions: readonly AttachedSession[];
        readonly ensureSessionAttached: (sessionId: string) => Promise<boolean>;
      }
  );

interface SharedShimOptions {
  readonly serverPid?: number;
  readonly randomBytes?: (count: number) => Uint8Array;
  readonly textMetrics?: TextMetrics;
  readonly workspaceExt?: WorkspaceExt;
  readonly openCreatedSession?: OpenCreatedSession;
  readonly scheduleNotice?: (delayMs: number, show: () => void) => void;
  readonly additionalSessions?: readonly AttachedSession[];
  readonly temporaryDirectory: string;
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
  /** Tells the Gateway which session the screen shows (`R10`). */
  readonly focusGateway?: ScreenFocusGateway;
  /** Moves the link's one live follow to the session now on the screen (Gap C). */
  readonly moveLiveFollow?: (sessionId: string) => Promise<void>;
  /** Test-only negative control (`V9` case 3); see `ShimStatusOptions`. */
  readonly markStaleOnBackgroundChange?: boolean;
  /** The screen's driving (M4); absent, every write is refused as in M3. */
  readonly driving?: SessionDrivingController;
  /** The screen's one clock; read for the times of events the shim makes itself. */
  readonly now?: () => number;
  /** Opens a fork's new session (R57); absent, a recorded fork is answered as not opened. */
  readonly openForkedSession?: ForkedSessionOpener;
  /** Central's approvals and questions through the Gateway (`R51`); absent, none are listed. */
  readonly approvals?: ShimApprovalWiring;
}

const emptyLocationLists = new Set([
  "/api/integration",
  "/api/mcp",
  "/api/reference",
  "/api/shell",
  "/api/form",
  "/api/vcs/status",
  "/api/vcs/branch",
  "/api/vcs/diff",
]);

export interface OpenCodeShimHandle {
  attachedInfo(id: string): SessionInfo | undefined;
  readonly fetch: InProcessFetch;
  readonly status: ShimStatusController;
  /**
   * Serves a session attached after the shim started (a fork's new session, R57) like the
   * sessions it started with; answers the session's info.
   */
  readonly registerAttachedSession: (session: AttachedSession, gate: SessionPublicationGate) => SessionInfo;
  /** Ends what the shim runs on its own: the approvals' periodic re-read and its reads in flight. */
  dispose(): void;
}

/** Opens a session a fork made and registers it on the shim; undefined when it cannot. */
export type ForkedSessionOpener = (sessionId: string) => Promise<SessionInfo | undefined>;

/**
 * Create the Stage 1 OpenCode HTTP/SSE shim (R20-R29, R52, R53):
 * - Keeps NO session history store of its own; every `/api/session/:id/message`
 *   request flows through `SessionPublicationGate` backed by the real local gateway.
 * - Lists our effect-free local plugins via `GET /api/plugin`.
 * - Takes our plugin's typed RPC routes (`POST /api/rpc/switchboard.stage1/*`), and every other
 *   write through `answerScreenWrite`: the prompt, stop, rename and fork go to the Gateway (M4),
 *   everything else is refused with its reason and nothing forwarded.
 */
export function createOpenCodeShimWithController(options: ShimOptions): OpenCodeShimHandle {
  const { attached } = options;
  const { directory, projectId, name } = attached?.workspace ?? {
    directory: "/",
    projectId: "global",
    name: "Switchboard",
  };
  const created = attached?.created ?? 0;
  const fixtureLocation = { directory };
  const fixtureProject = {
    id: projectId,
    canonical: directory,
    name,
    time: { created, updated: created, active: created },
    sandboxes: [],
  } satisfies Project;
  const location = {
    ...fixtureLocation,
    project: { id: projectId, directory, canonical: directory },
  } satisfies LocationPublicInfo;
  const atLocation = <ResponseData>(data: ResponseData): Response => Response.json({ location: fixtureLocation, data });

  const now = options.now ?? ((): number => 0);
  const aliases = new SessionAliasMap(now);
  const directoryFor = (item: AttachedSession): string => {
    const created = aliases.targetFor(item.id);
    if (created) return `/${created.endpoint.endpointId}/${item.id}`;
    if (options.additionalSessions?.length) {
      const endpoint = options.workspaceExt?.endpointId?.(item.id) ?? item.workspace.name;
      return `/${endpoint}/${item.id}`;
    }
    return item.workspace.directory;
  };
  const toSessionInfo = (item: AttachedSession): SessionInfo => ({
    id: item.id,
    projectID: attached ? item.workspace.projectId : projectId,
    location: { directory: directoryFor(item) },
    agent: "switchboard",
    model: switchboardModel,
    title: sanitizeTerminalText(item.title, { singleLine: true }),
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: item.created, updated: item.created },
  });

  const allSessions = attached ? [attached, ...(options.additionalSessions ?? [])] : options.initialListedSessions;
  const sessionsById = new Map<string, SessionInfo>(allSessions.map((item) => [item.id, toSessionInfo(item)]));
  const gatesById = new Map<string, SessionPublicationGate>();
  if (attached) gatesById.set(attached.id, options.publicationGate);
  if (options.additionalGates) {
    for (const [id, gate] of options.additionalGates) gatesById.set(id, gate);
  }
  const searchRoutes = new ShimSearchRoutes({
    searchReader: options.searchReader ?? ((): undefined => undefined),
    gates: gatesById,
    trace: options.trace,
  });

  let refusedWriteCount = 0;
  const statusController: ShimStatusController = createShimStatusController({
    events: options.events,
    trace: options.trace,
    initialLinkState: options.initialLinkState,
    initialApprovalState: options.initialApprovalState,
    initialSessionId: attached?.id,
    refusedWriteCount: (): number => refusedWriteCount,
    onSessionStale: (sessionId, reason): void => {
      if (staleReasonEvicts(reason)) gatesById.get(sessionId)?.markHistoryEvicted();
    },
    focusGateway: options.focusGateway,
    moveLiveFollow: options.moveLiveFollow,
    markStaleOnBackgroundChange: options.markStaleOnBackgroundChange,
    drivingFor: options.driving === undefined ? undefined : (sessionId) => options.driving?.drivingState(sessionId),
  });
  options.driving?.onDrivingChange((sessionId) => statusController.drivingChanged(sessionId));
  // A deleted or pulled-back prompt leaves the TUI's queue bar once its change is on record
  // (R48); a prompt sent now leaves it when its Router row lands.
  // When the Router uses a different id, the stream retracts the local echo (R47).
  options.events.onPromptLanded((sessionId, rowId) => gatesById.get(sessionId)?.retractQueuedPrompt(rowId));
  options.driving?.onQueueEntryRemoved((sessionId, inboxId, change) => {
    if (change !== "sendNow") {
      gatesById.get(sessionId)?.retractQueuedPrompt(inboxId);
      options.events.publishQueuedPromptCancelled(sessionId, inboxId, now());
    }
  });
  const firstPages = new Set<string>();
  const daily = new DailyRoutes({
    sessions: sessionsById,
    aliases,
    workspace: options.workspaceExt,
    openCreatedSession: options.openCreatedSession,
    events: options.events,
    defaultDirectory: directory,
    now,
    trace: options.trace,
    countRefusal: () => {
      refusedWriteCount++;
    },
    created: async (id, signal) => {
      firstPages.add(id);
      await statusController.focusSession(id, signal);
    },
  });
  const shimApprovals = options.approvals
    ? createShimApprovals(options.approvals, {
        events: options.events, trace: options.trace, now,
        randomBytes: options.randomBytes ?? legacyApprovalRandomBytes, textMetrics: options.textMetrics,
      }, statusController)
    : undefined;
  const approvals = shimApprovals?.controller;
  const drivingRoutes: DrivingRouteContext = {
    daily,
    scheduleNotice: options.scheduleNotice,
    onQueuedPromptShown: (sessionId, row) => gatesById.get(sessionId)?.admitQueuedPrompt(row),
    driving: options.driving,
    events: options.events,
    trace: options.trace,
    now,
    sessionAttached: (sessionId) => gatesById.has(sessionId),
    routerItemIdFor: (sessionId, messageId) => gatesById.get(sessionId)?.routerItemIdFor(messageId),
    applyRenamed: (sessionId, rawTitle): void => {
      const title = sanitizeTerminalText(rawTitle, { singleLine: true });
      const info = sessionsById.get(sessionId);
      if (info !== undefined) sessionsById.set(sessionId, { ...info, title });
      options.events.publishRenamed(sessionId, title, now());
    },
    openForkedSession: options.openForkedSession ?? (async (): Promise<undefined> => undefined),
    countRefusal: (): void => {
      refusedWriteCount += 1;
    },
  };
  const pluginRpcRoutes = {
    status: statusController,
    gatesById,
    ensureSessionAttached: options.ensureSessionAttached,
    searchRoutes,
    trace: options.trace,
    onPluginRpcCall: options.onPluginRpcCall,
    onWitnessConfirmed: (id: string): void => {
      options.onWitnessConfirmed?.(id);
      // OpenCode completes the empty optimistic page locally. Reload after the first
      // delivery is witnessed so an optimistic row cannot overwrite the page.
      if (firstPages.delete(id)) statusController.markSessionStale(id, "created-session", true);
    },
    interrupt: (sessionId: string, turnId: string): Promise<PluginInterruptResponse> =>
      answerPluginInterrupt(drivingRoutes, sessionId, turnId),
  };
  /** R48: the queue bar's prompts, the ones this screen queued that still wait at the Router. */
  const waitingPromptRows = (sessionId: string): SessionInboxUser[] =>
    (options.driving?.waitingPrompts(sessionId) ?? []).map(
      (entry) =>
        ({
          id: entry.inboxId,
          sessionID: sessionId,
          time: { created: entry.queuedAtMs },
          type: "user",
          payload: { text: sanitizeTerminalText(entry.text, { singleLine: true }) },
          delivery: "queue",
        }) satisfies SessionInboxUser,
    );
  /** Each gate expects what the shim shows beside its session's transcript (R53). */
  const readOwnedOverlayOf = (sessionId: string, gate: SessionPublicationGate): void => {
    gate.setOwnedOverlayReader(() => ({
      permissions: approvals?.shownPermissions(sessionId) ?? [],
      forms: approvals?.shownForms(sessionId) ?? [],
      pending: waitingPromptRows(sessionId),
      sessionTitle: sessionsById.get(sessionId)?.title,
    }));
  };
  for (const [sessionId, gate] of gatesById) {
    readOwnedOverlayOf(sessionId, gate);
    void daily.load(sessionId);
  }
  const registerAttachedSession = (session: AttachedSession, gate: SessionPublicationGate): SessionInfo => {
    const listed = sessionsById.get(session.id);
    const info = toSessionInfo(listed?.title ? { ...session, title: listed.title } : session);
    sessionsById.set(session.id, info);
    gatesById.set(session.id, gate);
    readOwnedOverlayOf(session.id, gate);
    void daily.load(session.id);
    options.trace({ kind: "session-registered", sessionId: session.id });
    return info;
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
        return answerPluginRpc(pluginRpcRoutes, pathname.slice(rpcPrefix.length), request);
      }

      // Answers to approvals and questions go to Central through the Gateway (R51).
      if (request.method === "POST" && /^\/api\/experimental\/session\/[^/]+\/wait$/.test(pathname)) {
        return answerScreenWrite(drivingRoutes, request, pathname.replace("/experimental", ""));
      }
      const answered = approvals && (await answerApprovalWrite(approvals, gatesById, request, pathname));
      if (answered) return answered;

      if (request.method === "POST" && pathname === "/api/session") return daily.create(request);
      if (request.method === "GET" && /^\/api\/experimental\/session\/[^/]+\/export$/.test(pathname)) {
        return answerScreenWrite(drivingRoutes, request, pathname.replace("/experimental", ""));
      }
      // Every other write: driving through the Gateway, or refused with its reason (M4).
      if (request.method !== "GET") return answerScreenWrite(drivingRoutes, request, pathname);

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
          if (gatesById.has(sessionId)) await daily.load(sessionId);
          return Response.json({ data: sessionsById.get(sessionId) });
        }
        if (
          !gatesById.has(sessionId) &&
          options.ensureSessionAttached &&
          ["/message", "/permission", "/form"].includes(subroute)
        ) {
          if (!(await options.ensureSessionAttached(sessionId)))
            return refuse(404, "NotFound", "Session unavailable on this Gateway");
        }
        if (subroute === "/message") {
          const gate = gatesById.get(sessionId);
          if (!gate) return refuse(404, "NotFound", "Session gate unavailable");
          return answerTranscriptPage({
            sessionId,
            gate,
            status: statusController,
            events: options.events,
            trace: options.trace,
            query,
            signal: request.signal,
          });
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
        if (approvals && subroute === "/permission") {
          return approvals.permissions(sessionId, request.signal);
        }
        if (approvals && subroute === "/form") {
          return approvals.forms(sessionId, request.signal);
        }
        if (subroute === "/inbox") {
          return Response.json({ data: waitingPromptRows(sessionId) });
        }
        if (subroute === "/form" || subroute === "/permission") {
          // Without Central's approvals behind the shim, nothing waits on the composer (R28).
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
            pid: options.serverPid ?? 0,
            urls: [],
            paths: { tmp: options.temporaryDirectory },
            capabilities: { persistentPty: false },
          } satisfies ServerInfo);
        case "/api/fs/list":
          return query.has("path") ? unavailable() : Response.json({ location: fixtureLocation, data: [] });
        case "/api/location": {
          const requested = query.get("location[directory]") ?? directory;
          const project =
            [...sessionsById.values()].find((item) => item.location.directory === requested)?.projectID ?? projectId;
          return Response.json({
            directory: requested,
            project: { id: project, directory: requested, canonical: requested },
          } satisfies LocationPublicInfo);
        }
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
        case "/api/model":
        case "/api/model/default":
        case "/api/skill":
        case "/api/command":
        case "/api/fs/find":
        case "/api/provider":
          return daily.get(pathname, query, request.signal);
        default:
          return emptyLocationLists.has(pathname) ? atLocation([]) : unavailable();
      }
    }
  };

  return {
    attachedInfo: (id) => sessionsById.get(id),
    fetch: routeFetch,
    status: statusController,
    registerAttachedSession,
    dispose: (): void => {
      daily.close();
      shimApprovals?.dispose();
    },
  };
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

function unavailable(): Response {
  return refuse(404, "NotFound", "Capability unavailable in this fixture");
}
