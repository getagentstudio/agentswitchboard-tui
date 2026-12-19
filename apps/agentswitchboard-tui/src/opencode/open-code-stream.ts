import type { TuiClockScheduler } from "#app/launch/tui-runtime-ports";
import { legacySystemClockScheduler } from "#app/launch/legacy-runtime-defaults";
import type {
  FormAnswer,
  LocationPublicRef,
  OpenCodeEvent,
  PermissionReply,
  PermissionRequest,
  SessionInboxUser,
} from "#opencode-client";
import type { CompositionTrace } from "#app/launch/launch-transport";
import type { EchoClaim, PromptEchoRows } from "#app/driving/prompt-echo-rows";
import type { DrivingNotice } from "#app/driving/session-driving-controller";
import type { TranscriptEvent } from "#app/session/session-attachment";

interface StreamListener {
  readonly send: (bytes: string) => void;
  readonly close: () => void;
}

type AttachmentWarning = Extract<OpenCodeEvent, { type: "tui.toast.show" }>;

export interface OpenCodeStreamOptions {
  readonly clock?: Pick<TuiClockScheduler, "nowEpochMs" | "setInterval">;
  readonly keepaliveIntervalMs?: number;
  readonly onReconnect?: () => void;
  /** The TUI rows of prompts this screen sent, retracted when the Router's own row lands (R47). */
  readonly echoRows?: PromptEchoRows;
}

export interface LiveTextBridge {
  readonly planTextUpdate: (
    messageId: string,
    fullText: string,
    isLastTextPart: boolean,
  ) => { readonly kind: "delta" | "full"; readonly text: string };
  readonly isMessageLoaded: (messageId: string) => boolean;
}

export class OpenCodeStream {
  private readonly listeners = new Set<StreamListener>();
  private sequence = 0;
  private openCount = 0;
  private warning?: AttachmentWarning;
  private readonly seen: Set<string>;
  private readonly completedMessages = new Set<string>();
  private readonly encoder = new TextEncoder();
  private readonly keepaliveIntervalMs: number;
  private readonly onReconnect?: () => void;
  private readonly echoRows?: PromptEchoRows;

  private readonly clock: NonNullable<OpenCodeStreamOptions["clock"]>;

  constructor(
    private readonly trace: CompositionTrace,
    private readonly location: LocationPublicRef,
    existingEntries: readonly { readonly id: string }[] = [],
    options?: OpenCodeStreamOptions,
  ) {
    this.clock = options?.clock ?? legacySystemClockScheduler();
    this.seen = new Set(existingEntries.map((entry) => entry.id));
    this.keepaliveIntervalMs = options?.keepaliveIntervalMs ?? 15_000;
    this.onReconnect = options?.onReconnect;
    this.echoRows = options?.echoRows;
  }

  publishCatalogUpdated(directory: string, created: number): void {
    for (const type of [
      "provider.updated",
      "model.updated",
      "agent.updated",
      "skill.updated",
      "command.updated",
    ] as const) {
      this.send({ type, id: "evt_catalog_" + ++this.sequence, created, location: { directory }, data: {} });
      this.trace({ kind: "catalog-updated", type, directory });
    }
  }

  listenerCount(): number {
    return this.listeners.size;
  }

  openCountTotal(): number {
    return this.openCount;
  }

  markMessageLoaded(messageId: string, completed = false, sessionId?: string): void {
    const key = sessionId === undefined ? messageId : sessionId + "\0" + messageId;
    this.seen.add(key);
    if (completed) this.completedMessages.add(key);
  }

  private loaded(sessionId: string, messageId: string): boolean {
    return this.seen.has(sessionId + "\0" + messageId) || this.seen.has(messageId);
  }

