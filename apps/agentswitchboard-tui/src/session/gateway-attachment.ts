import type { TuiClockScheduler } from "#app/launch/tui-runtime-ports";
import { legacySystemClockScheduler } from "#app/launch/legacy-runtime-defaults";
import type { SessionAliasMap } from "#app/opencode/shim-session-aliases";
import { sanitizeTerminalText } from "#app/session/terminal-text-sanitizer";
import { Effect } from "#gateway/effect-runtime";
import { decodeDecimalCursor } from "#gateway/contract/exact-u64";
import type { RouterItem } from "#gateway/contract/generated-contract";
import type { GatewayClient } from "#gateway/transport/gateway-client";
import type { GatewayRecord, GatewayTarget } from "#gateway/transport/gateway-frames";
import type { GatewayPageReader } from "#app/opencode/publication-gate";
import type { GatewaySearchReader } from "#app/opencode/shim-search-routes";
import { stableMessageId, userRowId } from "#app/session/item-mapping";
import {
  type AttachmentAdmission,
  type AttachmentObservation,
  type SessionAttachmentPort,
  type TranscriptChange,
  type TranscriptEntry,
} from "#app/session/session-attachment";
import { extractSessionInfoTitle, isHiddenSessionMetadataItem } from "#app/session/session-metadata-filter";
import { fixtureSession, fixtureSessionId } from "#app/session/fixture-display";

/** The machine whose sessions this attachment serves (`M11`): every target names it. */
export type GatewayEndpoint = GatewayTarget["endpoint"];

