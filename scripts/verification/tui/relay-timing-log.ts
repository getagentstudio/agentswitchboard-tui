// Read the FD 3 relay's timing log (`fixture_relay --timing-log`): event names, tool names
// from the relay's own allowlist, byte counts and times. It never carries content.
import assert from "node:assert/strict";
import { jsonObject } from "./gateway-tool-client.ts";

const eventNames = [
  "open",
  "req_head",
  "mcp_tool",
  "resp_first",
  "resp_chunk",
  "eof",
  "reset",
] as const;
type RelayEventName = (typeof eventNames)[number];

export interface RelayEvent {
  readonly stream: number;
  readonly event: RelayEventName;
  /** The relay's start anchor plus its monotonic clock, on the reader's clock. */
  readonly atMs: number;
  readonly tool?: string;
  readonly bytes?: number;
}

function wholeNumber(value: unknown, label: string): number {
  assert(typeof value === "number" && Number.isSafeInteger(value) && value >= 0, `bad ${label}`);
  return value;
}

/**
 * Complete lines only: the relay may be writing its last one. The relay's anchor is a system time,
 * and `systemToReaderMs` moves it onto the clock the reader timed its own actions with.
 */
export function parseRelayTimingLog(text: string, systemToReaderMs: number = 0): readonly RelayEvent[] {
  const lines = text.split("\n").slice(0, -1);
  if (!lines.length) return [];
  const [start, ...rest] = lines.map((line) => jsonObject(JSON.parse(line), "timing line"));
  assert(start?.event === "start" && start.mono_ns === 0, "timing log has no start anchor");
  const anchorMs = wholeNumber(start.epoch_us, "epoch_us") / 1000 + systemToReaderMs;
  return rest.map((line): RelayEvent => {
    const event = eventNames.find((name) => name === line.event);
    assert(event, `unknown timing event ${String(line.event)}`);
    const base = {
      stream: wholeNumber(line.stream, "stream"),
      event,
      atMs: anchorMs + wholeNumber(line.mono_ns, "mono_ns") / 1_000_000,
    };
    if (event === "mcp_tool") {
      assert(typeof line.tool === "string", "mcp_tool without a tool");
      return { ...base, tool: line.tool };
    }
    if (event === "resp_first" || event === "resp_chunk")
      return { ...base, bytes: wholeNumber(line.bytes, "bytes") };
    return base;
  });
}

export interface RelayCall {
  readonly stream: number;
  readonly tool?: string;
  readonly openedMs: number;
  readonly firstByteMs?: number;
  readonly endedMs?: number;
  readonly reset: boolean;
  readonly responseBytes: number;
}

export function relayCalls(events: readonly RelayEvent[]): readonly RelayCall[] {
  const calls = new Map<number, RelayCall>();
  for (const { stream, event, atMs, tool, bytes } of events) {
    if (event === "open") {
      calls.set(stream, { stream, openedMs: atMs, reset: false, responseBytes: 0 });
      continue;
    }
    const call = calls.get(stream);
    assert(call, `stream ${stream} never opened`);
    if (event === "mcp_tool") calls.set(stream, { ...call, tool });
    else if (event === "resp_first") calls.set(stream, { ...call, firstByteMs: atMs });
    else if (event === "resp_chunk")
      calls.set(stream, { ...call, responseBytes: call.responseBytes + (bytes ?? 0) });
    else if (event === "eof" || event === "reset")
      calls.set(stream, {
        ...call,
        endedMs: call.endedMs ?? atMs,
        reset: call.reset || (event === "reset" && call.endedMs === undefined),
      });
  }
  return [...calls.values()];
}

/**
 * When text published at `publishedMs` reached the UI's observation stream. Heartbeats share that
 * stream, so the caller pads its text and only a chunk of at least `leastBytes` counts.
 */
export function observedArrival(
  events: readonly RelayEvent[],
  publishedMs: number,
  untilMs: number,
  leastBytes: number,
): number | undefined {
  const observing = new Set(
    events.filter(({ tool }) => tool === "events_observe").map(({ stream }) => stream),
  );
  return events.find(
    ({ stream, event, atMs, bytes = 0 }) =>
      event === "resp_chunk" &&
      observing.has(stream) &&
      bytes >= leastBytes &&
      atMs >= publishedMs &&
      atMs < untilMs,
  )?.atMs;
}

/** Where one action's time went. The page's last byte is the last FD 3 event the frame needs. */
export interface ActionBreakdown {
  readonly keyToRequestMs: number;
  readonly requestToFirstByteMs: number;
  readonly firstByteToLastByteMs: number;
  readonly lastByteToDrawnMs: number;
}

export function pageBreakdown(
  calls: readonly RelayCall[],
  sentMs: number,
  drawnMs: number,
): ActionBreakdown | undefined {
  const inside = calls.filter((call) => call.openedMs >= sentMs && call.openedMs <= drawnMs);
  const first = inside[0];
  const page = inside.findLast(
    (call) => call.tool === "session_read_page" && !call.reset && (call.endedMs ?? 0) <= drawnMs,
  );
  if (!first || !page || page.firstByteMs === undefined || page.endedMs === undefined)
    return undefined;
  return {
    keyToRequestMs: first.openedMs - sentMs,
    requestToFirstByteMs: page.firstByteMs - first.openedMs,
    firstByteToLastByteMs: page.endedMs - page.firstByteMs,
    lastByteToDrawnMs: drawnMs - page.endedMs,
  };
}
