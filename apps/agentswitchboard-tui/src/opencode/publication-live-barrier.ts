import type { SessionMessageInfo } from "#opencode-client";
import type { TranscriptEntry, TranscriptEvent } from "#app/session/session-attachment";

export interface TextDeltaDecision {
  readonly kind: "delta" | "full";
  readonly text: string;
}

interface HeldLiveEvent {
  readonly sequence: bigint;
  readonly event: TranscriptEvent;
}

/**
 * Holds live events behind unwitnessed page bodies (R52) and plans safe
 * `session.text.delta` vs full-text updates (R23).
 */
export class LiveEventBarrier {
  private readonly heldLive: HeldLiveEvent[] = [];
  private readonly sentTextByMessage = new Map<
    string,
    { readonly text: string; readonly safeForDelta: boolean }
  >();

  enqueue(event: TranscriptEvent): void {
    this.heldLive.push({ sequence: event.cursor.sequence, event });
  }

  getHeldCount(): number {
    return this.heldLive.length;
  }

  drainEventsAfterCut(witnessedCut: bigint): readonly TranscriptEvent[] {
    const queued = this.heldLive.splice(0, this.heldLive.length);
    const deliverable: TranscriptEvent[] = [];
    for (const item of queued) {
      // Skip any event already included in the witnessed snapshot (R52).
      if (item.sequence <= witnessedCut) continue;
      deliverable.push(item.event);
    }
    return deliverable;
  }

  /**
   * Decide whether a text update may be sent as a `session.text.delta` or must
   * send the full text so far (R23).
   */
  planTextUpdate(
    messageId: string,
    fullText: string,
    isLastTextPart: boolean,
  ): TextDeltaDecision {
    const prior = this.sentTextByMessage.get(messageId);
    if (
      isLastTextPart &&
      prior !== undefined &&
      prior.safeForDelta &&
      fullText.length > prior.text.length &&
      fullText.startsWith(prior.text)
    ) {
      const addition = fullText.slice(prior.text.length);
      this.sentTextByMessage.set(messageId, { text: fullText, safeForDelta: true });
      return { kind: "delta", text: addition };
    }
    this.sentTextByMessage.set(messageId, { text: fullText, safeForDelta: true });
    return { kind: "full", text: fullText };
  }

  /**
   * Invalidate text delta continuity after a page, reconnect, or gap so the next
   * text update sends full text safely (R23).
   */
  markTextUnsafeForDelta(messageId?: string): void {
    if (messageId !== undefined) {
      const prior = this.sentTextByMessage.get(messageId);
      if (prior) {
        this.sentTextByMessage.set(messageId, { text: prior.text, safeForDelta: false });
      }
      return;
    }
    for (const [id, prior] of this.sentTextByMessage) {
      this.sentTextByMessage.set(id, { text: prior.text, safeForDelta: false });
    }
  }
}

export function applyLiveEntryToScreenMessages(
  messages: SessionMessageInfo[],
  entry: TranscriptEntry,
): void {
  const idx = messages.findIndex((msg) => msg.id === entry.id);
  if (entry.kind === "assistant") {
    const existing = idx >= 0 ? messages[idx] : undefined;
    const updated: SessionMessageInfo =
      existing && existing.type === "assistant"
        ? {
            ...existing,
            content: [{ type: "text", text: entry.text }],
            ...(entry.completed
              ? { time: { ...existing.time, completed: entry.created }, finish: "stop" }
              : {}),
          }
        : {
            id: entry.id,
            type: "assistant",
            agent: "switchboard",
            model: { id: "switchboard", providerID: "switchboard" },
            time: {
              created: entry.created,
              ...(entry.completed ? { completed: entry.created } : {}),
            },
            content: [{ type: "text", text: entry.text }],
            ...(entry.completed ? { finish: "stop" } : {}),
          };
    if (idx >= 0) messages[idx] = updated;
    else messages.push(updated);
    return;
  }
  const updated: SessionMessageInfo =
    entry.kind === "user"
      ? { id: entry.id, type: "user", time: { created: entry.created }, text: entry.text }
      : {
          id: entry.id,
          type: "synthetic",
          time: { created: entry.created },
          text: entry.text,
          description: entry.text,
        };
  if (idx >= 0) messages[idx] = updated;
  else messages.push(updated);
}
