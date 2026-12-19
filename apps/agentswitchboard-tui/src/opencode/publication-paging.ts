import { sanitizeTerminalText } from "#app/session/terminal-text-sanitizer";
import type { SessionMessageInfo } from "#opencode-client";
import { decodeDecimalCursor } from "#gateway/contract/exact-u64";
import type { RouterItem } from "#gateway/contract/generated-contract";
import {
  PAGE_MAX_BYTES,
  type GatewayPageReply,
  type PageSelectorQuery,
  type ReadPageQuery,
} from "#gateway/transport/gateway-client-core";
import type { GatewayRecord } from "#gateway/transport/gateway-frames";
import {
  projectRouterItemsToOpenCodeMessages,
  stableMessageId,
  userRowId,
} from "#app/session/item-mapping";

/** Reads one page of whole messages from the local Gateway (`M14`). */
export interface GatewayPageReader {
  readPage(query: ReadPageQuery, signal?: AbortSignal): Promise<GatewayPageReply>;
}

/** Most whole messages one ordinary screen page may ask for (`R35`). */
export const ORDINARY_PAGE_MESSAGE_LIMIT = 200;
/** Most whole messages the one-shot search-open first response may hold (`A16`). */
export const SEARCH_OPEN_MESSAGE_LIMIT = 600;

export interface MintedCursor {
  readonly token: string;
  readonly role: "published" | "continuation";
  readonly groupId: string;
  readonly cutSequence: bigint;
  readonly step: number;
  readonly pinId: string;
  /** The exclusive place the next older page continues from. */
  readonly before: string;
  consumed: boolean;
}

/** One page of whole messages, mapped to OpenCode rows by the shim. */
export interface WholeMessagePage {
  readonly ok: true;
  readonly pinId: string;
  readonly cutSequence: bigint;
  readonly messagesAsc: readonly SessionMessageInfo[];
  /** The exclusive place older messages continue from, when there are any. */
  readonly olderFrom?: string;
  readonly hitDepth?: number;
  /** For a search-open page: the OpenCode message holding the hit's item. */
  readonly hitMessageId?: string;
  /** Each user row's Router item, by the row's OpenCode id (a fork cuts at the Router's id). */
  readonly routerItemIds: ReadonlyMap<string, string>;
  readonly gatewayCalls: number;
}

/** The OpenCode message an unchanged Router item lands in (assistant items join their group). */
export function messageIdForItem(item: RouterItem): string {
  return item.body.kind === "assistant" ? stableMessageId(item.body.group.id) : userRowId(item);
}

/**
 * The Router item behind each user row, by the row's OpenCode id. The row id is derived
 * (`stableMessageId`) or the sender's display alias (`userRowId`, R47), and neither can be turned
 * back into the item id, so it is kept as read.
 */
export function userRowRouterItemIds(items: readonly RouterItem[]): ReadonlyMap<string, string> {
  return new Map(
    items.flatMap((item) => (item.body.kind === "user" ? [[messageIdForItem(item), item.id] as const] : [])),
  );
}

export type PageRefusal =
  | "startAgain"
  | "messageTooLarge"
  | "hitTooDeep"
  | "hitExpired"
  | "retired";

export type WholeMessagePageResult =
  | WholeMessagePage
  | {
      readonly ok: false;
      readonly refusal: PageRefusal;
      readonly error: string;
      readonly gatewayCalls: number;
    };

/**
 * Tracks opaque per-group/cut/step cursors and retired groups (R22).
 */
export class CursorLedger {
  private readonly cursors = new Map<string, MintedCursor>();
  private readonly retiredGroupIds = new Set<string>();

  mint(input: Omit<MintedCursor, "token" | "consumed">): string {
    const token = `cur_${input.role}_${input.groupId}_c${input.cutSequence}_s${input.step}_b${input.before}`;
    this.cursors.set(token, { ...input, token, consumed: false });
    return token;
  }

