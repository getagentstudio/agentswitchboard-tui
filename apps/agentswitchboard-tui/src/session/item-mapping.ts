import { sanitizeTerminalText } from "#app/session/terminal-text-sanitizer";
import type { SessionMessageInfo } from "#opencode-client";
import type { RouterItem } from "#gateway/contract/generated-contract";
import { isHiddenSessionMetadataItem } from "#app/session/session-metadata-filter";
import { decodeDecimalCursor } from "#gateway/contract/exact-u64";
import {
  assertNever,
  formatBoundedText,
  mapPlanPart,
  mapToolPart,
  NO_OUTPUT_FALLBACK,
  stableMessageId,
  type SyntheticMessage,
} from "#app/session/tool-item-mapping";

export { NO_OUTPUT_FALLBACK, stableMessageId };

const defaultModel = { id: "switchboard", providerID: "switchboard" } as const;
const defaultAgent = "switchboard";
const MAX_OPENCODE_EPOCH_MS = 8_640_000_000_000_000;

function toOpenCodeTimestampMs(firstSeenAtMs: number): number {
  if (!Number.isFinite(firstSeenAtMs) || firstSeenAtMs < 0) return 0;
  return Math.min(Math.trunc(firstSeenAtMs), MAX_OPENCODE_EPOCH_MS);
}

type RouterUsageReading = Extract<
  Extract<RouterItem["body"], { readonly kind: "session" }>["body"],
  { readonly kind: "usage" }
>["reading"];

type AssistantMessage = Extract<SessionMessageInfo, { readonly type: "assistant" }>;
type AssistantPart = AssistantMessage["content"][number];

interface MutableTokens {
  input: number;
  output: number;
  reasoning: number;
  cache: { read: number; write: number };
}

function applyUsageReading(
  target: AssistantMessage,
  reading: RouterUsageReading,
): AssistantMessage {
  const tokens: MutableTokens = {
    input: target.tokens?.input ?? 0,
    output: target.tokens?.output ?? 0,
    reasoning: target.tokens?.reasoning ?? 0,
    cache: {
      read: target.tokens?.cache.read ?? 0,
      write: target.tokens?.cache.write ?? 0,
    },
  };
  let cost = target.cost;

  if (reading.amount.kind === "count") {
    const count = Number(decodeDecimalCursor(reading.amount.value));
    switch (reading.metric.kind) {
      case "inputTokens":
        tokens.input = count;
        break;
      case "outputTokens":
        tokens.output = count;
        break;
      case "reasoningTokens":
        tokens.reasoning = count;
        break;
      case "cacheReadTokens":
        tokens.cache.read = count;
        break;
      case "cacheWriteTokens":
        tokens.cache.write = count;
        break;
      case "contextUsed":
      case "cost":
      case "other":
        break;
      default:
        assertNever(reading.metric);
    }
  } else if (reading.metric.kind === "cost") {
    const parsed = Number(reading.amount.amount);
    if (Number.isFinite(parsed)) cost = parsed;
  }

  return {
    ...target,
    tokens,
    ...(cost !== undefined ? { cost } : {}),
  };
}

/**
 * The row id a user item shows under (R47): the sending screen's row id, which the Router keeps
 * as the message's display alias, so the row is the same on every screen and replay; else the
 * id derived from the Router's item. The alias only names the row: every read, command and
 * search hit still names the Router's item id (`routerItemId`).
 */
export function userRowId(item: RouterItem): string {
  if (item.body.kind !== "user") return stableMessageId(item.id);
  const alias = item.body.body.displayAlias;
  return typeof alias === "string" && alias.length > 0 ? alias : stableMessageId(item.id);
}

interface ProjectedAssistantGroup {
  readonly id: string;
  readonly order: bigint;
  created: number;
  parts: AssistantPart[];
  partIndices: Map<string, number>;
  syntheticNotes: SyntheticMessage[];
  usageReadings: RouterUsageReading[];
  completed: boolean;
}

/**
 * Project an ordered list of Router v1-r5 `Item` records into OpenCode `521ceac`
 * `SessionMessageInfo` rows, grouping assistant items by `group.id` into whole
 * assistant messages (R3, R21, R29).
 */
