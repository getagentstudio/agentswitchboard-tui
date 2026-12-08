import type { SessionMessageInfo } from "#opencode-client";
import type { GatewayPageResult } from "#gateway/transport/gateway-client";
import type { GatewayRecord } from "#gateway/transport/gateway-frames";
import { projectRouterItemsToOpenCodeMessages, stableMessageId } from "#app/session/item-mapping";

export interface GatewayPageReader {
  readPage(
    query: { readonly beforeSequence?: bigint; readonly limit: number },
    signal?: AbortSignal,
  ): Promise<GatewayPageResult>;
}

export interface MintedCursor {
  readonly token: string;
  readonly role: "published" | "continuation";
  readonly groupId: string;
  readonly cutSequence: bigint;
  readonly step: number;
  readonly beforeSequence: bigint;
  consumed: boolean;
}

export interface WholeMessagePage {
  readonly ok: true;
  readonly epoch: bigint;
  readonly asOfSequence: bigint;
  readonly messagesAsc: readonly SessionMessageInfo[];
  readonly hasMore: boolean;
  readonly oldestSequence?: bigint;
  readonly gatewayCalls: number;
}

export type WholeMessagePageResult =
  | WholeMessagePage
  | {
      readonly ok: false;
      readonly error: string;
      readonly gatewayCalls: number;
    };

export const DEFAULT_MAX_GATEWAY_PAGE_CALLS = 128;

/**
 * Tracks opaque per-group/cut/step cursors and retired groups (R22).
 */
export class CursorLedger {
  private readonly cursors = new Map<string, MintedCursor>();
  private readonly retiredGroupIds = new Set<string>();