export function createGatewayAttachment(
  client: GatewayClient,
  endpoint: GatewayEndpoint | ((sessionId: string) => GatewayEndpoint),
  options: { readonly timeoutClock?: Pick<TuiClockScheduler, "createTimeoutSignal">; readonly openTimeoutMs?: number } = {},
): SessionAttachmentPort {
  const timeoutClock = options.timeoutClock ?? legacySystemClockScheduler();
  let aliases: SessionAliasMap | undefined;
  const targetFor = (sessionId: string): GatewayTarget =>
    aliases?.targetFor(sessionId) ?? {
      sessionId,
      endpoint: typeof endpoint === "function" ? endpoint(sessionId) : endpoint,
    };
  function workspaceExtension(): SessionAttachmentPort["workspaceExt"] {
    const { createSession, sessionCapabilities, findSessionFiles } = client;
    if (!createSession || !sessionCapabilities || !findSessionFiles) return undefined;
    return {
      endpointId: (id) => targetFor(id).endpoint.endpointId,
      useAliases(map): void {
        aliases = map;
      },
      createSession: (args, signal) => Effect.runPromise(createSession(args, signal)),
      capabilities: (id, signal) => Effect.runPromise(sessionCapabilities(targetFor(id), signal)),
      fsFind: (id, query, signal) => Effect.runPromise(findSessionFiles({ ...query, target: targetFor(id) }, signal)),
    };
  }
  return {
    workspaceExt: workspaceExtension(),
    focus: (sessionId, switchNumber, signal) =>
      Effect.runPromise(client.focusSession(targetFor(sessionId), switchNumber, signal)),
    approvals: {
      list: (sessionId, signal) => Effect.runPromise(client.listWaitingApprovals(targetFor(sessionId), signal)),
      decide: (sessionId, decision, signal) =>
        Effect.runPromise(client.decideApproval(targetFor(sessionId), decision, signal)),
    },
    driving: {
      submit: (sessionId, request, signal) =>
        Effect.runPromise(client.submitCommand(targetFor(sessionId), request, signal)),
      interrupt: (sessionId, request, signal) =>
        Effect.runPromise(client.interruptCommand(targetFor(sessionId), request, signal)),
      status: (sessionId, commandId, signal) =>
        Effect.runPromise(client.commandStatus(targetFor(sessionId), commandId, signal)),
    },
    async open(sessionId): Promise<AttachmentAdmission> {
      const target: GatewayTarget = targetFor(sessionId);
      // The attachment's lifetime ends only at `close()` (or a failed open): its page reads and
      // searches run under it. The observation has its own end, so a follow that ends (a
      // switch handing the link's one live follow to another tab, Gap C) leaves the tab
      // readable: its stale reload and background fetches still go through (R39, V9 case 6).
      const lifetime = new AbortController();
      const observation = new AbortController();
      const endObservation = (): void => observation.abort();
      lifetime.signal.addEventListener("abort", endObservation, { once: true });
      const openTimeout = timeoutClock.createTimeoutSignal(options.openTimeoutMs ?? 5_000);
      const openDeadline = openTimeout.signal;
      const cancelOpening = (): void => {
        openDeadline.removeEventListener("abort", opening);
        openTimeout.cancel();
      };
      const opening = (): void => lifetime.abort(openDeadline.reason);
      openDeadline.addEventListener("abort", opening, { once: true });
      try {
        const inspect = await Effect.runPromise(client.inspect(target, lifetime.signal));
        if (
          typeof endpoint === "function" &&
          (inspect.target.sessionId !== target.sessionId ||
            inspect.target.endpoint.serviceId !== target.endpoint.serviceId ||
            inspect.target.endpoint.endpointId !== target.endpoint.endpointId)
        ) {
          throw new Error("Gateway returned a different session");
        }
        if (inspect.history !== "available") {
          cancelOpening();
          lifetime.abort();
          return { kind: "denied" };
        }
        const frames = await Effect.runPromise(client.observe(target, observation.signal));
        let entries = new Map<string, TranscriptEntry>();
        let routerGroups = new Map<string, Map<string, RouterItem>>();
        let created = fixtureSession.created;
        let firstSeenAtMs: number | undefined;
        let sessionTitle: string | undefined;
        const { sessionId: inspectedId, endpoint: inspectedEndpoint } = inspect.target;
        const observations = new ReadableStream<AttachmentObservation>({
          async pull(controller): Promise<void> {
            try {
              while (true) {
                const next = await frames.next();
                if (next.done) {
                  cancelOpening();
                  controller.close();
                  return;
                }
                const frame = next.value;
                switch (frame.kind) {
                  case "history":
                    if (frame.record.event.kind === "sessionItem") {
                      const { item } = frame.record.event;
                      firstSeenAtMs ??= item.firstSeenAtMs;
                      sessionTitle = extractSessionInfoTitle(item.body) ?? sessionTitle;
                    }
                    projectRecord(frame.record, entries, routerGroups, created++);
                    continue;
                  case "snapshotEnd":
                    cancelOpening();
                    controller.enqueue({
                      kind: "snapshot",
                      snapshot: {
                        session:
                          typeof endpoint !== "function" && inspectedId === fixtureSessionId
                            ? { ...fixtureSession, id: sessionId }
                            : {
                                id: sessionId,
                                title: sanitizeTerminalText(sessionTitle ?? `Session ${inspectedId.slice(0, 8)}`, {
                                  singleLine: true,
                                }),
                                created: firstSeenAtMs ?? fixtureSession.created,
                                workspace: {
                                  directory:
                                    typeof endpoint === "function" || aliases?.targetFor(sessionId)
                                      ? `/${inspectedEndpoint.endpointId}/${sessionId}`
                                      : `/${inspectedEndpoint.endpointId}`,
                                  projectId: inspectedEndpoint.serviceId,
                                  name: inspectedEndpoint.endpointId,
                                },
                              },
                        cursor: frame.cursor,
                        entries: [...entries.values()],
                      },
                    });
                    return;
                  case "live":
                    controller.enqueue({
                      kind: "event",
                      event: {
                        ...projectRecord(frame.record, entries, routerGroups, created++),
                        cursor: frame.cursor,
                      },
                    });
                    return;
                  case "livePiece":
                    // Unsaved live text is not drawn by this attachment yet; the next saved
                    // body of its item carries the text (gw/DEL-02 hands drawing to the TUI).
                    continue;
                  case "resultSuffix": {
                    const staged = new Map(entries);
                    const stagedGroups = new Map([...routerGroups.entries()].map(([k, v]) => [k, new Map(v)]));
                    const events = frame.records.map((record) => ({
                      ...projectRecord(record, staged, stagedGroups, created++),
                      cursor: { epoch: frame.epoch, sequence: record.sequence },
                    }));
                    entries = staged;
                    routerGroups = stagedGroups;
                    for (const event of events) controller.enqueue({ kind: "event", event });
                    return;
                  }
                  case "gap":
                  case "ended":
                    controller.enqueue(frame);
                    controller.close();
                    cancelOpening();
                    observation.abort();
                    await frames.return(undefined);
                    return;
                }
              }
            } catch (error) {
              cancelOpening();
              observation.abort();
              await frames.return(undefined).catch((): void => {});
              controller.error(error);
            }
          },
          async cancel(): Promise<void> {
            cancelOpening();
            observation.abort();
            await frames.return(undefined);
          },
        });
        // Each page read and search ends with the screen's request or the attachment, whichever
        // comes first (never with the observation); either abort closes the Gateway call and
        // cancels its source read.
        const pageReader: GatewayPageReader = {
          readPage(query, signal) {
            const effectiveSignal = signal ? AbortSignal.any([signal, lifetime.signal]) : lifetime.signal;
            return Effect.runPromise(client.readPage(target, query, effectiveSignal));
          },
        };
        const searchReader: GatewaySearchReader = {
          search(query, signal) {
            return Effect.runPromise(client.search(target, query, AbortSignal.any([signal, lifetime.signal]))).then(
              (reply) => ({
                ...reply,
                hits: reply.hits.map((hit) => ({
                  ...hit,
                  target: { ...hit.target, sessionId: aliases?.screenId(hit.target.sessionId) ?? hit.target.sessionId },
                })),
              }),
            );
          },
        };
        return {
          kind: "attached",
          attachment: {
            observations,
            pageReader,
            searchReader,
            close(): void {
              cancelOpening();
              lifetime.abort();
            },
          },
        };
      } catch (error) {
        cancelOpening();
        lifetime.abort();
        throw error;
      }
    },
  };
}

