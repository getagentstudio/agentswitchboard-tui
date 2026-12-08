import type { TranscriptEvent } from "#app/session/session-attachment";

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