  lookupActive(token: string): MintedCursor | undefined {
    const cursor = this.cursors.get(token);
    if (!cursor || cursor.consumed || this.retiredGroupIds.has(cursor.groupId)) {
      return undefined;
    }
    return cursor;
  }

  retireGroup(groupId: string): void {
    this.retiredGroupIds.add(groupId);
    for (const cursor of this.cursors.values()) {
      if (cursor.groupId === groupId) cursor.consumed = true;
    }
  }
}

/**
 * Ask the Gateway for one page of whole messages and map its unchanged Router items to
 * OpenCode rows. The Gateway assembled the messages; the shim never sees a cut message.
 */
export async function fetchWholeMessagePage(params: {
  readonly pageReader: GatewayPageReader;
  readonly selector: PageSelectorQuery;
  readonly messageLimit: number;
  readonly signal: AbortSignal | undefined;
  readonly isStillLive?: () => boolean;
}): Promise<WholeMessagePageResult> {
  const reply = await params.pageReader.readPage(
    { selector: params.selector, messageLimit: params.messageLimit, maxBytes: PAGE_MAX_BYTES },
    params.signal,
  );
  if (params.isStillLive && !params.isStillLive()) {
    return { ok: false, refusal: "retired", error: "Page load retired before body release", gatewayCalls: 1 };
  }
  switch (reply.kind) {
    case "ok": {
      const items = reply.page.messages.flatMap((message) => message.items);
      const selector = params.selector;
      const hitItem =
        selector.kind === "newestThroughHit"
          ? items.find((item) => item.id === selector.hit.itemId)
          : undefined;
      return {
        ...(hitItem ? { hitMessageId: messageIdForItem(hitItem) } : {}),
        ok: true,
        pinId: reply.page.pinId,
        cutSequence: decodeDecimalCursor(reply.page.asOf.event),
        messagesAsc: projectRouterItemsToOpenCodeMessages(items),
        routerItemIds: userRowRouterItemIds(items),
        ...(reply.page.older.kind === "more" ? { olderFrom: reply.page.older.from } : {}),
        ...(typeof reply.page.hitDepth === "number" ? { hitDepth: reply.page.hitDepth } : {}),
        gatewayCalls: 1,
      };
    }
    case "messageTooLarge":
      return {
        ok: false,
        refusal: "messageTooLarge",
        error: `Message of at least ${reply.neededBytes} bytes exceeds the ${reply.limitBytes}-byte page budget`,
        gatewayCalls: 1,
      };
    case "hitTooDeep":
      return {
        ok: false,
        refusal: "hitTooDeep",
        error: `Hit lies deeper than ${reply.limit} messages`,
        gatewayCalls: 1,
      };
    case "hitExpired":
      return { ok: false, refusal: "hitExpired", error: "Search hit expired", gatewayCalls: 1 };
    case "startAgain":
      return {
        ok: false,
        refusal: "startAgain",
        error: `Gateway asks for a fresh cut (${reply.reason})`,
        gatewayCalls: 1,
      };
  }
}

export type OlderStepFetchResult =
  | {
      readonly ok: true;
      readonly messagesAsc: readonly SessionMessageInfo[];
      readonly routerItemIds: ReadonlyMap<string, string>;
      readonly olderFrom?: string;
      readonly gatewayCalls: number;
    }
  | {
      readonly ok: false;
      readonly retired: boolean;
      readonly refusal: PageRefusal;
      readonly error: string;
      readonly gatewayCalls: number;
    };

/**
 * Read older pages under one pin until at least one unseen message (matching the type filter)
 * arrives or the history ends, re-checking `isStillLive()` after every awaited read so a
 * retired load never mutates state (F3).
 */
