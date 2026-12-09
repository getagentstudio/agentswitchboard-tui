import {
  switchboardPluginRpcContract,
  type PluginApprovalState,
  type PluginLinkState,
  type PluginSearchOpenEvent,
  type PluginStaleEvent,
  type PluginStatusResponse,
  type PluginWitnessBeginEvent,
  type PluginWitnessCheckEvent,
} from "../generated-plugin-contract.ts";
import { isPluginSearchOpenEvent, type SearchRpc } from "../search-plugin.ts";
import { readStoreOwnedProjection } from "../canonical-projection.ts";

export interface TrackedLoad {
  readonly groupId: string;
  readonly kind: "first" | "older";
  state: "attaching" | "attached" | "declined";
  end?: "resolved" | "rejected" | "loading-ended";
  /** For an attached first-page load: settles when OpenCode's sync for it settles. */
  settled?: Promise<void>;
  preIds?: ReadonlySet<string>;
  preMore?: boolean;
}

function formatAsOf(asOfMs: number): string {
  const date = new Date(asOfMs);
  if (Number.isNaN(date.getTime())) return String(asOfMs);
  return date.toISOString().slice(11, 19);
}

export function formatLinkStatusLine(link: PluginLinkState): string {
  switch (link.kind) {
    case "connected":
      return "Link: connected";
    case "reconnecting":
      return `Link: reconnecting (as of ${formatAsOf(link.asOfMs)})`;
    case "catchingUp":
      return `Link: catching up (as of ${formatAsOf(link.asOfMs)})`;
    case "lost":
      return `Link: lost — ${link.reason} (as of ${formatAsOf(link.asOfMs)})`;
  }
}

export function formatApprovalStatusLine(approval: PluginApprovalState): string {
  switch (approval.kind) {
    case "none":
      return "";
    case "unavailable":
      return `Approvals: unavailable (${approval.reason})`;
    case "waitingApproval":
      return approval.message || "waiting for an approval; answer it in Central";
    case "waitingQuestion":
      return approval.message || "waiting for a question; answer it in Central";
  }
}

export interface PluginHostData {
  readonly on: (event: string, listener: (payload: { readonly data: unknown }) => void) => (() => void) | void;
  readonly session: {
    readonly get?: (id: string) => { readonly id: string; readonly title: string; readonly revert?: unknown } | undefined;
    readonly message: {
      readonly list: (id: string) => readonly { readonly id: string }[];
      readonly sync?: (id: string) => Promise<unknown>;
      readonly loading?: (id: string) => boolean;
      readonly more?: (id: string) => boolean;
      readonly invalidate?: (id: string) => void;
    };
    readonly status: (id: string) => unknown;
    readonly pending: { readonly list: (id: string) => readonly unknown[] };
    readonly permission?: { readonly list: (id: string) => readonly unknown[] };
    readonly form?: { readonly list: (id: string) => readonly unknown[] };
  };
}

export interface PluginHostContext {
  readonly client: {
    readonly rpc: (contract: typeof switchboardPluginRpcContract) => SearchRpc & {
      readonly status: (input: { readonly sessionId: string }) => Promise<PluginStatusResponse>;
      readonly witnessAck: (input: Record<string, unknown>) => Promise<{ readonly recorded: boolean }>;
      readonly witnessAnswer: (input: Record<string, unknown>) => Promise<{ readonly accepted: boolean }>;
    };
    readonly session?: {
      readonly list?: (input: { readonly limit?: number }) => Promise<{
        readonly data: readonly { readonly id: string }[];
      }>;
    };
  };
  readonly data: PluginHostData;
  readonly keymap: {
    readonly layer: (factory: () => Record<string, unknown>) => (() => void) | void;
  };
  readonly ui: {
    readonly slot: (claim: {
      readonly append: string;
      readonly render: (input: { readonly sessionID?: string }) => unknown;
    }) => (() => void) | void;
    readonly router: {
      readonly register: (page: { readonly name: string; readonly render: () => unknown }) => (() => void) | void;
      readonly navigate: (
        destination:
          | { readonly type: "plugin"; readonly name: string }
          | { readonly type: "session"; readonly sessionID: string },
      ) => void;
    };
    readonly tabs?: {
      readonly enabled?: () => boolean;
      readonly list?: () => readonly { readonly sessionID: string; readonly active: boolean }[];
      readonly open?: (sessionID: string) => boolean;
    };
  };
}

export interface Stage1PluginCallbacks {
  readonly onStatus: (status: PluginStatusResponse) => void;
  readonly onStaleAdded: (sessionId: string) => void;
  readonly onStaleCleared: (sessionId: string) => void;
  readonly watchLoadingEnd: (checkLoading: () => boolean, onEnded: () => void) => void;
  readonly renderFooter: (input: { readonly sessionID?: string }) => unknown;
  readonly renderSearchPage: () => unknown;
  /** The session search page (`M13`), registered beside the status page when present. */
  readonly renderSessionSearchPage?: () => unknown;
  /** The search-open load token for this first-page begin, when it is the plugin's own load. */
  readonly loadTokenFor?: (begin: PluginWitnessBeginEvent) => string | undefined;
  readonly onSearchOpen?: (event: PluginSearchOpenEvent) => void;
}


