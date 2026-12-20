import type { CompositionTrace } from "#app/launch/launch-transport";
import type { OpenCodeStream } from "#app/opencode/open-code-stream";
import {
  SWITCHBOARD_PLUGIN_RPC_ID,
  type PluginApprovalState,
  type PluginFocusResponse,
  type PluginLinkState,
  type PluginSessionDriving,
  type PluginStatusResponse,
} from "#app/plugins/generated-plugin-contract";
import type { ScreenFocusAnswer } from "#app/session/session-attachment";
import { staleReasonEvicts, type StaleReason } from "#app/plugins/switchboard-stage1/stale-reasons";

/** The stale reason for a session that changed while another session was on the screen (`R39`). */
export const CHANGED_WHILE_AWAY = "changed-while-away";

/** Tells the Gateway the screen now shows `sessionId` under `switchNumber` (`R10`). */
export type ScreenFocusGateway = (
  sessionId: string,
  switchNumber: number,
  signal: AbortSignal,
) => Promise<ScreenFocusAnswer>;

export interface ShimStatusController {
  setLinkState(link: PluginLinkState): void;
  setApprovalState(approval: PluginApprovalState, sessionId?: string): void;
  markSessionStale(sessionId: string, reason: StaleReason, refreshNow?: boolean): void;
  clearSessionStale(sessionId: string): void;
  /**
   * The screen now shows `sessionId` (`M13`). A different session takes the next switch number,
   * the Gateway is told before any page of it is read, and the link's live follow moves to it.
   * `staleReload` is true when the session was marked stale: the plugin then reloads its newest
   * page; the stale mark stays until that reload is witnessed.
   */
  focusSession(sessionId: string, signal: AbortSignal): Promise<PluginFocusResponse>;
  /**
   * Whether a live change of `sessionId` may reach the screen's store. A change of a session
   * that is not on the screen is never published: the tab is marked stale instead (`R39`).
   */
  admitLiveChange(sessionId: string): boolean;
  /** The session on the screen; undefined before the screen's first switch. */
  screenSession(): string | undefined;
  /**
   * While a switch is still being told to the Gateway: a promise that settles once every switch
   * the shim took has been told. Undefined when none is in flight. Page reads wait for it, so a
   * newly focused tab's page is never read under the previous tab's focus.
   */
  switchesInFlight(): Promise<void> | undefined;
  getStatus(): PluginStatusResponse;
  getRefusedWriteCount(): number;
  /** The driving of `sessionId` may have changed: the plugin is told when it is the screen's. */
  drivingChanged(sessionId: string): void;
}

export interface ShimStatusOptions {
  readonly events: OpenCodeStream;
  readonly trace: CompositionTrace;
  readonly initialLinkState?: PluginLinkState;
  readonly initialSessionId?: string;
  readonly initialApprovalState?: PluginApprovalState;
  readonly refusedWriteCount: () => number;
  readonly onSessionStale?: (sessionId: string, reason: StaleReason) => void;
  readonly focusGateway?: ScreenFocusGateway;
  /** Moves the link's one live follow to the session now on the screen (Gap C). */
  readonly moveLiveFollow?: (sessionId: string) => Promise<void>;
  /**
   * Test-only negative control (`V9` case 3): `false` builds the wrong shim that does not mark
   * an off-screen session stale when it changes. Off-screen changes are never published either way.
   */
  readonly markStaleOnBackgroundChange?: boolean;
  /** The screen's driving of a session (M4); absent where the screen drives nothing. */
  readonly drivingFor?: (sessionId: string) => PluginSessionDriving | undefined;
}