  open(signal: AbortSignal): Response {
    let cleanup: () => void = (): void => {};
    let closed = false;
    const isReconnect = this.openCount > 0;
    this.openCount += 1;

    const body = new ReadableStream<Uint8Array>({
      start: (controller): void => {
        const send = (bytes: string): void => {
          if (closed) return;
          controller.enqueue(this.encoder.encode(bytes));
        };
        const stop = (): void => {
          if (closed) return;
          closed = true;
          cleanup();
          try {
            controller.close();
          } catch {
            // Stream controller already closed.
          }
        };
        const listener: StreamListener = { send, close: stop };
        const keepalive = this.clock.setInterval((): void => {
          send(": keepalive\n\n");
          this.trace({ kind: "sse-keepalive" });
        }, this.keepaliveIntervalMs);

        cleanup = (): void => {
          keepalive.cancel();
          this.listeners.delete(listener);
          signal.removeEventListener("abort", stop);
          cleanup = (): void => {};
          this.trace({ kind: "sse-closed" });
        };

        if (signal.aborted) {
          stop();
          return;
        }
        signal.addEventListener("abort", stop, { once: true });

        const connected = {
          id: `evt_fixture_connected_${this.openCount}`,
          type: "server.connected",
          data: {},
        } satisfies OpenCodeEvent;
        send(encodeRawEvent(connected));
        // A terminal Gateway frame can arrive before OpenCode opens its SSE stream.
        if (this.warning) send(encodeRawEvent(this.warning));
        this.trace({ kind: "sse-connected", reconnect: isReconnect });
        this.listeners.add(listener);
        if (isReconnect) {
          this.onReconnect?.();
        }
      },
      cancel(): void {
        closed = true;
        cleanup();
      },
    });
    return new Response(body, { headers: { "content-type": "text/event-stream" } });
  }

  /**
   * Simulate or handle a failure of the screen's OWN local SSE stream (R27):
   * closes all connected client streams so OpenCode's native reconnect runs and reloads open tabs.
   * Distinct from a gateway link drop, which keeps client SSE streams open with keepalives.
   */
  forceDisconnectClientStreams(): void {
    for (const listener of [...this.listeners]) {
      listener.close();
    }
  }

  /**
   * Emit a plugin RPC event (`rpc.<rpcId>.<eventName>`) over the screen's SSE stream (R25).
   * Always includes `location` so OpenCode routes it to our loaded TUI plugin.
   */
  emitRpcEvent(rpcId: string, eventName: string, data: unknown): void {
    const event = {
      id: `evt_rpc_${++this.sequence}`,
      created: this.clock.nowEpochMs(),
      type: `rpc.${rpcId}.${eventName}`,
      location: this.location,
      data,
    };
    this.sendRaw(event);
  }

  /**
   * Emit an incremental text delta for the last text part of a loaded assistant message (R23).
   */
  publishTextDelta(sessionId: string, assistantMessageId: string, delta: string): void {
    if (!this.loaded(sessionId, assistantMessageId)) {
      // R21: Never emit step/text updates for a message the screen has not loaded.
      return;
    }
    this.send({
      id: `evt_delta_${++this.sequence}`,
      created: this.clock.nowEpochMs(),
      type: "session.text.delta",
      data: { sessionID: sessionId, assistantMessageID: assistantMessageId, ordinal: 0, delta },
    });
    this.trace({
      kind: "sse-text-delta",
      sessionId,
      messageId: assistantMessageId,
      deltaLength: delta.length,
    });
  }

  /**
   * Emit the full text so far for a loaded assistant message (R23 safe replacement).
   */
  publishTextFull(sessionId: string, assistantMessageId: string, text: string): void {
    if (!this.loaded(sessionId, assistantMessageId)) return;
    const durable = { aggregateID: sessionId, seq: ++this.sequence, version: 1 } as const;
    this.send({
      id: `evt_full_${durable.seq}`,
      created: this.clock.nowEpochMs(),
      durable,
      type: "session.text.ended",
      data: { sessionID: sessionId, assistantMessageID: assistantMessageId, ordinal: 0, text },
    });
  }

