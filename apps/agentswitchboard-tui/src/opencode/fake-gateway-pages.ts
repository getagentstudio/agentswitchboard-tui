import type { RouterItem } from "#gateway/contract/generated-contract";
import { decodeDecimalCursor } from "#gateway/contract/exact-u64";
import type {
  GatewayPageReply,
  PageSelectorQuery,
  ReadPageQuery,
} from "#gateway/transport/gateway-client";
import type { GatewayRecord } from "#gateway/transport/gateway-frames";
import type { GatewayPageReader } from "#app/opencode/publication-paging";

/**
 * Test support: answers the Gateway's whole-message page contract from a list of saved
 * records, the way the local Gateway's fixture source does (latest revision per item, one
 * message per user item, session notice or assistant group). It groups items only; the real
 * whole-message proofs live in the Gateway's own tests.
 */
export interface FakePageCall {
  readonly selector: PageSelectorQuery;
  readonly messageLimit: number;
}

export const fakeTarget = {
  endpoint: { serviceId: "00000000-0000-4000-8000-000000000001", endpointId: "claude-local" },
  sessionId: "ses_fixture",
} as const;
const defaultTarget = fakeTarget;

interface Message {
  readonly key: string;
  readonly items: RouterItem[];
  readonly start: bigint;
}

/** The Router items saved by records up to `asOf`, latest revision per item, by place. */
export function routerItemsFromRecords(records: readonly GatewayRecord[], asOf?: bigint): RouterItem[] {
  const latest = new Map<string, RouterItem>();
  const legacyPlaces = new Map<string, bigint>();
  for (const record of records) {
    if (asOf !== undefined && record.sequence > asOf) continue;
    const event = record.event;
    if (event.kind === "sessionItem") {
      latest.set(event.item.id, event.item);
      continue;
    }
    if ((event.kind !== "itemStarted" && event.kind !== "itemUpdated") || typeof event.item.text !== "string") {
      continue;
    }
    const place = legacyPlaces.get(event.item.itemId) ?? record.sequence;
    legacyPlaces.set(event.item.itemId, place);
    const text = event.item.text;
    const base = { id: event.item.itemId, turn: null, order: place.toString(), firstSeenAtMs: 1_700_000_000_000 };
    const kind = event.item.kind.kind;
    latest.set(
      event.item.itemId,
      kind === "userMessage"
        ? { ...base, body: { kind: "user", body: { kind: "message", sender: "", text: { cut: false, text } } } }
        : kind === "agentMessage"
          ? {
              ...base,
              body: {
                kind: "assistant",
                group: { id: event.item.itemId, order: place.toString() },
                body: { kind: "message", text: { cut: false, text } },
              },
            }
          : { ...base, body: { kind: "session", body: { kind: "notice", text } } },
    );
  }
  return [...latest.values()].sort((left, right) =>
    decodeDecimalCursor(left.order) < decodeDecimalCursor(right.order) ? -1 : 1,
  );
}

function messagesOf(items: readonly RouterItem[]): Message[] {
  const byKey = new Map<string, Message>();
  for (const item of items) {
    const key = item.body.kind === "assistant" ? `g:${item.body.group.id}` : `i:${item.id}`;
    const existing = byKey.get(key);
    if (existing) existing.items.push(item);
    else byKey.set(key, { key, items: [item], start: decodeDecimalCursor(item.order) });
  }
  return [...byKey.values()].sort((left, right) => (left.start < right.start ? -1 : 1));
}

/** One Gateway page reply for `query`, read from `records` as of `asOf` (default: last record). */
export function pageReplyFromRecords(
  records: readonly GatewayRecord[],
  query: { readonly selector: PageSelectorQuery; readonly messageLimit: number },
  options: {
    readonly asOf?: bigint;
    readonly pinId?: string;
    readonly target?: GatewayPageReply["target"];
  } = {},
): GatewayPageReply {
  const fakeTarget = options.target ?? defaultTarget;
  const asOf = options.asOf ?? records.at(-1)?.sequence ?? 0n;
  const pinId = options.pinId ?? `pin-${asOf}`;
  const all = messagesOf(routerItemsFromRecords(records, asOf));
  const selector = query.selector;
  let eligible = all;
  if (selector.kind === "olderThan") {
    const before = decodeDecimalCursor(selector.before);
    eligible = all.filter((message) => message.start < before);
  }
  let taken = eligible.slice(Math.max(0, eligible.length - query.messageLimit));
  let hitDepth: number | undefined;
  if (selector.kind === "newestThroughHit" || selector.kind === "around") {
    const at = all.findIndex((message) => message.items.some((item) => item.id === selector.hit.itemId));
    if (at < 0) return { kind: "hitExpired", target: fakeTarget };
    hitDepth = all.length - at;
    if (selector.kind === "newestThroughHit") {
      if (hitDepth > query.messageLimit) {
        return { kind: "hitTooDeep", target: fakeTarget, limit: query.messageLimit };
      }
      taken = all.slice(at);
    } else {
      taken = all.slice(Math.max(0, at - 3), at + 4);
    }
  }
  const remainingOlder = taken.length > 0 && eligible.indexOf(taken[0]!) > 0;
  return {
    kind: "ok",
    target: fakeTarget,
    page: {
      pinId,
      asOf: { kind: "savedHistory", historyId: "history-1", event: asOf.toString() },
      messages: taken.map((message) => ({ items: message.items })),
      older:
        remainingOlder && taken[0] ? { kind: "more", from: taken[0].start.toString() } : { kind: "exhausted" },
      newer: { kind: "exhausted" },
      ...(selector.kind === "newestThroughHit" && hitDepth !== undefined ? { hitDepth } : {}),
      ...(selector.kind === "around" ? { hit: "unchanged" as const } : {}),
    },
  };
}

/** A literal `ok` page of the given items (grouped into messages) read as of `asOf`. */
export function okPageReply(input: {
  readonly asOf: bigint;
  readonly items: readonly RouterItem[];
  readonly olderFrom?: string;
  readonly pinId?: string;
}): GatewayPageReply {
  return {
    kind: "ok",
    target: fakeTarget,
    page: {
      pinId: input.pinId ?? `pin-${input.asOf}`,
      asOf: { kind: "savedHistory", historyId: "history-1", event: input.asOf.toString() },
      messages: messagesOf(input.items).map((message) => ({ items: message.items })),
      older: input.olderFrom !== undefined ? { kind: "more", from: input.olderFrom } : { kind: "exhausted" },
      newer: { kind: "exhausted" },
    },
  };
}

/** A page reader over fixed records that records every call it answers. */
export function fakeGatewayPages(
  records: readonly GatewayRecord[],
  options: {
    readonly asOf?: () => bigint | undefined;
    readonly beforeReply?: (call: FakePageCall, signal?: AbortSignal) => Promise<void> | void;
    readonly reply?: (call: FakePageCall) => GatewayPageReply | undefined;
  } = {},
): { readonly reader: GatewayPageReader; readonly calls: FakePageCall[] } {
  const calls: FakePageCall[] = [];
  const reader: GatewayPageReader = {
    async readPage(query: ReadPageQuery, signal?: AbortSignal): Promise<GatewayPageReply> {
      const call = { selector: query.selector, messageLimit: query.messageLimit };
      calls.push(call);
      await options.beforeReply?.(call, signal);
      const asOf = options.asOf?.();
      return (
        options.reply?.(call) ??
        pageReplyFromRecords(records, call, asOf !== undefined ? { asOf } : {})
      );
    },
  };
  return { reader, calls };
}