export function projectRouterItemsToOpenCodeMessages(
  items: readonly RouterItem[],
): SessionMessageInfo[] {
  const sorted = [...items].sort((left, right) => {
    const leftOrder = decodeDecimalCursor(left.order);
    const rightOrder = decodeDecimalCursor(right.order);
    if (leftOrder < rightOrder) return -1;
    if (leftOrder > rightOrder) return 1;
    return left.id.localeCompare(right.id);
  });

  type Slot =
    | { readonly kind: "message"; message: SessionMessageInfo }
    | { readonly kind: "assistantGroup"; readonly group: ProjectedAssistantGroup };

  const slots: Slot[] = [];
  const groupsById = new Map<string, ProjectedAssistantGroup>();
  const messageSlotById = new Map<string, number>();

  for (const item of sorted) {
    const created = toOpenCodeTimestampMs(item.firstSeenAtMs);
    const body = item.body;
    switch (body.kind) {
      case "user": {
        const id = userRowId(item);
        const msg: SessionMessageInfo = {
          id,
          type: "user",
          time: { created },
          text: formatBoundedText(body.body.text),
        };
        const existing = messageSlotById.get(id);
        if (existing !== undefined) {
          slots[existing] = { kind: "message", message: msg };
        } else {
          messageSlotById.set(id, slots.length);
          slots.push({ kind: "message", message: msg });
        }
        break;
      }
      case "assistant": {
        const groupId = stableMessageId(body.group.id);
        let group = groupsById.get(groupId);
        if (!group) {
          group = {
            id: groupId,
            order: decodeDecimalCursor(body.group.order),
            created,
            parts: [],
            partIndices: new Map(),
            syntheticNotes: [],
            usageReadings: [],
            completed: true,
          };
          groupsById.set(groupId, group);
          slots.push({ kind: "assistantGroup", group });
        }
        let part: AssistantPart;
        let notes: readonly SyntheticMessage[] = [];
        switch (body.body.kind) {
          case "message":
            part = { type: "text", text: formatBoundedText(body.body.text) };
            break;
          case "thinking":
            part = {
              type: "reasoning",
              text: formatBoundedText(body.body.text),
              time: { created, completed: created },
            };
            break;
          case "toolCall": {
            const mapped = mapToolPart(item.id, created, body.body.call);
            part = mapped.part;
            notes = mapped.syntheticNotes;
            if (body.body.call.state.kind === "pending" || body.body.call.state.kind === "running") {
              group.completed = false;
            }
            break;
          }
          case "plan":
            part = mapPlanPart(item.id, created, body.body.entries);
            break;
          case "other":
            part = {
              type: "text",
              text: sanitizeTerminalText(body.body.text
                ? `[${body.body.sourceKind}] ${body.body.text}`
                : `[${body.body.sourceKind}]`),
            };
            break;
          default:
            assertNever(body.body);
        }
        const partIdx = group.partIndices.get(item.id);
        if (partIdx !== undefined) {
          group.parts[partIdx] = part;
        } else {
          group.partIndices.set(item.id, group.parts.length);
          group.parts.push(part);
        }
        for (const note of notes) group.syntheticNotes.push(note);
        break;
      }
      case "session": {
        if (isHiddenSessionMetadataItem(body)) break;
        const sessionBody = body.body;
        switch (sessionBody.kind) {
          case "usage": {
            // Attach usage reading to the most recent assistant group if present.
            for (let index = slots.length - 1; index >= 0; index--) {
              const slot = slots[index];
              if (!slot) continue;
              if (slot.kind === "assistantGroup") {
                slot.group.usageReadings.push(sessionBody.reading);
                break;
              }
            }
            break;
          }
          case "notice":
          case "settingChange":
          case "oversizedNotice":
          case "other": {
            const id = stableMessageId(item.id);
            const text =
              sessionBody.kind === "notice"
                ? sessionBody.text
                : sessionBody.kind === "settingChange"
                  ? sessionBody.text
                  : sessionBody.kind === "oversizedNotice"
                    ? `Item omitted (${sessionBody.originalKind}, ${sessionBody.fullBytes} bytes)`
                    : sessionBody.text ?? sessionBody.sourceKind;
            const description =
              sessionBody.kind === "settingChange"
                ? "Setting changed"
                : sessionBody.kind === "other"
                  ? sessionBody.sourceKind
                  : text;
            const msg: SyntheticMessage = {
              id,
              type: "synthetic",
              time: { created },
              text: sanitizeTerminalText(text),
              description: sanitizeTerminalText(description),
            };
            const existing = messageSlotById.get(id);
            if (existing !== undefined) {
              slots[existing] = { kind: "message", message: msg };
            } else {
              messageSlotById.set(id, slots.length);
              slots.push({ kind: "message", message: msg });
            }
            break;
          }
          default:
            assertNever(sessionBody);
        }
        break;
      }
      default:
        assertNever(body);
    }
  }

  const output: SessionMessageInfo[] = [];
  for (const slot of slots) {
    if (slot.kind === "message") {
      output.push(slot.message);
      continue;
    }
    const { group } = slot;
    let assistant: AssistantMessage = {
      id: group.id,
      type: "assistant",
      agent: defaultAgent,
      model: defaultModel,
      time: {
        created: group.created,
        ...(group.completed ? { completed: group.created } : {}),
      },
      content: group.parts,
      ...(group.completed ? { finish: "stop" } : {}),
    };
    for (const reading of group.usageReadings) {
      assistant = applyUsageReading(assistant, reading);
    }
    output.push(assistant);
    for (const note of group.syntheticNotes) {
      output.push(note);
    }
  }
  return output;
}
