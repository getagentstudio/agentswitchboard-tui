import { guardDeferredCommands } from "./deferred-command-guards.ts";
import { StaleReloadHandler } from "./stale-reload-handler.ts";
import { staleReasonEvicts } from "./stale-reasons.ts";
import {
  switchboardPluginRpcContract,
  type PluginFocusResponse,
  type PluginInterruptResponse,
  type PluginSearchOpenEvent,
  type PluginSessionDriving,
  type PluginStatusResponse,
  type PluginWitnessBeginEvent,
} from "../generated-plugin-contract.ts";
import { InterruptKeyLayer } from "./interrupt-key-layer.ts";
import { isPluginSearchOpenEvent, type SearchRpc } from "../search-plugin.ts";
import { readStoreOwnedProjection } from "../canonical-projection.ts";
import {
  isPluginFocusResponse,
  isPluginStaleEvent,
  isPluginStatusResponse,
  isPluginWitnessBeginEvent,
  isPluginWitnessCheckEvent,
} from "./plugin-wire-guards.ts";

export interface TrackedLoad {
  readonly sessionId: string;
  readonly groupId: string;
  readonly kind: "first" | "older";
  state: "attaching" | "attached" | "declined";
  end?: "resolved" | "rejected" | "loading-ended";
  /** For an attached first-page load: settles when OpenCode's sync for it settles. */
  settled?: Promise<void>;
  /** Search must leave the store intact until the shim has received the witness answer. */
  witnessDone?: Promise<void>;
  resolveWitnessDone?: () => void;
  preIds?: ReadonlySet<string>;
  preMore?: boolean;
}

export interface PluginHostData {
  readonly on: (event: string, listener: (payload: { readonly data: unknown }) => void) => (() => void) | void;
  readonly session: {
    readonly evict?: (id: string) => void;
    readonly get?: (id: string) => { readonly id: string; readonly title: string; readonly revert?: unknown } | undefined;
    readonly message: {
      readonly list: (id: string) => readonly { readonly id: string }[];
      readonly sync?: (id: string) => Promise<unknown>;
      readonly loading?: (id: string) => boolean;
      readonly more?: (id: string) => boolean;
      readonly invalidate?: (id: string) => void;
    };
    readonly status: (id: string) => unknown;
    readonly pending: {
      readonly list: (id: string) => readonly unknown[];
      readonly sync?: (id: string) => Promise<unknown>;
    };
    readonly permission?: { readonly list: (id: string) => readonly unknown[] };
    readonly form?: { readonly list: (id: string) => readonly unknown[] };
  };
}

