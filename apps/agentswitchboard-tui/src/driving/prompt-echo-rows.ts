/**
 * The TUI's own optimistic row for a prompt this screen sent, matched to the Router's row for it
 * when that arrives (R47 on this screen).
 *
 * The TUI renders a sent prompt at once under an id it made (its row id). The Router records that
 * id with the message as its display alias. When the Router's row carries the alias back, the
 * screen shows the row under it, so the TUI's row simply lands (`claimByAlias`). When it does not
 * (a source that keeps no alias), the screen's projection holds the Router's own id (R53), so when
 * the Router's user row lands the screen retracts the optimistic row in the same breath and shows
 * the Router's: one row, never two, and no pending entry left behind (P10.2).
 *
 * A row is registered before its command is sent, because the Router's row can land before the
 * command's answer does.
 */
export interface EchoClaim {
  /** The TUI's row id to retract. */
  readonly rowId: string;
  /** Whether the screen was already told the row is queued (`session.inbox.enqueued`). */
  readonly queuedSent: boolean;
}

interface WaitingRow {
  readonly rowId: string;
  readonly text: string;
  queuedSent: boolean;
}

export class PromptEchoRows {
  private readonly waiting = new Map<string, WaitingRow[]>();
  private readonly landedListeners: ((sessionId: string, rowId: string) => void)[] = [];

  /** Tells `listener` each time the Router's row for a waiting row lands. */
  onRowLanded(listener: (sessionId: string, rowId: string) => void): void {
    this.landedListeners.push(listener);
  }

  /**
   * Takes the waiting row the Router's row names by its display alias (R47): the Router's row
   * is then the TUI's own row under its own id, so nothing is retracted.
   */
  claimByAlias(sessionId: string, alias: string): boolean {
    const rows = this.waiting.get(sessionId);
    const index = rows?.findIndex((row) => row.rowId === alias) ?? -1;
    if (rows === undefined || index < 0) return false;
    rows.splice(index, 1);
    if (rows.length === 0) this.waiting.delete(sessionId);
    this.tellLanded(sessionId, alias);
    return true;
  }

  private tellLanded(sessionId: string, rowId: string): void {
    for (const listener of this.landedListeners) listener(sessionId, rowId);
  }

  /** Registers the TUI row for a prompt about to be sent. */
  expect(sessionId: string, rowId: string, text: string): void {
    const rows = this.waiting.get(sessionId) ?? [];
    rows.push({ rowId, text, queuedSent: false });
    this.waiting.set(sessionId, rows);
  }

  /**
   * Marks that the row was answered as on record. Answers whether the screen should now be told
   * it is queued: not when the Router's row already took its place.
   */
  markRecorded(sessionId: string, rowId: string): boolean {
    const row = this.waiting.get(sessionId)?.find((candidate) => candidate.rowId === rowId);
    if (row === undefined) return false;
    row.queuedSent = true;
    return true;
  }

  /** Forgets a row whose prompt was not recorded: the TUI rolls it back itself. */
  forget(sessionId: string, rowId: string): void {
    const rows = this.waiting.get(sessionId);
    if (rows === undefined) return;
    const remaining = rows.filter((row) => row.rowId !== rowId);
    if (remaining.length === 0) this.waiting.delete(sessionId);
    else this.waiting.set(sessionId, remaining);
  }

  /** Takes the oldest waiting row whose text is the Router user row's text, if there is one. */
  claim(sessionId: string, routerRowText: string): EchoClaim | undefined {
    const rows = this.waiting.get(sessionId);
    const index = rows?.findIndex((row) => row.text === routerRowText) ?? -1;
    if (rows === undefined || index < 0) return undefined;
    const [row] = rows.splice(index, 1);
    if (rows.length === 0) this.waiting.delete(sessionId);
    if (row === undefined) return undefined;
    this.tellLanded(sessionId, row.rowId);
    return { rowId: row.rowId, queuedSent: row.queuedSent };
  }

  waitingCount(sessionId: string): number {
    return this.waiting.get(sessionId)?.length ?? 0;
  }
}
