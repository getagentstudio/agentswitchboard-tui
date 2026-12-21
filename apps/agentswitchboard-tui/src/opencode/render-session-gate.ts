import type { TuiClockScheduler } from "#app/launch/tui-runtime-ports";
import { legacySystemClockScheduler } from "#app/launch/legacy-runtime-defaults";
import type { CompositionTrace } from "#app/launch/launch-transport";
import type { AttachedSession } from "#app/session/session-attachment";
import type { OpenCodeStream } from "#app/opencode/open-code-stream";
import type { SessionGateFactory } from "#app/opencode/extra-session-opening";
import { SessionPublicationGate, type GatewayPageReader } from "#app/opencode/publication-gate";
import { SWITCHBOARD_PLUGIN_RPC_ID } from "#app/plugins/generated-plugin-contract";

export function renderSessionGate(input: {
  readonly scheduler?: Pick<TuiClockScheduler, "setTimeout" | "sleep">;
  readonly consumerId?: string;
  readonly events: OpenCodeStream;
  readonly trace: CompositionTrace;
  readonly now: () => number;
  readonly witness: () => boolean;
}): SessionGateFactory {
  const { events, trace, now, witness } = input;
  const scheduler = input.scheduler ?? legacySystemClockScheduler();
  const createGateForSession = (
    sessionInfo: AttachedSession,
    epoch: bigint,
    readerForPages: GatewayPageReader,
  ): SessionPublicationGate => {
    const sessionGate = new SessionPublicationGate({
      scheduler,
      sessionId: sessionInfo.id,
      sessionTitle: sessionInfo.title,
      binding: {
        machineId: "local-gateway",
        consumerId: input.consumerId ?? "tui",
        linkId: "local-unix-socket",
        attachmentId: `${sessionInfo.id}-${epoch.toString()}`,
        historyId: `epoch-${epoch.toString()}`,
      },
      pageReader: readerForPages,
      now,
      onSearchOpenEvent: (event): void => {
        trace({
          kind: "search-open",
          sessionId: event.sessionId,
          outcome: event.kind,
          loadToken: event.loadToken,
        });
        events.emitRpcEvent(SWITCHBOARD_PLUGIN_RPC_ID, "searchOpen", event);
      },
      channel: {
        enabled: witness,
        emitBegin: (begin): void => {
          trace({
            kind: "witness-begin",
            sessionId: begin.sessionId,
            groupId: begin.groupId,
            loadKind: begin.kind,
            generation: begin.generation,
          });
          events.emitRpcEvent(SWITCHBOARD_PLUGIN_RPC_ID, "witnessBegin", begin);
        },
        emitCheck: (check): void => {
          trace({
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
          trace({ kind: "witness-stale", sessionId, reason, refreshNow });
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
  return createGateForSession;
}