export async function fetchUniqueOlderStep(params: {
  readonly pageReader: GatewayPageReader;
  readonly pinId: string;
  readonly before: string;
  readonly messageLimit: number;
  readonly typeFilter?: string;
  readonly existingSeenIds: ReadonlySet<string>;
  readonly signal?: AbortSignal;
  readonly isStillLive: () => boolean;
}): Promise<OlderStepFetchResult> {
  let before: string | undefined = params.before;
  let accumulated: SessionMessageInfo[] = [];
  const routerItemIds = new Map<string, string>();
  let olderFrom: string | undefined;
  let gatewayCalls = 0;
  const localSeen = new Set(params.existingSeenIds);

  while (before !== undefined) {
    const fetched = await fetchWholeMessagePage({
      pageReader: params.pageReader,
      selector: { kind: "olderThan", pinId: params.pinId, before },
      messageLimit: params.messageLimit,
      signal: params.signal,
      isStillLive: params.isStillLive,
    });
    gatewayCalls += fetched.gatewayCalls;
    if (!params.isStillLive()) {
      return {
        ok: false,
        retired: true,
        refusal: "retired",
        error: "Older page load retired before body release",
        gatewayCalls,
      };
    }
    if (!fetched.ok) {
      return { ok: false, retired: false, refusal: fetched.refusal, error: fetched.error, gatewayCalls };
    }
    const fresh = fetched.messagesAsc.filter(
      (msg) => (!params.typeFilter || msg.type === params.typeFilter) && !localSeen.has(msg.id),
    );
    for (const msg of fresh) {
      localSeen.add(msg.id);
      const routerItemId = fetched.routerItemIds.get(msg.id);
      if (routerItemId !== undefined) routerItemIds.set(msg.id, routerItemId);
    }
    accumulated = [...fresh, ...accumulated];
    olderFrom = fetched.olderFrom;
    if (accumulated.length > 0) break;
    before = olderFrom;
  }

  return {
    ok: true,
    messagesAsc: accumulated,
    routerItemIds,
    ...(olderFrom !== undefined ? { olderFrom } : {}),
    gatewayCalls,
  };
}

/**
 * Project Gateway `OrderedRecord`s (either Router v1-r4 `sessionItem` or legacy
 * `itemStarted/Updated`) into OpenCode `SessionMessageInfo` rows.
 */
export function projectGatewayRecordsToMessages(
  records: readonly GatewayRecord[],
): SessionMessageInfo[] {
  const routerItems: RouterItem[] = records.flatMap((record) =>
    record.event.kind === "sessionItem" ? [record.event.item] : [],
  );
  if (routerItems.length > 0) {
    return projectRouterItemsToOpenCodeMessages(routerItems);
  }

  // Fallback for legacy fixture records (simple notices).
  const byId = new Map<string, SessionMessageInfo>();
  for (const record of records) {
    const event = record.event;
    if (event.kind === "itemStarted" || event.kind === "itemUpdated") {
      if (event.item.text === undefined || event.item.text === null) continue;
      const id = stableMessageId(event.item.itemId);
      const text = sanitizeTerminalText(event.item.text);
      const created = 1_700_000_000_000;
      if (event.item.kind.kind === "userMessage") {
        byId.set(id, { id, type: "user", time: { created }, text });
      } else if (event.item.kind.kind === "agentMessage") {
        byId.set(id, {
          id,
          type: "assistant",
          agent: "switchboard",
          model: { id: "switchboard", providerID: "switchboard" },
          time: { created },
          content: [{ type: "text", text }],
        });
      } else {
        byId.set(id, {
          id,
          type: "synthetic",
          time: { created },
          text,
          description: text,
        });
      }
    } else if (event.kind === "itemCompleted") {
      const id = stableMessageId(event.itemId);
      const existing = byId.get(id);
      if (existing?.type === "assistant") {
        byId.set(id, {
          ...existing,
          time: { ...existing.time, completed: existing.time.created },
          finish: "stop",
        });
      }
    }
  }
  return [...byId.values()];
}