function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isStringArray(value: unknown): value is readonly string[] {
  return Array.isArray(value) && value.every((entry) => typeof entry === "string");
}

function isPluginLinkState(value: unknown): value is PluginLinkState {
  if (!isRecord(value) || typeof value.kind !== "string") return false;
  switch (value.kind) {
    case "connected":
      return true;
    case "reconnecting":
    case "catchingUp":
      return typeof value.asOfMs === "number";
    case "lost":
      return typeof value.asOfMs === "number" && typeof value.reason === "string";
    default:
      return false;
  }
}

function isPluginApprovalState(value: unknown): value is PluginApprovalState {
  if (!isRecord(value) || typeof value.kind !== "string") return false;
  switch (value.kind) {
    case "none":
      return true;
    case "unavailable":
      return typeof value.reason === "string";
    case "waitingApproval":
    case "waitingQuestion":
      return typeof value.count === "number" && typeof value.message === "string";
    default:
      return false;
  }
}

function isPluginStatusResponse(value: unknown): value is PluginStatusResponse {
  return (
    isRecord(value) &&
    isPluginLinkState(value.link) &&
    isPluginApprovalState(value.approval) &&
    isStringArray(value.staleSessionIds)
  );
}

function isPluginStaleEvent(value: unknown): value is PluginStaleEvent {
  return (
    isRecord(value) &&
    typeof value.sessionId === "string" &&
    typeof value.reason === "string" &&
    typeof value.refreshNow === "boolean"
  );
}

function isPluginWitnessBeginEvent(value: unknown): value is PluginWitnessBeginEvent {
  return (
    isRecord(value) &&
    typeof value.groupId === "string" &&
    (value.kind === "first" || value.kind === "older") &&
    typeof value.sessionId === "string" &&
    typeof value.machineId === "string" &&
    typeof value.consumerId === "string" &&
    typeof value.linkId === "string" &&
    typeof value.attachmentId === "string" &&
    typeof value.historyId === "string" &&
    typeof value.generation === "number"
  );
}

function isPluginWitnessCheckEvent(value: unknown): value is PluginWitnessCheckEvent {
  return (
    isRecord(value) &&
    (value.groupId === undefined || value.groupId === null || typeof value.groupId === "string") &&
    typeof value.markerNonce === "string" &&
    typeof value.sessionId === "string" &&
    typeof value.machineId === "string" &&
    typeof value.consumerId === "string" &&
    typeof value.linkId === "string" &&
    typeof value.attachmentId === "string" &&
    typeof value.historyId === "string" &&
    typeof value.generation === "number" &&
    typeof value.rangeStart === "string" &&
    typeof value.rangeEnd === "string" &&
    typeof value.expectDigest === "string"
  );
}

export interface Stage1PluginHandle {
  readonly dispose: () => void;
  /** Settles once every first-page load of the session already in flight has settled. */
  readonly firstLoadsSettled: (sessionId: string) => Promise<void>;
}

export function attachStage1Plugin(
  context: PluginHostContext,
  callbacks: Stage1PluginCallbacks,
): () => void {
  return attachStage1PluginWithHandle(context, callbacks).dispose;
}