  publish(sessionId: string, event: TranscriptEvent, textBridge?: LiveTextBridge): void {
    const { cursor } = event;
    if (event.kind === "progress") return;
    if (event.kind === "turn") {
      this.send({
        id: `evt_fixture_status_${++this.sequence}`,
        created: this.clock.nowEpochMs(),
        type: "session.status",
        data: { sessionID: sessionId, status: { type: event.status } },
      });
      return;
    }
    const { entry } = event;
    const key = sessionId + "\0" + entry.id;
    const alreadySeen = this.loaded(sessionId, entry.id);
    const isLoaded = alreadySeen || (textBridge?.isMessageLoaded(entry.id) ?? false);
    if (entry.kind === "assistant" && entry.isUpdate === true && !isLoaded) {
      // R21: Never emit step/text updates for a message the screen has not loaded.
      return;
    }
    this.seen.add(key);
    // OpenCode's sequence is numeric. A renderer-local counter preserves exact Router cursors in the projection.
    const durable = { aggregateID: sessionId, seq: ++this.sequence, version: 1 } as const;
    const eventId = `evt_gateway_${durable.seq}`;
    const created = entry.created;
    if (entry.kind === "assistant") {
      const data = { sessionID: sessionId, assistantMessageID: entry.id };
      const ordinal = entry.partOrdinal ?? 0;
      const isLastTextPart = entry.isLastTextPart !== false;
      if (!alreadySeen) {
        this.send({
          id: eventId,
          created,
          durable,
          type: "session.step.started",
          data: {
            ...data,
            agent: "switchboard",
            model: { id: "switchboard", providerID: "switchboard" },
            started: created,
          },
        });
        this.send({
          id: `${eventId}_start`,
          created,
          durable,
          type: "session.text.started",
          data: { ...data, ordinal },
        });
        textBridge?.planTextUpdate(entry.id, entry.text, isLastTextPart);
        this.send({
          id: `${eventId}_text`,
          created,
          durable,
          type: "session.text.ended",
          data: { ...data, ordinal, text: entry.text },
        });
      } else if (entry.isNewPart === true) {
        this.send({
          id: `${eventId}_start`,
          created,
          durable,
          type: "session.text.started",
          data: { ...data, ordinal },
        });
        textBridge?.planTextUpdate(entry.id, entry.text, isLastTextPart);
        this.send({
          id: `${eventId}_text`,
          created,
          durable,
          type: "session.text.ended",
          data: { ...data, ordinal, text: entry.text },
        });
      } else if (!isLastTextPart) {
        // Pinned OpenCode 521ceac's `session.text.ended` / `session.text.delta` always target the
        // last text part (`data.ts:562-567`), ignoring `ordinal`. Trigger whole-message replacement
        // via `session.model.selected` (Probe 3 / `data.ts:819-843`) so OpenCode refetches
        // `GET /api/session/:id/message/:messageId` and replaces the full multi-part row in place!
        const replacementEventId = entry.id.startsWith("msg_") ? `evt_${entry.id.slice(4)}` : `evt_${entry.id}`;
        this.send({
          id: replacementEventId,
          created,
          durable,
          type: "session.model.selected",
          data: {
            sessionID: sessionId,
            model: { id: "switchboard", providerID: "switchboard" },
          },
        });
        this.trace({
          kind: "sse-message-replace",
          sessionId,
          messageId: entry.id,
          ordinal,
        });
      } else {
        const decision = textBridge
          ? textBridge.planTextUpdate(entry.id, entry.text, isLastTextPart)
          : { kind: "full" as const, text: entry.text };
        if (decision.kind === "delta") {
          this.send({
            id: `${eventId}_delta`,
            created,
            type: "session.text.delta",
            data: { ...data, ordinal, delta: decision.text },
          });
          this.trace({
            kind: "sse-text-delta",
            sessionId,
            messageId: entry.id,
            ordinal,
            deltaLength: decision.text.length,
          });
        } else {
          this.send({
            id: `${eventId}_text`,
            created,
            durable,
            type: "session.text.ended",
            data: { ...data, ordinal, text: decision.text },
          });
        }
      }
      if (entry.completed && !this.completedMessages.has(key) && !this.completedMessages.has(entry.id)) {
        this.completedMessages.add(key);
        this.send({
          id: `${eventId}_end`,
          created,
          durable,
          type: "session.step.ended",
          data: {
            ...data,
            finish: "stop",
            cost: 0,
            tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
          },
        });
      }
    } else if (entry.kind === "notice" && !alreadySeen) {
      this.send({
        id: entry.id.replace(/^msg_/, "evt_"),
        created,
        durable,
        type: "session.synthetic",
        data: { sessionID: sessionId, text: entry.text, description: entry.text },
      });
    } else {
      if (entry.kind === "user" && !alreadySeen) {
        // A row under the sender's alias is the TUI's own row landing (R47); otherwise the
        // Router's row takes the place of the TUI's optimistic one.
        const landedUnderAlias = this.echoRows?.claimByAlias(sessionId, entry.id) ?? false;
        const claim = landedUnderAlias ? undefined : this.echoRows?.claim(sessionId, entry.text);
        if (claim !== undefined) this.retractSentRow(sessionId, claim, created);
      }
      const data = { sessionID: sessionId, inboxID: entry.id };
      const item =
        entry.kind === "user"
          ? ({ type: "user", delivery: "steer", payload: { text: entry.text } } as const)
          : ({
              type: "synthetic",
              delivery: "steer",
              payload: { text: entry.text, description: entry.text },
            } as const);
      this.send({
        id: eventId,
        created,
        durable,
        type: "session.inbox.enqueued",
        data: { ...data, item },
      });
      this.send({
        id: `${eventId}_delivered`,
        created,
        durable,
        type: "session.inbox.delivered",
        data,
      });
    }
    this.trace({
      kind: "sse-event",
      epoch: cursor.epoch.toString(),
      sequence: cursor.sequence.toString(),
      listeners: this.listeners.size,
    });
  }