function projectRecord(
  record: GatewayRecord,
  entries: Map<string, TranscriptEntry>,
  routerGroups: Map<string, Map<string, RouterItem>>,
  created: number,
): TranscriptChange {
  const event = record.event;
  switch (event.kind) {
    case "itemStarted":
    case "itemUpdated": {
      const item = event.item;
      const previous = entries.get(item.itemId);
      if (event.kind === "itemStarted" && previous) throw new Error("Gateway repeated an item identity");
      if (item.text === undefined || item.text === null) return { kind: "progress" };
      const kind =
        item.kind.kind === "agentMessage" ? "assistant" : item.kind.kind === "userMessage" ? "user" : "notice";
      if (previous !== undefined && previous.kind !== kind) throw new Error("Gateway changed a transcript item kind");
      const entry = {
        id: item.itemId,
        text: sanitizeTerminalText(item.text),
        kind,
        created: previous?.created ?? created,
        ...(previous?.completed ? { completed: true } : {}),
        ...(event.kind === "itemUpdated" ? { isUpdate: true } : {}),
        ...(kind === "user" ? { routerItemId: item.itemId } : {}),
      } satisfies TranscriptEntry;
      entries.set(entry.id, entry);
      return { kind: "entry", entry };
    }
    case "itemCompleted": {
      const previous = entries.get(event.itemId);
      if (!previous || previous.completed) return { kind: "progress" };
      const entry = { ...previous, completed: true };
      entries.set(entry.id, entry);
      return { kind: "entry", entry };
    }
    case "turnStarted":
      return { kind: "turn", status: "busy", turnId: event.turnId };
    case "turnEnded":
      return { kind: "turn", status: "idle", turnId: event.turnId };
    case "sessionItem": {
      const item = event.item;
      const body = item.body;
      if (isHiddenSessionMetadataItem(body)) return { kind: "progress" };
      const id = body.kind === "assistant" ? stableMessageId(body.group.id) : userRowId(item);
      const kind: TranscriptEntry["kind"] =
        body.kind === "user" ? "user" : body.kind === "assistant" ? "assistant" : "notice";
      const text =
        body.kind === "user"
          ? body.body.text.text
          : body.kind === "assistant"
            ? body.body.kind === "message" || body.body.kind === "thinking"
              ? body.body.text.text
              : body.body.kind === "other"
                ? (body.body.text ?? body.body.sourceKind)
                : `[${body.body.kind}]`
            : body.body.kind === "notice" || body.body.kind === "settingChange"
              ? body.body.text
              : body.body.kind === "oversizedNotice"
                ? `Item omitted (${body.body.originalKind})`
                : body.body.kind === "other"
                  ? (body.body.text ?? body.body.sourceKind)
                  : "";
      if (body.kind === "session" && body.body.kind === "usage") {
        return { kind: "progress" };
      }
      const previous = entries.get(id);
      let partOrdinal: number | undefined;
      let isNewPart: boolean | undefined;
      let isLastTextPart: boolean | undefined;
      let completed = true;
      if (body.kind === "assistant") {
        let groupMap = routerGroups.get(id);
        const hadGroupBefore = groupMap !== undefined;
        if (!groupMap) {
          groupMap = new Map();
          routerGroups.set(id, groupMap);
        }
        const hadItemBefore = groupMap.has(item.id);
        groupMap.set(item.id, item);
        const ordered = [...groupMap.values()].sort((left, right) => {
          const leftOrder = decodeDecimalCursor(left.order);
          const rightOrder = decodeDecimalCursor(right.order);
          if (leftOrder < rightOrder) return -1;
          if (leftOrder > rightOrder) return 1;
          return left.id.localeCompare(right.id);
        });
        completed = !ordered.some(
          (part) =>
            part.body.kind === "assistant" &&
            part.body.body.kind === "toolCall" &&
            (part.body.body.call.state.kind === "pending" || part.body.body.call.state.kind === "running"),
        );
        if (body.body.kind === "message") {
          const textParts = ordered.filter(
            (part) => part.body.kind === "assistant" && part.body.body.kind === "message",
          );
          const idx = textParts.findIndex((part) => part.id === item.id);
          partOrdinal = idx >= 0 ? idx : 0;
          isLastTextPart = idx >= 0 && idx === textParts.length - 1;
          isNewPart = hadGroupBefore && !hadItemBefore;
        } else {
          isLastTextPart = false;
        }
      }
      const entry = {
        id,
        text: sanitizeTerminalText(text),
        kind,
        created: item.firstSeenAtMs,
        completed,
        ...(previous !== undefined ? { isUpdate: true } : {}),
        ...(partOrdinal !== undefined ? { partOrdinal } : {}),
        ...(isNewPart !== undefined ? { isNewPart } : {}),
        ...(isLastTextPart !== undefined ? { isLastTextPart } : {}),
        ...(body.kind === "user" ? { routerItemId: item.id } : {}),
      } satisfies TranscriptEntry;
      entries.set(entry.id, entry);
      return { kind: "entry", entry };
    }
    case "resyncRequired":
      throw new Error("Expected a Gateway gap for resync");
    default: {
      const exhaustive: never = event;
      throw new Error(`Unhandled observation event ${String(exhaustive)}`);
    }
  }
}