export function attachStage1PluginWithHandle(
  context: PluginHostContext,
  callbacks: Stage1PluginCallbacks,
): Stage1PluginHandle {
  const rpc = context.client.rpc(switchboardPluginRpcContract);
  const msg = context.data.session.message;

  // A30 fail-closed runtime capability checks.
  const canObserveOlderLoads =
    typeof msg.loading === "function" && typeof msg.more === "function";
  const canAttachFirstLoad = typeof msg.sync === "function";

  const trackedLoads = new Map<string, TrackedLoad>();
  const trackedKey = (sessionId: string, groupId: string): string => `${sessionId}:${groupId}`;
  const cleanups: (() => void)[] = [];
  const registerCleanup = (maybeDispose: (() => void) | void): void => {
    if (typeof maybeDispose === "function") cleanups.push(maybeDispose);
  };

  void rpc
    .status({ sessionId: "" })
    .then((response) => callbacks.onStatus(response))
    .catch((): void => {});

  if (context.client.session?.list && context.ui.tabs?.enabled?.() && context.ui.tabs.open) {
    const openTab = context.ui.tabs.open;
    void context.client.session
      .list({ limit: 50 })
      .then((response) => {
        for (const item of response.data) {
          openTab(item.id);
        }
      })
      .catch((): void => {});
  }

  registerCleanup(
    context.data.on("rpc.switchboard.stage1.statusChanged", (event) => {
      if (!isPluginStatusResponse(event.data)) return;
      callbacks.onStatus(event.data);
    }),
  );

  registerCleanup(
    context.data.on("rpc.switchboard.stage1.stale", (event) => {
      if (!isPluginStaleEvent(event.data)) return;
      const payload = event.data;
      callbacks.onStaleAdded(payload.sessionId);
      // OpenCode's data layer already invalidated cached reads on SSE disconnect;
      // avoid re-invalidating an in-flight reconnect reload so sync() joins it
      // while still starting reloads for any background open tabs.
      if (payload.reason !== "screen-stream-reconnected") {
        msg.invalidate?.(payload.sessionId);
      }
      if (payload.refreshNow) {
        void msg.sync?.(payload.sessionId).catch((): void => {});
      }
    }),
  );

  registerCleanup(
    context.data.on("rpc.switchboard.stage1.witnessBegin", (event) => {
      if (!isPluginWitnessBeginEvent(event.data)) return;
      const begin = event.data;
      // Decided on receipt, before any await, so ordering against the plugin's own load holds.
      const loadToken = begin.kind === "first" ? callbacks.loadTokenFor?.(begin) : undefined;
      void (async (): Promise<void> => {
        const tracked: TrackedLoad = {
          groupId: begin.groupId,
          kind: begin.kind,
          state: "attaching",
        };
        trackedLoads.set(trackedKey(begin.sessionId, begin.groupId), tracked);

        const sendAck = (accepted: boolean, reason?: string): void => {
          void rpc
            .witnessAck({
              groupId: begin.groupId,
              sessionId: begin.sessionId,
              machineId: begin.machineId,
              consumerId: begin.consumerId,
              linkId: begin.linkId,
              attachmentId: begin.attachmentId,
              historyId: begin.historyId,
              generation: begin.generation,
              accepted,
              ...(reason !== undefined ? { reason } : {}),
              ...(accepted && loadToken !== undefined ? { loadToken } : {}),
            })
            .catch((): void => {});
        };

        if (begin.kind === "first") {
          if (!canAttachFirstLoad || !msg.sync) {
            tracked.state = "declined";
            sendAck(false, "a30-sync-unavailable");
            return;
          }
          let settled = false;
          const promise = msg.sync(begin.sessionId);
          void promise.then(
            () => {
              settled = true;
            },
            () => {
              settled = true;
            },
          );
          for (let tick = 0; tick < 3; tick++) await Promise.resolve();
          if (settled) {
            tracked.state = "declined";
            sendAck(false, "first-load-already-settled");
            return;
          }
          tracked.state = "attached";
          tracked.settled = promise.then(
            () => {
              tracked.end = "resolved";
            },
            () => {
              tracked.end = "rejected";
            },
          );
          sendAck(true);
          return;
        }

        // Older chain load: requires A30 loading() & more() capabilities.
        if (!canObserveOlderLoads || !msg.loading || !msg.more) {
          tracked.state = "declined";
          sendAck(false, "a30-older-load-capabilities-missing");
          return;
        }
        if (!msg.loading(begin.sessionId)) {
          tracked.state = "declined";
          sendAck(false, "older-load-not-active");
          return;
        }
        tracked.state = "attached";
        tracked.preIds = new Set(msg.list(begin.sessionId).map((item) => item.id));
        tracked.preMore = msg.more(begin.sessionId);
        callbacks.watchLoadingEnd(
          () => Boolean(msg.loading?.(begin.sessionId)),
          () => {
            tracked.end = "loading-ended";
          },
        );
        sendAck(true);
      })();
    }),
  );

  registerCleanup(
    context.data.on("rpc.switchboard.stage1.witnessCheck", (event) => {
      if (!isPluginWitnessCheckEvent(event.data)) return;
      const check = event.data;
      void (async (): Promise<void> => {
        const tracked = check.groupId
          ? trackedLoads.get(trackedKey(check.sessionId, check.groupId))
          : undefined;
        const deadline = performance.now() + 500;
        while (
          check.groupId &&
          tracked?.state === "attached" &&
          !tracked.end &&
          performance.now() < deadline
        ) {
          await new Promise((resolve) => setTimeout(resolve, 2));
        }

        if (!msg.more) {
          void rpc
            .witnessAnswer({
              ...(check.groupId !== undefined ? { groupId: check.groupId } : {}),
              markerNonce: check.markerNonce,
              sessionId: check.sessionId,
              machineId: check.machineId,
              consumerId: check.consumerId,
              linkId: check.linkId,
              attachmentId: check.attachmentId,
              historyId: check.historyId,
              generation: check.generation,
              rangeStart: check.rangeStart,
              rangeEnd: check.rangeEnd,
              matched: false,
              actualDigest: "",
              detail: "a30-more-unavailable",
            })
            .catch((): void => {});
          return;
        }

        const capture = readStoreOwnedProjection(
          {
            session: {
              get: context.data.session.get,
              message: {
                list: msg.list,
                more: msg.more,
              },
              status: context.data.session.status,
              pending: context.data.session.pending,
              permission: context.data.session.permission,
              form: context.data.session.form,
            },
          },
          check.sessionId,
        );

        if (!capture.ok) {
          void rpc
            .witnessAnswer({
              ...(check.groupId !== undefined ? { groupId: check.groupId } : {}),
              markerNonce: check.markerNonce,
              sessionId: check.sessionId,
              machineId: check.machineId,
              consumerId: check.consumerId,
              linkId: check.linkId,
              attachmentId: check.attachmentId,
              historyId: check.historyId,
              generation: check.generation,
              rangeStart: check.rangeStart,
              rangeEnd: check.rangeEnd,
              matched: false,
              actualDigest: "",
              detail: capture.reason,
            })
            .catch((): void => {});
          return;
        }

        const ids = msg.list(check.sessionId).map((item) => item.id);
        const newMessages = tracked?.preIds
          ? ids.filter((id) => !tracked.preIds?.has(id)).length
          : 0;
        const progressOk =
          !tracked ||
          tracked.kind !== "older" ||
          newMessages > 0 ||
          (tracked.preMore === true && capture.snapshot.more === false);
        const loadCompleted =
          !check.groupId ||
          (tracked?.state === "attached" &&
            (tracked.end === "resolved" || tracked.end === "loading-ended"));
        const matched =
          loadCompleted &&
          !capture.duplicateIds &&
          progressOk &&
          capture.digest === check.expectDigest;

        if (matched) callbacks.onStaleCleared(check.sessionId);

        void rpc
          .witnessAnswer({
            ...(check.groupId !== undefined ? { groupId: check.groupId } : {}),
            markerNonce: check.markerNonce,
            sessionId: check.sessionId,
            machineId: check.machineId,
            consumerId: check.consumerId,
            linkId: check.linkId,
            attachmentId: check.attachmentId,
            historyId: check.historyId,
            generation: check.generation,
            rangeStart: check.rangeStart,
            rangeEnd: check.rangeEnd,
            matched,
            actualDigest: capture.digest,
            detail: matched
              ? "ok"
              : `loadCompleted=${String(loadCompleted)} dup=${String(capture.duplicateIds)} progressOk=${String(progressOk)}`,
          })
          .catch((): void => {});
      })();
    }),
  );

  registerCleanup(
    context.ui.slot({
      append: "prompt.footer.status",
      render: callbacks.renderFooter,
    }),
  );
  registerCleanup(
    context.ui.slot({
      append: "home.footer.status",
      render: callbacks.renderFooter,
    }),
  );

  registerCleanup(
    context.ui.router.register({
      name: "search",
      render: callbacks.renderSearchPage,
    }),
  );

  registerCleanup(
    context.data.on("rpc.switchboard.stage1.searchOpen", (event) => {
      if (!isPluginSearchOpenEvent(event.data)) return;
      callbacks.onSearchOpen?.(event.data);
    }),
  );

  const renderSessionSearchPage = callbacks.renderSessionSearchPage;
  if (renderSessionSearchPage) {
    registerCleanup(
      context.ui.router.register({ name: "session-search", render: renderSessionSearchPage }),
    );
  }

  // Global palette command (mode: "global" required so palette can reach it, R25).
  registerCleanup(
    context.keymap.layer(() => ({
      mode: "global",
      commands: [
        {
          id: "switchboard.stage1.search",
          title: "Switchboard: Status & Search",
          group: "Switchboard",
          palette: true,
          slash: { name: "switchboard" },
          run: (): void => {
            context.ui.router.navigate({ type: "plugin", name: "search" });
          },
        },
        ...(renderSessionSearchPage
          ? [
              {
                id: "switchboard.stage1.session-search",
                title: "Switchboard: Search sessions",
                group: "Switchboard",
                palette: true,
                slash: { name: "search" },
                run: (): void => {
                  context.ui.router.navigate({ type: "plugin", name: "session-search" });
                },
              },
            ]
          : []),
      ],
    })),
  );

  return {
    dispose: (): void => {
      for (const dispose of cleanups) {
        if (typeof dispose === "function") dispose();
      }
    },
    firstLoadsSettled: async (sessionId): Promise<void> => {
      await Promise.all(
        [...trackedLoads.entries()]
          .filter(
            ([key, load]) =>
              key.startsWith(`${sessionId}:`) &&
              load.kind === "first" &&
              load.state === "attached" &&
              load.end === undefined,
          )
          .map(([, load]) => load.settled),
      );
    },
  };
}