  /** A Central approval waiting on `request.sessionID` reaches OpenCode's prompt (`R51`). */
  emitPermissionAsked(request: PermissionRequest, created: number): void {
    this.send({
      id: `evt_permission_${++this.sequence}`,
      created,
      type: "permission.asked",
      location: this.location,
      data: request,
    });
    this.trace({ kind: "sse-permission-asked", sessionId: request.sessionID, requestId: request.id });
  }

  /** The approval prompt goes: answered here or elsewhere. */
  emitPermissionReplied(sessionId: string, requestId: string, reply: PermissionReply, created: number): void {
    this.send({
      id: `evt_permission_${++this.sequence}`,
      created,
      type: "permission.replied",
      location: this.location,
      data: { sessionID: sessionId, requestID: requestId, reply },
    });
    this.trace({ kind: "sse-permission-replied", sessionId, requestId, reply });
  }

  /** A Central question reaches OpenCode's form; OpenCode reads a form only with its location. */
  emitFormCreated(form: Extract<OpenCodeEvent, { type: "form.created" }>["data"]["form"], created: number): void {
    this.send({
      id: `evt_form_${++this.sequence}`,
      created,
      type: "form.created",
      location: this.location,
      data: { form },
    });
    this.trace({ kind: "sse-form-created", sessionId: form.sessionID, formId: form.id });
  }

  emitFormReplied(sessionId: string, formId: string, answer: FormAnswer, created: number): void {
    this.send({
      id: `evt_form_${++this.sequence}`,
      created,
      type: "form.replied",
      location: this.location,
      data: { id: formId, sessionID: sessionId, answer },
    });
    this.trace({ kind: "sse-form-replied", sessionId, formId });
  }

  emitFormCancelled(sessionId: string, formId: string, created: number): void {
    this.send({
      id: `evt_form_${++this.sequence}`,
      created,
      type: "form.cancelled",
      location: this.location,
      data: { id: formId, sessionID: sessionId },
    });
    this.trace({ kind: "sse-form-cancelled", sessionId, formId });
  }

  onPromptLanded(listener: (sessionId: string, rowId: string) => void): void {
    this.echoRows?.onRowLanded(listener);
  }

