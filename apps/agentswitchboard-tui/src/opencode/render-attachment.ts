import { Effect } from "../../../../vendors/opencode/packages/tui/node_modules/effect/dist/index.js";
import { layer as nodeFileSystem } from "../../../../vendors/opencode/packages/cli/node_modules/@effect/platform-node/dist/NodeFileSystem.js";
import type { TuiInput } from "#opencode-tui";
import {
  installLaunchTransport,
  syntheticOrigin,
  type CompositionTrace,
  type InProcessFetch,
} from "#app/launch/launch-transport";
import {
  createOpenCodeShimWithController,
  type PluginEntryDescriptor,
} from "#app/opencode/open-code-shim";
import { PromptEchoRows } from "#app/driving/prompt-echo-rows";
import { createScreenDriving } from "#app/driving/session-driving-controller";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import {
  SessionPublicationGate,
  type GatewayPageReader,
} from "#app/opencode/publication-gate";
import {
  LIVE_FOLLOW_MOVED,
  LiveFollowHandoffs,
  monitorExtraSession,
  sleepAbortable,
  type ExtraSessionState,
} from "#app/opencode/render-monitors";
import {
  SWITCHBOARD_PLUGIN_RPC_ID,
  type PluginApprovalState,
  type PluginLinkState,
} from "#app/plugins/generated-plugin-contract";
import { materializeStage1Plugin } from "#app/plugins/plugin-materializer";
import { SessionProjection } from "#app/session/session-projection";
import type {
  AttachedSession,
  SessionAttachmentPort,
} from "#app/session/session-attachment";
import type { LaunchProfile } from "#app/launch/launch-profile";

interface RenderOptions {
  readonly sessionId: string;
  readonly extraSessions?: readonly string[];
  readonly createPort: (platformFetch: typeof fetch) => SessionAttachmentPort;
  readonly profile: LaunchProfile;
  readonly trace: CompositionTrace;
  readonly extraPlugins?: readonly PluginEntryDescriptor[];
  readonly initialApprovalState?: PluginApprovalState;
}

type LaunchConfigInfo = Awaited<ReturnType<TuiInput["config"]["get"]>>;

function createLaunchConfig(): TuiInput["config"] {
  let current: LaunchConfigInfo = {
    plugins: [],
    experimental: { "client-mcp": false },
    attention: { sound: false, notifications: false },
    prompt: { editor: false },
  };
  return {
    get: async (): Promise<LaunchConfigInfo> => structuredClone(current),
    update: async (mutate): Promise<LaunchConfigInfo> => {
      const next = structuredClone(current);
      mutate(next);
      // Keep attach-only invariants locked while permitting in-memory display toggles (verbosity, grouping, diffwrap).
      current = {
        ...next,
        plugins: [],
        experimental: { "client-mcp": false },
        attention: { sound: false, notifications: false },
        prompt: { editor: false },
      };
      return structuredClone(current);
    },
  };
}