export function createShimStatusController(options: ShimStatusOptions): ShimStatusController {
  const { events, trace } = options;
  let currentLink: PluginLinkState = options.initialLinkState ?? { kind: "connected" };
  const approvalsBySession = new Map<string, PluginApprovalState>();
  let defaultApproval: PluginApprovalState = options.initialApprovalState ?? { kind: "none" };
  const staleIds = new Set<string>();
  const markStaleOnBackgroundChange = options.markStaleOnBackgroundChange ?? true;
  let onScreen: string | undefined;
  const activeSession = () => onScreen ?? options.initialSessionId;
  let switchNumber = 0;
  let switchesInFlight: Promise<void> = Promise.resolve();
  let pendingSwitches = 0;

  // The driving shown is the screen's session's (R46): its running turn is the only one a
  // press may count against, so another session's turn never reaches the plugin.
  const statusPayload = (): PluginStatusResponse => {
    const focused = activeSession();
    const driving = onScreen === undefined ? undefined : options.drivingFor?.(onScreen);
    return {
      link: currentLink,
      approval: focused === undefined ? defaultApproval : (approvalsBySession.get(focused) ?? defaultApproval),
      staleSessionIds: [...staleIds],
      ...(driving === undefined ? {} : { driving }),
    };
  };
  const broadcastStatus = (): void => {
    events.emitRpcEvent(SWITCHBOARD_PLUGIN_RPC_ID, "statusChanged", statusPayload());
  };

  const tellGatewayAndMoveFollow = async (
    sessionId: string,
    number: number,
    signal: AbortSignal,
  ): Promise<void> => {
    if (options.focusGateway) {
      try {
        const answer = await options.focusGateway(sessionId, number, signal);
        trace({
          kind: "screen-focus",
          sessionId,
          switchNumber: number,
          accepted: answer.accepted,
          currentSwitchNumber: answer.currentSwitchNumber.toString(),
        });
      } catch (error) {
        trace({
          kind: "screen-focus-failed",
          sessionId,
          switchNumber: number,
          message: error instanceof Error ? error.message : String(error),
        });
      }
    }
    if (options.moveLiveFollow && onScreen === sessionId) {
      await options.moveLiveFollow(sessionId).catch((error: unknown): void => {
        trace({
          kind: "live-follow-move-failed",
          sessionId,
          message: error instanceof Error ? error.message : String(error),
        });
      });
    }
  };

  const controller: ShimStatusController = {
    setLinkState(link): void {
      currentLink = link;
      broadcastStatus();
    },
    setApprovalState(approval, sessionId): void {
      if (sessionId === undefined) {
        defaultApproval = approval;
      } else {
        approvalsBySession.set(sessionId, approval);
        const focused = activeSession();
        if (focused !== undefined && focused !== sessionId) return;
      }
      broadcastStatus();
    },
    markSessionStale(sessionId, reason, refreshNow = false): void {
      staleIds.add(sessionId);
      const effectiveRefreshNow = refreshNow || (staleReasonEvicts(reason) && onScreen === sessionId);
      options.onSessionStale?.(sessionId, reason);
      events.emitRpcEvent(SWITCHBOARD_PLUGIN_RPC_ID, "stale", { sessionId, reason, refreshNow: effectiveRefreshNow });
      broadcastStatus();
    },
    clearSessionStale(sessionId): void {
      if (staleIds.delete(sessionId)) broadcastStatus();
    },
    async focusSession(sessionId, signal): Promise<PluginFocusResponse> {
      if (sessionId === onScreen) {
        await switchesInFlight;
        return { switchNumber, staleReload: false };
      }
      // Taken synchronously, in the order the screen's switches arrive (R10).
      switchNumber += 1;
      const number = switchNumber;
      onScreen = sessionId;
      // The plugin's count restarts on the new session's driving (R46).
      if (options.drivingFor !== undefined || approvalsBySession.size > 0) broadcastStatus();
      pendingSwitches += 1;
      const switching = tellGatewayAndMoveFollow(sessionId, number, signal).finally((): void => {
        pendingSwitches -= 1;
      });
      const earlier = switchesInFlight;
      switchesInFlight = Promise.all([earlier, switching]).then((): void => {});
      await switching;
      // A later switch may already have left this session: its stale mark then waits for its return.
      const staleReload = onScreen === sessionId && staleIds.has(sessionId);
      trace({ kind: "screen-switch", sessionId, switchNumber: number, staleReload });
      return { switchNumber: number, staleReload };
    },
    admitLiveChange(sessionId): boolean {
      if (onScreen === undefined || onScreen === sessionId) return true;
      const mark = markStaleOnBackgroundChange && !staleIds.has(sessionId);
      trace({ kind: "live-change-off-screen", sessionId, markedStale: mark });
      if (mark) controller.markSessionStale(sessionId, CHANGED_WHILE_AWAY, false);
      return false;
    },
    screenSession: (): string | undefined => onScreen,
    switchesInFlight: (): Promise<void> | undefined =>
      pendingSwitches > 0 ? switchesInFlight : undefined,
    getStatus: statusPayload,
    getRefusedWriteCount: options.refusedWriteCount,
    drivingChanged(sessionId): void {
      if (sessionId === onScreen) broadcastStatus();
    },
  };
  return controller;
}