  /** Tells the screen a prompt it sent is on record, under the TUI's own row id (R47, P10.1b). */
  publishQueuedPrompt(sessionId: string, row: SessionInboxUser): void {
    const durable = { aggregateID: sessionId, seq: ++this.sequence, version: 1 } as const;
    this.send({
      id: `evt_sent_${durable.seq}`,
      created: row.time.created,
      durable,
      type: "session.inbox.enqueued",
      data: {
        sessionID: sessionId,
        inboxID: row.id,
        item: { type: "user", delivery: row.delivery, payload: row.payload },
      },
    });
    this.trace({ kind: "sse-sent-prompt-queued", sessionId, rowId: row.id });
  }

  /** Tells the screen a queued prompt left the waiting list without running (R48). */
  publishQueuedPromptCancelled(sessionId: string, inboxId: string, created: number): void {
    const durable = { aggregateID: sessionId, seq: ++this.sequence, version: 1 } as const;
    this.send({
      id: `evt_queue_cancelled_${durable.seq}`,
      created,
      durable,
      type: "session.inbox.cancelled",
      data: { sessionID: sessionId, inboxID: inboxId },
    });
    this.trace({ kind: "sse-queued-prompt-cancelled", sessionId, rowId: inboxId });
  }

  /** Tells the screen the Router's title for the session (R56). */
  publishRenamed(sessionId: string, title: string, created: number): void {
    const durable = { aggregateID: sessionId, seq: ++this.sequence, version: 1 } as const;
    this.send({
      id: `evt_renamed_${durable.seq}`,
      created,
      durable,
      type: "session.renamed",
      data: { sessionID: sessionId, title },
    });
  }

  /** A notice the TUI shows as a toast: why a write was refused, or what became of a command. */
  showNotice(notice: DrivingNotice, created: number): void {
    this.sendRaw({
      id: `evt_notice_${++this.sequence}`,
      created,
      type: "tui.toast.show",
      location: this.location,
      data: { title: notice.title, message: notice.message, variant: notice.variant },
    });
    this.trace({ kind: "driving-notice", title: notice.title, message: notice.message });
  }

  /**
   * The Router's row for a prompt this screen sent has landed: the TUI's optimistic row goes, so
   * the transcript holds one row, the Router's. A row the screen was never told is queued is
   * acknowledged first, so it leaves the TUI's outbox too.
   */
  private retractSentRow(sessionId: string, claim: EchoClaim, created: number): void {
    if (!claim.queuedSent) {
      this.publishQueuedPrompt(sessionId, {
        id: claim.rowId,
        sessionID: sessionId,
        time: { created },
        type: "user",
        payload: { text: "" },
        delivery: "steer",
      });
    }
    const durable = { aggregateID: sessionId, seq: ++this.sequence, version: 1 } as const;
    this.send({
      id: `evt_sent_retracted_${durable.seq}`,
      created,
      durable,
      type: "session.inbox.cancelled",
      data: { sessionID: sessionId, inboxID: claim.rowId },
    });
    this.trace({ kind: "sse-sent-prompt-retracted", sessionId, rowId: claim.rowId });
  }

  reportUnavailable(message: string): void {
    this.warning = {
      id: `evt_fixture_error_${++this.sequence}`,
      created: this.clock.nowEpochMs(),
      type: "tui.toast.show",
      location: this.location,
      data: { title: "Gateway observation ended", message, variant: "warning" },
    };
    this.send(this.warning);
  }

  private send(event: OpenCodeEvent): void {
    this.sendRaw(event);
  }

  private sendRaw(event: Record<string, unknown>): void {
    if (event.type === "session.model.selected" || event.type === "session.agent.selected")
      this.trace({ kind: "selection-event", type: event.type });
    const bytes = encodeRawEvent(event);
    for (const listener of this.listeners) listener.send(bytes);
  }
}

function encodeRawEvent(event: Record<string, unknown>): string {
  return `data: ${JSON.stringify(event)}\n\n`;
}
