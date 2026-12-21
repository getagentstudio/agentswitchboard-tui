export type NonEvictingStaleReason =
  | "screen-stream-reconnected"
  | "oversized-gateway-event"
  | "gateway-observation-ended"
  | "cursor-invalidated"
  | "gateway-reopen-denied"
  | "gateway-reconnect-failed";

const evictingReasons = [
  "changed-while-away",
  "live-follow-moved",
  "created-session",
  "gateway-catching-up",
  "witness-mismatch",
  "witness-timeout",
  "first-load-ack-declined",
  "older-load-ack-declined",
  "older-range-start-again",
] as const;

export type EvictingStaleReason = (typeof evictingReasons)[number];
export type StaleReason = NonEvictingStaleReason | EvictingStaleReason;

const EVICTING_STALE_REASONS: ReadonlySet<string> = new Set(evictingReasons);

/** An unknown reason on the wire must never clear the last visible transcript. */
export function staleReasonEvicts(reason: string): boolean {
  return EVICTING_STALE_REASONS.has(reason);
}