export interface PluginHostContext {
  /** The TUI's renderer; its focus events restart the interrupt count (R46). */
  readonly renderer?: {
    readonly on: (event: string, listener: () => void) => unknown;
    readonly off: (event: string, listener: () => void) => unknown;
    /** The focused text editor, if any (the composer when it has focus). */
    readonly currentFocusedEditor?: unknown;
  };
  readonly client: {
    readonly rpc: (contract: typeof switchboardPluginRpcContract) => SearchRpc & {
      readonly status: (input: { readonly sessionId: string }) => Promise<PluginStatusResponse>;
      readonly witnessAck: (input: Record<string, unknown>) => Promise<{ readonly recorded: boolean }>;
      readonly witnessAnswer: (input: Record<string, unknown>) => Promise<{ readonly accepted: boolean }>;
      /** The screen now shows `sessionId` (`M13`); absent on a host whose shim predates it. */
      readonly focus?: (input: { readonly sessionId: string }) => Promise<PluginFocusResponse>;
      /** A stop for the turn two presses were counted against (`R46`); absent before M4. */
      readonly interrupt?: (input: {
        readonly sessionId: string;
        readonly turnId: string;
      }) => Promise<PluginInterruptResponse>;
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
    /** The keymap's input mode (`base` while the composer takes keys normally). */
    readonly mode?: { readonly current: () => string };
    /** The bindings reachable now, with their descriptions; reactive in a Solid computation. */
    readonly active?: () => readonly { readonly description?: string }[];
  };
  readonly ui: {
    readonly toast?: {show(input:{title:string;message:string;variant:"warning"}):void};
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
      /** The screen's route; reactive in a Solid computation. */
      readonly current?: () => { readonly type: string };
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
  /** The interrupt key's word for the last press (R46), or undefined to clear it. */
  readonly onPressHint?: (message: string | undefined) => void;
  /**
   * The plugin's one clock, made where the plugin is set up, read for the interrupt key's
   * double-press window (R46). Absent, the plugin takes no interrupt key.
   */
  readonly now?: () => number;
  readonly sleep?: (delayMs: number) => Promise<void>;
  /** Focus and input-mode changes, for the interrupt key's count (R46); see `InterruptKeyHost`. */
  readonly watchInputTransitions?: (listener: () => void) => (() => void) | void;
  /** Whether the composer is focused in its normal state (R46); see `InterruptKeyHost`. */
  readonly composerEligible?: () => boolean;
}

export interface Stage1PluginHandle {
  readonly dispose: () => void;
  /** Waits for both the native first-page reads and their witness answers. */
  readonly firstLoadsSettled: (sessionId: string) => Promise<void>;
  /**
   * The screen now shows `sessionId` (`M13`, `R10`): tells the shim, once per change, which tells
   * the Gateway. When the shim answers that the tab was marked stale, its newest page is fetched
   * now (`R39`); the store's own sync for the tab joins that fetch.
   */
  readonly reportScreenSession: (sessionId: string) => Promise<PluginFocusResponse | undefined>;
  /** Our interrupt key (R46); absent when the shim takes no plugin stop. */
  readonly interruptKey: InterruptKeyLayer | undefined;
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
  const staleHandler = new StaleReloadHandler(context.data.session);

  // A30 fail-closed runtime capability checks.
  const canObserveOlderLoads =
    typeof msg.loading === "function" && typeof msg.more === "function";
  const canAttachFirstLoad = typeof msg.sync === "function";

  const trackedLoads = new Map<string, TrackedLoad>();
  let reportedScreenSession: string | undefined;
  const trackedKey = (sessionId: string, groupId: string): string => `${sessionId}:${groupId}`;
  const cleanups: (() => void)[] = [];
  const registerCleanup = (maybeDispose: (() => void) | void): void => {
    if (typeof maybeDispose === "function") cleanups.push(maybeDispose);
  };

  // The screen's session and its driving as the shim last told it, for the interrupt key (R46).
  let screenSession: string | undefined;
  let latestDriving: PluginSessionDriving | undefined;
  const sendInterrupt = rpc.interrupt;
  const pluginClock = callbacks.now;
  const interruptKey =
    sendInterrupt === undefined || pluginClock === undefined
      ? undefined
      : new InterruptKeyLayer(
          {
            keymap: context.keymap,
            sessionRunning: (sessionId) => context.data.session.status(sessionId) === "running",
            sendInterrupt: (input) => sendInterrupt(input),
            ...(callbacks.watchInputTransitions === undefined
              ? {}
              : { watchInputTransitions: callbacks.watchInputTransitions }),
            ...(callbacks.composerEligible === undefined ? {} : { composerEligible: callbacks.composerEligible }),
          },
          {
            screenSession: () => screenSession,
            driving: () => latestDriving,
            showPressHint: (message) => callbacks.onPressHint?.(message),
          },
          { now: pluginClock },
        );
  const takeStatus = (response: PluginStatusResponse): void => {
    latestDriving = response.driving ?? undefined;
    interruptKey?.observe();
    callbacks.onStatus(response);
  };

  void rpc
    .status({ sessionId: "" })
    .then(takeStatus)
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
      takeStatus(event.data);
    }),
  );

  registerCleanup(
    context.data.on("rpc.switchboard.stage1.stale", (event) => {
      if (!isPluginStaleEvent(event.data)) return;
      const payload = event.data;
      // Both eviction and stream reset retire the old first-page marker at the gate.
      if (staleReasonEvicts(payload.reason) || payload.reason === "screen-stream-reconnected") {
        for (const load of trackedLoads.values()) {
          if (load.sessionId === payload.sessionId) load.resolveWitnessDone?.();
        }
      }
      callbacks.onStaleAdded(payload.sessionId);
      void staleHandler.handleStaleEvent(payload).catch((): void => {});
    }),
  );

  registerCleanup(
    context.data.on("rpc.switchboard.stage1.witnessBegin", (event) => {
      if (!isPluginWitnessBeginEvent(event.data)) return;
      const begin = event.data;
      // Decided on receipt, before any await, so ordering against the plugin's own load holds.
      const parked = begin.kind === "first" && staleHandler.isEvictUnavailable(begin.sessionId);
      const loadToken = begin.kind === "first" && !parked ? callbacks.loadTokenFor?.(begin) : undefined;
      void (async (): Promise<void> => {
        const tracked: TrackedLoad = {
          sessionId: begin.sessionId,
          groupId: begin.groupId,
          kind: begin.kind,
          state: "attaching",
        };
        const key = trackedKey(begin.sessionId, begin.groupId);

        const sendAck = (accepted: boolean, reason?: string): void => {
          if (accepted) trackedLoads.set(key, tracked);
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
          if (parked) {
            tracked.state = "declined";
            sendAck(false, "a30-evict-unavailable");
            return;
          }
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
          const witness = Promise.withResolvers<void>();
          tracked.witnessDone = witness.promise;
          tracked.resolveWitnessDone = witness.resolve;
          tracked.settled = promise.then(
            () => {
              tracked.end = "resolved";
            },
            () => {
              tracked.end = "rejected";
              tracked.resolveWitnessDone?.();
            },
          );
          // A rejected or retired read may never receive a check.
          void Promise.all([tracked.settled, tracked.witnessDone]).then(() => {
            if (trackedLoads.get(key) === tracked) trackedLoads.delete(key);
          });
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
      const key = check.groupId ? trackedKey(check.sessionId, check.groupId) : undefined;
      const tracked = key ? trackedLoads.get(key) : undefined;
      const answer = async (matched: boolean, actualDigest: string, detail: string): Promise<void> => {
        await rpc.witnessAnswer({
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
          actualDigest,
          detail,
        }).catch((): void => {});
      };
      void (async (): Promise<void> => {
        try {
          if (callbacks.now && callbacks.sleep) {
            const deadline = callbacks.now() + 500;
            while (check.groupId && tracked?.state === "attached" && !tracked.end && callbacks.now() < deadline)
              await callbacks.sleep(2);
          } else {
            await (tracked?.settled ?? Promise.resolve());
          }

          if (!msg.more) {
            await answer(false, "", "a30-more-unavailable");
            return;
          }
          await context.data.session.pending.sync?.(check.sessionId)?.catch(() => undefined);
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
            await answer(false, "", capture.reason);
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

          await answer(
            matched,
            capture.digest,
            matched ? "ok" : `loadCompleted=${loadCompleted} dup=${capture.duplicateIds} progressOk=${progressOk}`,
          );
        } finally {
          tracked?.resolveWitnessDone?.();
          if (key && trackedLoads.get(key) === tracked) trackedLoads.delete(key);
        }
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
  registerCleanup(guardDeferredCommands(context));
  if (interruptKey !== undefined) registerCleanup(interruptKey.attach());

  return {
    interruptKey,
    dispose: (): void => {
      for (const load of trackedLoads.values()) load.resolveWitnessDone?.();
      trackedLoads.clear();
      for (const dispose of cleanups) {
        if (typeof dispose === "function") dispose();
      }
    },
    firstLoadsSettled: async (sessionId): Promise<void> => {
      await Promise.all(
        [...trackedLoads.values()]
          .filter((load) => load.sessionId === sessionId && load.kind === "first" && load.state === "attached")
          .flatMap((load) => [load.settled, load.witnessDone]),
      );
    },
    reportScreenSession: async (sessionId): Promise<PluginFocusResponse | undefined> => {
      // A switch of the screen's session restarts the interrupt count at once (R46).
      screenSession = sessionId;
      interruptKey?.observe();
      if (sessionId === reportedScreenSession || !rpc.focus) return undefined;
      reportedScreenSession = sessionId;
      const answer: unknown = await rpc.focus({ sessionId }).catch((): undefined => undefined);
      if (!isPluginFocusResponse(answer)) {
        // Not taken: the next report of this session tries again.
        if (reportedScreenSession === sessionId) reportedScreenSession = undefined;
        return undefined;
      }
      // A later switch may have left this session while its focus was answered: the reload then
      // waits for the screen's return, whose own focus answer asks for it.
      if (answer.staleReload && screenSession === sessionId && reportedScreenSession === sessionId) {
        await staleHandler.reloadSession(sessionId).catch((): void => {});
      }
      return answer;
    },
  };
}