  mint(input: Omit<MintedCursor, "token" | "consumed">): string {
    const token = `cur_${input.role}_${input.groupId}_c${input.cutSequence}_s${input.step}_b${input.beforeSequence}`;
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
 * Fetch item pages from the real local gateway until the resulting OpenCode messages
 * end on a whole assistant group boundary (R20, R21).
 */
export async function fetchWholeMessagePage(params: {
  readonly pageReader: GatewayPageReader;
  readonly defaultEpoch: bigint;
  readonly defaultAsOfSequence: bigint;
  readonly beforeSequence: bigint | undefined;
  readonly messageLimit: number;
  readonly signal: AbortSignal | undefined;
  readonly maxGatewayCalls?: number;
  readonly isStillLive?: () => boolean;
}): Promise<WholeMessagePageResult> {
  let cursorBefore = params.beforeSequence;
  let collectedRecords: GatewayRecord[] = [];
  let hasMore = false;
  let epoch = params.defaultEpoch;
  let asOfSequence = params.defaultAsOfSequence;
  let oldestSequence: bigint | undefined;
  let gatewayCalls = 0;

  // Pull item pages from the real gateway until we prove the whole-message boundary
  // (`projected.length > messageLimit` or history exhausted). Never return a partial
  // assistant message with HTTP 200 (R21 / F1).
  const maxGatewayCalls = params.maxGatewayCalls ?? DEFAULT_MAX_GATEWAY_PAGE_CALLS;
  for (let attempt = 0; attempt < maxGatewayCalls; attempt++) {
    gatewayCalls += 1;
    const requestLimit =
      attempt === 0 ? Math.min(64, Math.max(params.messageLimit * 3, 12)) : 64;
    const page = await params.pageReader.readPage(
      {
        ...(cursorBefore !== undefined ? { beforeSequence: cursorBefore } : {}),
        limit: requestLimit,
      },
      params.signal,
    );
    if (params.isStillLive && !params.isStillLive()) {
      return { ok: false, error: "Page load retired before body release", gatewayCalls };
    }
    epoch = page.epoch;
    asOfSequence = page.asOfSequence;
    collectedRecords = [...page.items, ...collectedRecords];
    hasMore = page.hasMore;
    oldestSequence = page.oldestSequence ?? undefined;

    const projected = projectGatewayRecordsToMessages(collectedRecords);
    if (!hasMore || oldestSequence === undefined) {
      // History exhausted: all groups are whole.
      return {
        ok: true,
        epoch,
        asOfSequence,
        messagesAsc: projected.slice(-params.messageLimit),
        hasMore: projected.length > params.messageLimit,
        oldestSequence:
          projected.length > params.messageLimit
            ? findOldestSequenceForSuffix(collectedRecords, projected.slice(-params.messageLimit))
            : undefined,
        gatewayCalls,
      };
    }

    // Check whether we have > messageLimit whole messages (guaranteeing the oldest kept
    // message is complete and not cut at `oldestSequence`).
    if (projected.length > params.messageLimit) {
      const suffix = projected.slice(-params.messageLimit);
      return {
        ok: true,
        epoch,
        asOfSequence,
        messagesAsc: suffix,
        hasMore: true,
        oldestSequence: findOldestSequenceForSuffix(collectedRecords, suffix) ?? oldestSequence,
        gatewayCalls,
      };
    }

    cursorBefore = oldestSequence;
  }

  // Fail closed when the oldest message boundary still cannot be proven within budget (R21).
  return {
    ok: false,
    error: "Whole message boundary could not be proven within gateway page budget",
    gatewayCalls,
  };
}

/**
 * Project Gateway `OrderedRecord`s (either Router v1-r4 `sessionItem` or legacy `itemStarted/Updated`)
 * into OpenCode `SessionMessageInfo` rows.
 */
export function projectGatewayRecordsToMessages(
  records: readonly GatewayRecord[],
): SessionMessageInfo[] {
  const routerItems = records.flatMap((record) =>
    record.event.kind === "sessionItem" ? [record.event.item] : [],
  );
  if (routerItems.length > 0) {
    return projectRouterItemsToOpenCodeMessages(routerItems);
  }

  // Fallback for legacy fixture records (used by PR #4 tests / simple notices).
  const byId = new Map<string, SessionMessageInfo>();
  for (const record of records) {
    const event = record.event;
    if (event.kind === "itemStarted" || event.kind === "itemUpdated") {
      if (event.item.text === undefined || event.item.text === null) continue;
      const id = stableMessageId(event.item.itemId);
      const created = 1_700_000_000_000;
      if (event.item.kind.kind === "userMessage") {
        byId.set(id, { id, type: "user", time: { created }, text: event.item.text });
      } else if (event.item.kind.kind === "agentMessage") {
        byId.set(id, {
          id,
          type: "assistant",
          agent: "switchboard",
          model: { id: "switchboard", providerID: "switchboard" },
          time: { created },
          content: [{ type: "text", text: event.item.text }],
        });
      } else {
        byId.set(id, {
          id,
          type: "synthetic",
          time: { created },
          text: event.item.text,
          description: event.item.text,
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

function findOldestSequenceForSuffix(
  records: readonly GatewayRecord[],
  suffix: readonly SessionMessageInfo[],
): bigint | undefined {
  const firstKeptId = suffix[0]?.id;
  if (!firstKeptId) return undefined;
  for (const record of records) {
    if (record.event.kind === "sessionItem") {
      const item = record.event.item;
      const msgId =
        item.body.kind === "assistant"
          ? stableMessageId(item.body.group.id)
          : stableMessageId(item.id);
      if (msgId === firstKeptId) return record.sequence;
    } else if (
      (record.event.kind === "itemStarted" || record.event.kind === "itemUpdated") &&
      stableMessageId(record.event.item.itemId) === firstKeptId
    ) {
      return record.sequence;
    }
  }
  return undefined;
}

export type OlderStepFetchResult =
  | {
      readonly ok: true;
      readonly messagesAsc: readonly SessionMessageInfo[];
      readonly hasMore: boolean;
      readonly oldestSequence?: bigint;
      readonly epoch: bigint;
      readonly gatewayCalls: number;
    }
  | {
      readonly ok: false;
      readonly retired: boolean;
      readonly error: string;
      readonly gatewayCalls: number;
    };

/**
 * Accumulate at least one unseen whole message (or reach history end) for an older-page step,
 * re-checking `isStillLive()` after every awaited gateway read so retired loads never mutate state (F3).
 */
export async function fetchUniqueOlderStep(params: {
  readonly pageReader: GatewayPageReader;
  readonly defaultEpoch: bigint;
  readonly defaultAsOfSequence: bigint;
  readonly beforeSequence: bigint;
  readonly messageLimit: number;
  readonly typeFilter?: string;
  readonly existingSeenIds: ReadonlySet<string>;
  readonly signal?: AbortSignal;
  readonly maxGatewayCalls?: number;
  readonly isStillLive: () => boolean;
}): Promise<OlderStepFetchResult> {
  let currentBefore: bigint | undefined = params.beforeSequence;
  let accumulated: SessionMessageInfo[] = [];
  let hasMore = false;
  let oldestSeq: bigint | undefined;
  let epoch = params.defaultEpoch;
  let gatewayCalls = 0;
  const localSeen = new Set(params.existingSeenIds);

  while (currentBefore !== undefined) {
    const fetched = await fetchWholeMessagePage({
      pageReader: params.pageReader,
      defaultEpoch: epoch,
      defaultAsOfSequence: params.defaultAsOfSequence,
      beforeSequence: currentBefore,
      messageLimit: params.messageLimit,
      signal: params.signal,
      maxGatewayCalls: params.maxGatewayCalls,
      isStillLive: params.isStillLive,
    });
    gatewayCalls += fetched.gatewayCalls;
    if (!params.isStillLive()) {
      return { ok: false, retired: true, error: "Older page load retired before body release", gatewayCalls };
    }
    if (!fetched.ok) {
      return { ok: false, retired: false, error: fetched.error, gatewayCalls };
    }
    epoch = fetched.epoch;
    const filtered = params.typeFilter
      ? fetched.messagesAsc.filter((msg) => msg.type === params.typeFilter)
      : fetched.messagesAsc;
    const fresh: SessionMessageInfo[] = [];
    for (const msg of filtered) {
      if (localSeen.has(msg.id)) continue;
      localSeen.add(msg.id);
      fresh.push(msg);
    }
    accumulated = [...fresh, ...accumulated];
    hasMore = fetched.hasMore;
    oldestSeq = fetched.oldestSequence;
    if (accumulated.length > 0 || !hasMore) break;
    currentBefore = oldestSeq;
  }

  return {
    ok: true,
    messagesAsc: accumulated,
    hasMore,
    oldestSequence: oldestSeq,
    epoch,
    gatewayCalls,
  };
}
