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
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import {
  SessionPublicationGate,
  type GatewayPageReader,
} from "#app/opencode/publication-gate";
import {
  SWITCHBOARD_PLUGIN_RPC_ID,
  type PluginApprovalState,
} from "#app/plugins/generated-plugin-contract";
import { materializeStage1Plugin } from "#app/plugins/plugin-materializer";
import { SessionProjection } from "#app/session/session-projection";
import type { SessionAttachmentPort } from "#app/session/session-attachment";
import type { LaunchProfile } from "#app/launch/launch-profile";

interface RenderOptions {
  readonly sessionId: string;
  readonly createPort: (platformFetch: typeof fetch) => SessionAttachmentPort;
  readonly profile: LaunchProfile;
  readonly trace: CompositionTrace;
  readonly extraPlugins?: readonly PluginEntryDescriptor[];
  readonly initialApprovalState?: PluginApprovalState;
  readonly corruptNextLiveBatchDigestOnce?: boolean;
}

const launchConfig: TuiInput["config"] = {
  get: async (): Promise<Awaited<ReturnType<TuiInput["config"]["get"]>>> => ({
    plugins: [],
    experimental: { "client-mcp": false },
    attention: { sound: false, notifications: false },
    prompt: { editor: false },
  }),
  update: async (): Promise<never> => {
    throw new Error("TUI configuration is managed by the app");
  },
};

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
      config: launchConfig,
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
      },
    };

    let shouldReopen = true;
    while (shouldReopen) {
      const admission = await port.open(options.sessionId);
      if (admission.kind === "denied")
        throw new Error("The selected fixture session is unavailable");
      const attachment = admission.attachment;
      const reader = attachment.observations.getReader();
      const renderer = new AbortController();
      try {
        const initial = await reader.read();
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

        const projection = new SessionProjection(snapshot);
        let gateRef: SessionPublicationGate | undefined;
        let pluginWitnessActive = false;

        const events = new OpenCodeStream(
          options.trace,
          { directory: snapshot.session.workspace.directory },
          [],
          {
            onReconnect: (): void => {
              gateRef?.onScreenStreamReconnect();
            },
          },
        );

        const pageReader: GatewayPageReader = attachment.pageReader ?? {
          async readPage(): Promise<never> {
            throw new Error("Gateway page reader is unavailable");
          },
        };

        const gate = new SessionPublicationGate({
          sessionId: snapshot.session.id,
          sessionTitle: snapshot.session.title,
          binding: {
            machineId: "local-gateway",
            consumerId: `tui-${process.pid}`,
            linkId: "local-unix-socket",
            attachmentId: `${snapshot.session.id}-${snapshot.cursor.epoch.toString()}`,
            historyId: `epoch-${snapshot.cursor.epoch.toString()}`,
          },
          pageReader,
          corruptNextLiveBatchDigestOnce: options.corruptNextLiveBatchDigestOnce,
          channel: {
            enabled: (): boolean => pluginWitnessActive,
            emitBegin: (begin): void => {
              options.trace({
                kind: "witness-begin",
                groupId: begin.groupId,
                loadKind: begin.kind,
                generation: begin.generation,
              });
              events.emitRpcEvent(SWITCHBOARD_PLUGIN_RPC_ID, "witnessBegin", begin);
            },
            emitCheck: (check): void => {
              options.trace({
                kind: "witness-check",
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
                  gate.planTextUpdate(messageId, fullText, isLastTextPart),
                isMessageLoaded: (messageId) => gate.hasLoadedMessage(messageId),
              });
            },
          },
        });
        gateRef = gate;

        const shim = createOpenCodeShimWithController({
          attached: snapshot.session,
          temporaryDirectory: options.profile.temporary,
          publicationGate: gate,
          events,
          trace: options.trace,
          pluginDirectory,
          extraPlugins: options.extraPlugins,
          initialLinkState: { kind: "connected" },
          initialApprovalState: options.initialApprovalState ?? { kind: "none" },
          onPluginRpcCall: (method): void => {
            pluginWitnessActive = true;
            options.trace({ kind: "plugin-rpc", method });
          },
        });
        route = shim.fetch;

        const monitorEvents = async (): Promise<void> => {
          try {
            while (true) {
              const next = await reader.read();
              if (next.done) return;
              if (next.value.kind === "gap") {
                options.trace({ kind: "attachment-gap", reason: next.value.reason });
                if (next.value.reason === "eventTooLarge") {
                  events.reportUnavailable("The Gateway stopped after an oversized event");
                } else {
                  // Link status updated without dropping screen SSE stream for transient recovery (R26/R27).
                  shim.status.setLinkState({ kind: "reconnecting", asOfMs: Date.now() });
                  renderer.abort();
                }
                return;
              }
              if (next.value.kind !== "event") {
                options.trace({ kind: "attachment-ended", reason: next.value.kind });
                // R26/R27: Link loss keeps the screen's SSE stream alive and updates the link status plugin!
                shim.status.setLinkState({
                  kind: "lost",
                  reason: "Gateway observation ended",
                  asOfMs: Date.now(),
                });
                events.reportUnavailable("Live updates ended");
                return;
              }
              const applied = projection.apply(next.value.event);
              if (applied.kind === "invalidated") {
                shim.status.setLinkState({
                  kind: "lost",
                  reason: "Session cursor lost continuity",
                  asOfMs: Date.now(),
                });
                events.reportUnavailable("Session cursor lost continuity");
                return;
              }
              if (applied.kind === "accepted") {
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
            const message = error instanceof Error ? error.message : String(error);
            options.trace({ kind: "attachment-error", message });
            // R26/R27: Keep screen's SSE stream alive while reporting link lost!
            shim.status.setLinkState({
              kind: "lost",
              reason: message,
              asOfMs: Date.now(),
            });
            events.reportUnavailable(message);
          }
        };
        const monitoring = monitorEvents();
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
          shouldReopen = renderer.signal.aborted;
          attachment.close();
          await reader.cancel().catch((): void => {});
          await monitoring;
        }
      } finally {
        attachment.close();
        options.trace({ kind: "attachment-closed" });
      }
    }
  } finally {
    transport.close();
  }
}