export async function renderAttachment(options: RenderOptions): Promise<void> {
  // Keep the guards installed across all renderer scopes and before any vendored imports.
  let route: InProcessFetch = (): Response =>
    Response.json(
      { _tag: "ServiceUnavailable", message: "Session attachment is pending" },
      { status: 503 },
    );
  const transport = installLaunchTransport((request) => route(request), options.trace);

  try {
    const port = options.createPort(transport.platformFetch);
    const pluginDirectory = materializeStage1Plugin(options.profile.temporary);
    options.trace({ kind: "plugin-materialized", path: pluginDirectory });

    const { run } = await import("#opencode-tui");
    const { Global } = await import("#opencode-global");
    const tuiInput: TuiInput = {
      app: { name: "AgentSwitchboard TUI", version: "0.1.0", channel: "composition" },
      server: { endpoint: { url: syntheticOrigin }, local: false },
      args: { sessionID: options.sessionId },
      config: createLaunchConfig(),
      packages: {
        prepare: async (): Promise<never> => {
          throw new Error("External package installs are disabled in attach-only mode");
        },
      },
      log: (level, message, tags): void => {
        if (level === "error" || level === "warn") {
          options.trace({ kind: "tui-error", message, tags: JSON.stringify(tags) });
        }
        if (message === "event stream connected") options.trace({ kind: "tui-sse-connected" });
        if (message === "event stream disconnected") options.trace({ kind: "tui-sse-disconnected" });
      },
    };

    const admission = await port.open(options.sessionId);
    if (admission.kind === "denied")
      throw new Error("The selected fixture session is unavailable");
    let activeAttachment = admission.attachment;
    let activeReader = activeAttachment.observations.getReader();
    let activePageReader = activeAttachment.pageReader;
    const renderer = new AbortController();

    try {
      const initial = await activeReader.read();
      if (!initial.done && initial.value.kind === "gap") {
        throw new Error(
          `Gateway lost continuity before the initial snapshot (${initial.value.reason})`,
        );
      }
      if (initial.done || initial.value.kind !== "snapshot") {
        throw new Error("The session attachment ended before its snapshot");
      }

      const snapshot = initial.value.snapshot;
      if (snapshot.session.id !== options.sessionId)
        throw new Error("Attachment returned a different session");
      options.trace({
        kind: "snapshot",
        epoch: snapshot.cursor.epoch.toString(),
        sequence: snapshot.cursor.sequence.toString(),
        entries: snapshot.entries.length,
      });

      // The one clock every session gate reads (search-open expiry); created here, passed down.
      const now = (): number => Date.now();
      let projection = new SessionProjection(snapshot);
      let gateRef: SessionPublicationGate | undefined;
      let pluginWitnessActive = false;
      let awaitingCatchUpConfirm = false;
      const additionalSessions: AttachedSession[] = [];
      const additionalGates = new Map<string, SessionPublicationGate>();
      const extraAttachments: ExtraSessionState[] = [];

      const echoRows = new PromptEchoRows();
      const events = new OpenCodeStream(
        options.trace,
        { directory: snapshot.session.workspace.directory },
        [],
        {
          onReconnect: (): void => {
            gateRef?.onScreenStreamReconnect();
            for (const extraGate of additionalGates.values()) {
              extraGate.onScreenStreamReconnect();
            }
          },
          echoRows,
        },
      );
      const driving = createScreenDriving({
        port: port.driving,
        now,
        echoRows,
        showNotice: (notice, created): void => events.showNotice(notice, created),
        trace: options.trace,
        lifetime: renderer.signal,
      });

      const createGateForSession = (
        sessionInfo: AttachedSession,
        epoch: bigint,
        readerForPages: GatewayPageReader,
      ): SessionPublicationGate => {
        const sessionGate = new SessionPublicationGate({
          sessionId: sessionInfo.id,
          sessionTitle: sessionInfo.title,
          binding: {
            machineId: "local-gateway",
            consumerId: `tui-${process.pid}`,
            linkId: "local-unix-socket",
            attachmentId: `${sessionInfo.id}-${epoch.toString()}`,
            historyId: `epoch-${epoch.toString()}`,
          },
          pageReader: readerForPages,
          now,
          onSearchOpenEvent: (event): void => {
            options.trace({
              kind: "search-open",
              sessionId: event.sessionId,
              outcome: event.kind,
              loadToken: event.loadToken,
            });
            events.emitRpcEvent(SWITCHBOARD_PLUGIN_RPC_ID, "searchOpen", event);
          },
          channel: {
            enabled: (): boolean => pluginWitnessActive,
            emitBegin: (begin): void => {
              options.trace({
                kind: "witness-begin",
                sessionId: begin.sessionId,
                groupId: begin.groupId,
                loadKind: begin.kind,
                generation: begin.generation,
              });
              events.emitRpcEvent(SWITCHBOARD_PLUGIN_RPC_ID, "witnessBegin", begin);
            },
            emitCheck: (check): void => {
              options.trace({
                kind: "witness-check",
                sessionId: check.sessionId,
                groupId: check.groupId ?? "",
                markerNonce: check.markerNonce,
                rangeStart: check.rangeStart,
                rangeEnd: check.rangeEnd,
                expectDigest: check.expectDigest,
                generation: check.generation,
              });
              events.emitRpcEvent(SWITCHBOARD_PLUGIN_RPC_ID, "witnessCheck", check);
            },
            emitStale: (sessionId, reason, refreshNow): void => {
              options.trace({ kind: "witness-stale", sessionId, reason, refreshNow });
              events.emitRpcEvent(SWITCHBOARD_PLUGIN_RPC_ID, "stale", {
                sessionId,
                reason,
                refreshNow,
              });
            },
            publishLiveEvent: (sessionId, event): void => {
              events.publish(sessionId, event, {
                planTextUpdate: (messageId, fullText, isLastTextPart) =>
                  sessionGate.planTextUpdate(messageId, fullText, isLastTextPart),
                isMessageLoaded: (messageId) => sessionGate.hasLoadedMessage(messageId),
              });
            },
          },
        });
        return sessionGate;
      };

      const pageReader: GatewayPageReader = {
        readPage(query, signal) {
          if (!activePageReader) {
            return Promise.reject(new Error("Gateway page reader is unavailable"));
          }
          return activePageReader.readPage(query, signal);
        },
      };

      const gate = createGateForSession(snapshot.session, snapshot.cursor.epoch, pageReader);
      gateRef = gate;

      for (const extraSessionId of options.extraSessions ?? []) {
        if (extraSessionId === snapshot.session.id || additionalGates.has(extraSessionId)) continue;
        const extraAdmission = await port.open(extraSessionId);
        if (extraAdmission.kind === "denied") {
          throw new Error(`Extra session ${extraSessionId} is unavailable`);
        }
        const extraAttachment = extraAdmission.attachment;
        const extraReader = extraAttachment.observations.getReader();
        const extraInitial = await extraReader.read();
        if (extraInitial.done || extraInitial.value.kind !== "snapshot") {
          extraAttachment.close();
          await extraReader.cancel().catch((): void => {});
          throw new Error(`Extra session ${extraSessionId} ended before its initial snapshot`);
        }
        const extraSnap = extraInitial.value.snapshot;
        let currentExtraPageReader = extraAttachment.pageReader;
        const extraPageReader: GatewayPageReader = {
          readPage(query, signal) {
            if (!currentExtraPageReader) {
              return Promise.reject(new Error("Extra gateway page reader is unavailable"));
            }
            return currentExtraPageReader.readPage(query, signal);
          },
        };
        const extraGate = createGateForSession(
          extraSnap.session,
          extraSnap.cursor.epoch,
          extraPageReader,
        );
        additionalSessions.push(extraSnap.session);
        additionalGates.set(extraSnap.session.id, extraGate);
        extraAttachments.push({
          sessionId: extraSnap.session.id,
          attachment: extraAttachment,
          reader: extraReader,
          get pageReader() {
            return currentExtraPageReader;
          },
          set pageReader(next) {
            currentExtraPageReader = next;
          },
          projection: new SessionProjection(extraSnap),
          gate: extraGate,
        });
      }

      const handoffs = new LiveFollowHandoffs();
      const shim = createOpenCodeShimWithController({
        attached: snapshot.session,
        additionalSessions,
        focusGateway: port.focus,
        moveLiveFollow: async (sessionId): Promise<void> => handoffs.returned(sessionId),
        temporaryDirectory: options.profile.temporary,
        publicationGate: gate,
        additionalGates,
        events,
        trace: options.trace,
        pluginDirectory,
        extraPlugins: options.extraPlugins,
        driving,
        now,
        searchReader: () => activeAttachment.searchReader,
        initialLinkState: { kind: "connected" },
        initialApprovalState: options.initialApprovalState ?? { kind: "none" },
        onPluginRpcCall: (method): void => {
          pluginWitnessActive = true;
          options.trace({ kind: "plugin-rpc", method });
        },
        onWitnessConfirmed: (confirmedSessionId): void => {
          if (
            confirmedSessionId === snapshot.session.id &&
            awaitingCatchUpConfirm &&
            !renderer.signal.aborted
          ) {
            awaitingCatchUpConfirm = false;
            setLink({ kind: "connected" });
          }
        },
      });
      route = shim.fetch;

      const setLink = (link: PluginLinkState): void => {
        if (link.kind !== "catchingUp") awaitingCatchUpConfirm = false;
        shim.status.setLinkState(link);
        options.trace({ kind: "link-state", state: link.kind });
      };
      options.trace({ kind: "link-state", state: "connected" });

      const onResetScreenStream = (): void => {
        options.trace({ kind: "sse-stream-reset-requested", signal: "SIGUSR2" });
        events.forceDisconnectClientStreams();
      };
      process.on("SIGUSR2", onResetScreenStream);

      const attemptGatewayReconnect = async (initialReason: string): Promise<boolean> => {
        activeAttachment.close();
        await activeReader.cancel().catch((): void => {});
        const asOfMs = Date.now();
        setLink({ kind: "reconnecting", asOfMs });
        let lastReason = initialReason;
        const delays = [120, 150, 150];
        for (const delayMs of delays) {
          if (!(await sleepAbortable(delayMs, renderer.signal))) return false;
          try {
            const nextAdmission = await port.open(options.sessionId);
            if (renderer.signal.aborted) {
              if (nextAdmission.kind === "attached") nextAdmission.attachment.close();
              return false;
            }
            if (nextAdmission.kind === "denied") {
              lastReason = "The selected session is unavailable";
              continue;
            }
            setLink({ kind: "catchingUp", asOfMs });
            const nextReader = nextAdmission.attachment.observations.getReader();
            const nextInitial = await nextReader.read();
            if (
              renderer.signal.aborted ||
              nextInitial.done ||
              nextInitial.value.kind !== "snapshot" ||
              nextInitial.value.snapshot.session.id !== options.sessionId
            ) {
              nextAdmission.attachment.close();
              await nextReader.cancel().catch((): void => {});
              if (renderer.signal.aborted) return false;
              lastReason = "Gateway did not return a catch-up snapshot";
              continue;
            }
            activeAttachment = nextAdmission.attachment;
            activeReader = nextReader;
            activePageReader = nextAdmission.attachment.pageReader;
            projection = new SessionProjection(nextInitial.value.snapshot);
            gate.markTextUnsafeForDelta();
            // R46: a stop waits for the running turn to be named again; R43: ask, never resend.
            driving.forgetRunningTurn(snapshot.session.id);
            void driving.recheckUnknownCommands();
            if (pluginWitnessActive) {
              awaitingCatchUpConfirm = true;
              shim.status.markSessionStale(snapshot.session.id, "gateway-catching-up", true);
            } else {
              setLink({ kind: "connected" });
            }
            return true;
          } catch (error) {
            if (renderer.signal.aborted) return false;
            lastReason = error instanceof Error ? error.message : String(error);
          }
        }
        if (!renderer.signal.aborted) {
          setLink({ kind: "lost", reason: lastReason, asOfMs });
          events.reportUnavailable(lastReason);
        }
        return false;
      };

      /**
       * Opens the session's observation again, at once, when the screen is back on it after a
       * handoff. The old attachment stays open: its observation ended and it carries only page
       * reads, such as the tab's reload, which finish rather than being cut (R39).
       */
      const reopenAfterHandoff = async (): Promise<boolean> => {
        await activeReader.cancel().catch((): void => {});
        const reopened = await port.open(options.sessionId).catch(() => undefined);
        if (reopened?.kind !== "attached" || renderer.signal.aborted) {
          if (reopened?.kind === "attached") reopened.attachment.close();
          return false;
        }
        const nextReader = reopened.attachment.observations.getReader();
        const nextInitial = await nextReader.read();
        if (nextInitial.done || nextInitial.value.kind !== "snapshot") {
          reopened.attachment.close();
          await nextReader.cancel().catch((): void => {});
          return false;
        }
        activeAttachment = reopened.attachment;
        activeReader = nextReader;
        activePageReader = reopened.attachment.pageReader;
        projection = new SessionProjection(nextInitial.value.snapshot);
        gate.markTextUnsafeForDelta();
        driving.forgetRunningTurn(snapshot.session.id);
        void driving.recheckUnknownCommands();
        shim.status.markSessionStale(snapshot.session.id, "gateway-catching-up", true);
        return true;
      };

      const monitorEvents = async (): Promise<void> => {
        while (!renderer.signal.aborted) {
          let reconnectReason: string | undefined;
          try {
            while (!renderer.signal.aborted) {
              const next = await activeReader.read();
              if (renderer.signal.aborted) return;
              if (next.done) {
                reconnectReason = "Gateway observation stream closed";
                break;
              }
              if (next.value.kind === "gap") {
                options.trace({ kind: "attachment-gap", reason: next.value.reason });
                if (next.value.reason === "eventTooLarge") {
                  setLink({
                    kind: "lost",
                    reason: "Oversized gateway event",
                    asOfMs: Date.now(),
                  });
                  events.reportUnavailable("The Gateway stopped after an oversized event");
                  return;
                }
                reconnectReason = `Gateway gap (${next.value.reason})`;
                break;
              }
              if (next.value.kind === "ended" && next.value.reason === "closed") {
                // Gap C: the link's one live follow moved to the session now on the screen.
                // Not a lost link: the tab reloads on return, and its follow opens again then.
                options.trace({ kind: "live-follow-handed-off", sessionId: snapshot.session.id });
                shim.status.markSessionStale(snapshot.session.id, LIVE_FOLLOW_MOVED, false);
                if (!(await handoffs.untilReturned(snapshot.session.id, renderer.signal))) return;
                if (await reopenAfterHandoff()) continue;
                reconnectReason = "Gateway did not reopen the session after a switch";
                break;
              }
              if (next.value.kind !== "event") {
                options.trace({ kind: "attachment-ended", reason: next.value.kind });
                // R26/R27: Link loss keeps the screen's SSE stream alive and updates the link status plugin!
                setLink({
                  kind: "lost",
                  reason: "Gateway observation ended",
                  asOfMs: Date.now(),
                });
                events.reportUnavailable("Live updates ended");
                return;
              }
              const applied = projection.apply(next.value.event);
              if (applied.kind === "accepted" && applied.event.kind === "turn") {
                const turn = applied.event;
                driving.noteTurn(snapshot.session.id, turn.status, turn.turnId);
              }
              if (applied.kind === "invalidated") {
                setLink({
                  kind: "lost",
                  reason: "Session cursor lost continuity",
                  asOfMs: Date.now(),
                });
                events.reportUnavailable("Session cursor lost continuity");
                return;
              }
              // A change while another session is on the screen marks this tab stale (R39).
              if (applied.kind === "accepted" && shim.status.admitLiveChange(snapshot.session.id)) {
                const needsWholeMessageReplace =
                  applied.event.kind === "entry" &&
                  applied.event.entry.kind === "assistant" &&
                  applied.event.entry.isLastTextPart === false &&
                  gate.hasLoadedMessage(applied.event.entry.id);
                const replaceWait =
                  needsWholeMessageReplace && applied.event.kind === "entry"
                    ? gate.waitForMessageReplacement(applied.event.entry.id)
                    : undefined;
                gate.onLiveEvent(applied.event);
                if (replaceWait !== undefined) {
                  await replaceWait;
                  await Bun.sleep(20);
                }
                if (
                  pluginWitnessActive &&
                  !awaitingCatchUpConfirm &&
                  !gate.hasActiveUnwitnessedBody() &&
                  !gate.isPositionFrozen() &&
                  applied.event.cursor.sequence > gate.getConfirmedPosition()
                ) {
                  void gate.issueBatchMarker({
                    rangeStart: gate.getConfirmedPosition(),
                    rangeEnd: applied.event.cursor.sequence,
                    expectedSnapshot: gate.currentExpectedSnapshot(),
                  });
                }
              }
            }
          } catch (error) {
            if (renderer.signal.aborted) return;
            const message = error instanceof Error ? error.message : String(error);
            options.trace({ kind: "attachment-error", message });
            reconnectReason = message;
          }
          if (reconnectReason === undefined) return;
          if (!(await attemptGatewayReconnect(reconnectReason))) return;
        }
      };

      const monitoring = monitorEvents();
      const extraMonitoring = extraAttachments.map((extra) =>
        monitorExtraSession({
          extra,
          port,
          status: shim.status,
          trace: options.trace,
          signal: renderer.signal,
          isPluginWitnessActive: () => pluginWitnessActive,
          handoffs,
          driving,
        }),
      );
      try {
        await Effect.runPromise(
          run(tuiInput).pipe(
            Effect.provide(
              Global.layerWith({
                home: options.profile.home,
                tmp: options.profile.temporary,
              }),
            ),
            Effect.provide(nodeFileSystem),
          ),
          { signal: renderer.signal },
        );
      } catch (error) {
        if (!renderer.signal.aborted) throw error;
      } finally {
        renderer.abort();
        process.off("SIGUSR2", onResetScreenStream);
        activeAttachment.close();
        await activeReader.cancel().catch((): void => {});
        for (const extra of extraAttachments) {
          extra.attachment.close();
          await extra.reader.cancel().catch((): void => {});
        }
        await Promise.all([monitoring, ...extraMonitoring]);
      }
    } finally {
      activeAttachment.close();
      options.trace({ kind: "attachment-closed" });
    }
  } finally {
    transport.close();
  }
}
