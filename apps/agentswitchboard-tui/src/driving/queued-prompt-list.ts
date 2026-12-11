/**
 * The prompts this screen queued that wait in a session's waiting list (R48). Each entry is
 * named on the TUI's side by its row id (the inbox id the TUI's queue bar uses) and on the
 * Router's side by the queue prompt's request id and the entry's version, which every send now,
 * delete and pull back names. An entry leaves when a change to it is on record, or when the
 * Router's row for it lands in the history.
 */
export interface QueuedPrompt {
  /** The TUI's row id: the inbox id of the queue bar's entry. */
  readonly inboxId: string;
  /** The queue prompt's request id: the entry's name at the Router. */
  readonly targetRequestId: string;
  /** The entry's version as the Router last answered it (from 1). */
  readonly version: number;
  readonly text: string;
  /** When the screen queued it, on the screen's clock. */
  readonly queuedAtMs: number;
}

export class QueuedPromptList {
  private readonly bySession = new Map<string, QueuedPrompt[]>();

  add(sessionId: string, entry: QueuedPrompt): void {
    const entries = (this.bySession.get(sessionId) ?? []).filter((held) => held.inboxId !== entry.inboxId);
    entries.push(entry);
    this.bySession.set(sessionId, entries);
  }

  /** The session's waiting entries, oldest first. */
  list(sessionId: string): readonly QueuedPrompt[] {
    return this.bySession.get(sessionId) ?? [];
  }

  find(sessionId: string, inboxId: string): QueuedPrompt | undefined {
    return this.bySession.get(sessionId)?.find((entry) => entry.inboxId === inboxId);
  }

  /** Removes the entry; answers whether it was held. */
  remove(sessionId: string, inboxId: string): boolean {
    const entries = this.bySession.get(sessionId);
    if (entries === undefined) return false;
    const remaining = entries.filter((entry) => entry.inboxId !== inboxId);
    if (remaining.length === entries.length) return false;
    if (remaining.length === 0) this.bySession.delete(sessionId);
    else this.bySession.set(sessionId, remaining);
    return true;
  }

  count(sessionId: string): number {
    return this.bySession.get(sessionId)?.length ?? 0;
  }
}
