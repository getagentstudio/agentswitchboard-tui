import type { TuiClockScheduler } from "#app/launch/tui-runtime-ports";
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
  /**
   * Seed baseline text from freshly loaded page messages with `safeForDelta: false`
   * so the first live update after a page sends full text safely (R23), after which
   * strict prefix appends on the last text part may use `session.text.delta`.
   */
  seedLoadedTextBaselines(messages: readonly SessionMessageInfo[]): void {
    for (const msg of messages) {
      if (msg.type !== "assistant") continue;
      let lastText: string | undefined;
      for (const part of msg.content) {
        if (part.type === "text") lastText = part.text;
      }
      if (lastText !== undefined) {
        this.sentTextByMessage.set(msg.id, { text: lastText, safeForDelta: false });
      }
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
    if (existing && existing.type === "assistant") {
      const nextContent = [...existing.content];
      if (entry.isNewPart === true) {
        nextContent.push({ type: "text", text: entry.text });
      } else {
        let targetIndex = -1;
        if (entry.partOrdinal !== undefined) {
          let seenTextParts = 0;
          for (let i = 0; i < nextContent.length; i++) {
            if (nextContent[i]?.type === "text") {
              if (seenTextParts === entry.partOrdinal) {
                targetIndex = i;
                break;
              }
              seenTextParts += 1;
            }
          }
        } else {
          for (let i = nextContent.length - 1; i >= 0; i--) {
            if (nextContent[i]?.type === "text") {
              targetIndex = i;
              break;
            }
          }
        }
        if (targetIndex >= 0) {
          nextContent[targetIndex] = { type: "text", text: entry.text };
        } else {
          nextContent.push({ type: "text", text: entry.text });
        }
      }
      const alreadyCompleted = existing.time.completed !== undefined;
      messages[idx] = {
        ...existing,
        content: nextContent,
        ...(entry.completed && !alreadyCompleted
          ? {
              time: { ...existing.time, completed: entry.created },
              finish: "stop",
              cost: 0,
              tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
            }
          : {}),
      };
      return;
    }
    messages.push({
      id: entry.id,
      type: "assistant",
      agent: "switchboard",
      model: { id: "switchboard", providerID: "switchboard" },
      time: {
        created: entry.created,
        ...(entry.completed ? { completed: entry.created } : {}),
      },
      content: [{ type: "text", text: entry.text }],
      ...(entry.completed
        ? {
            finish: "stop",
            cost: 0,
            tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
          }
        : {}),
    });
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
  // OpenCode moves a delivered inbox row to its position in the live transcript.
  if (idx >= 0) messages.splice(idx, 1);
  messages.push(updated);
}

/**
 * Coordinates awaiting OpenCode's `GET /api/session/:id/message/:messageId`
 * single-message refetch after emitting a `session.model.selected` whole-message
 * replacement event (Probe 3 / F2).
 */
export class MessageReplacementTracker {
  constructor(private readonly scheduler: Pick<TuiClockScheduler, "setTimeout">) {}

  private readonly waiters = new Map<string, Set<() => void>>();

  waitFor(messageId: string, timeoutMs = 400): Promise<boolean> {
    return new Promise<boolean>((resolve) => {
      let settled = false;
      const done = (replaced: boolean): void => {
        if (settled) return;
        settled = true;
        timer.cancel();
        const set = this.waiters.get(messageId);
        set?.delete(onReplace);
        if (set && set.size === 0) this.waiters.delete(messageId);
        resolve(replaced);
      };
      const onReplace = (): void => done(true);
      const timer = this.scheduler.setTimeout(() => done(false), timeoutMs);
      let set = this.waiters.get(messageId);
      if (!set) {
        set = new Set();
        this.waiters.set(messageId, set);
      }
      set.add(onReplace);
    });
  }

  notify(messageId: string): void {
    const set = this.waiters.get(messageId);
    if (!set) return;
    for (const notify of [...set]) notify();
  }
}
