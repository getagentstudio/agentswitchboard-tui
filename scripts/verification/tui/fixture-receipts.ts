import { must, type AppTrace } from "./fixture-terminal.ts";

export function observedHistory(
  events: readonly AppTrace[],
  requestId: string,
): readonly AppTrace[] {
  return events.filter(
    (event): boolean =>
      event.kind === "gateway-frame-consumed" &&
      event.requestId === requestId &&
      event.frame === "history",
  );
}

export interface HistoryCursor {
  readonly epoch: string;
  readonly sequence: string;
}

export function checkHistoryReceipts(
  events: readonly AppTrace[],
  requestId: string,
  expectedCursors: readonly HistoryCursor[],
): void {
  const records = observedHistory(events, requestId);
  must(
    records.length === expectedCursors.length &&
      records.every((record, index): boolean => {
        const expected = expectedCursors[index];
        return (
          expected !== undefined &&
          record.epoch === expected.epoch &&
          record.sequence === expected.sequence &&
          Object.keys(record).every((key) =>
            ["kind", "pid", "at", "requestId", "frame", "epoch", "sequence"].includes(key),
          )
        );
      }),
    "History evidence did not match the selected request and exact cursor",
  );
}

/**
 * Verify V4 mid-history watch count and bind gateway source retirement strictly to that watch (F6).
 */
export function assertV4WatchCountAndClose(params: {
  readonly observedItems: number;
  readonly expectedItems: number;
  readonly closeLinesBefore: readonly string[];
  readonly closeLinesAfter: readonly string[];
}): string {
  must(
    params.observedItems === params.expectedItems,
    `V4 history watch ended prematurely: compared ${params.observedItems} of ${params.expectedItems} required items`,
  );
  must(
    params.closeLinesAfter.length === params.closeLinesBefore.length + 1,
    `V4 expected exactly 1 new fixture-observe-close line for this watch (before=${params.closeLinesBefore.length}, after=${params.closeLinesAfter.length})`,
  );
  const newClose = params.closeLinesAfter[params.closeLinesAfter.length - 1] ?? "";
  must(
    /^fixture-observe-close id=\d+$/.test(newClose),
    `V4 unexpected gateway observe-close line: ${newClose}`,
  );
  return newClose;
}
