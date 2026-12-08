import type { SessionMessageInfo } from "#opencode-client";
import type { RouterItem } from "#gateway/contract/generated-contract";
import { decodeDecimalCursor } from "#gateway/contract/exact-u64";

export const NO_OUTPUT_FALLBACK = "No output reported.";

const defaultModel = { id: "switchboard", providerID: "switchboard" } as const;
const defaultAgent = "switchboard";

function assertNever(value: never): never {
  throw new Error(`Unhandled Router item variant: ${JSON.stringify(value)}`);
}

const MAX_OPENCODE_EPOCH_MS = 8_640_000_000_000_000;

function toOpenCodeTimestampMs(firstSeenAtMs: number): number {
  if (!Number.isFinite(firstSeenAtMs) || firstSeenAtMs < 0) return 0;
  return Math.min(Math.trunc(firstSeenAtMs), MAX_OPENCODE_EPOCH_MS);
}

/**
 * Derive one stable OpenCode message ID from a Router item/group ID (R29).
 * Screen-created `msg_*` IDs keep their exact name everywhere.
 */
export function stableMessageId(sourceId: string): string {
  return sourceId.startsWith("msg_") ? sourceId : `msg_${sourceId}`;
}

type BoundedText =
  | { readonly cut: false; readonly text: string }
  | { readonly cut: true; readonly fullBytes: string; readonly text: string };

function formatBoundedText(value: BoundedText): string {
  return value.cut ? `${value.text}\n[truncated; ${value.fullBytes} bytes total]` : value.text;
}

type RouterAssistantBody = Extract<RouterItem["body"], { readonly kind: "assistant" }>["body"];
type RouterToolCall = Extract<RouterAssistantBody, { readonly kind: "toolCall" }>["call"];
type RouterFileChange = Extract<
  RouterToolCall["action"],
  { readonly kind: "fileChange" }
>["changes"][number];
type RouterPlanEntry = Extract<RouterAssistantBody, { readonly kind: "plan" }>["entries"][number];
type RouterUsageReading = Extract<
  Extract<RouterItem["body"], { readonly kind: "session" }>["body"],
  { readonly kind: "usage" }
>["reading"];

type AssistantMessage = Extract<SessionMessageInfo, { readonly type: "assistant" }>;
type AssistantPart = AssistantMessage["content"][number];
type AssistantToolPart = Extract<AssistantPart, { readonly type: "tool" }>;
type SyntheticMessage = Extract<SessionMessageInfo, { readonly type: "synthetic" }>;

interface PatchFileEntry {
  readonly type: "add" | "update" | "delete" | "move";
  readonly relativePath: string;
  readonly filePath: string;
  readonly patch: string;
  readonly additions: number;
  readonly deletions: number;
  readonly movePath?: string;
}

function countPatchLines(patch: string): { readonly additions: number; readonly deletions: number } {
  let additions = 0;
  let deletions = 0;
  for (const line of patch.split("\n")) {
    if (line.startsWith("+") && !line.startsWith("+++")) additions++;
    else if (line.startsWith("-") && !line.startsWith("---")) deletions++;
  }
  return { additions, deletions };
}

function buildUnifiedDiffFromTexts(
  path: string,
  oldText: string | null | undefined,
  newText: string,
): { readonly patch: string; readonly additions: number; readonly deletions: number } {
  const oldLines = oldText === null || oldText === undefined || oldText.length === 0 ? [] : oldText.split("\n");
  const newLines = newText.length === 0 ? [] : newText.split("\n");
  const header = `--- a/${path}\n+++ b/${path}\n@@ -1,${oldLines.length} +1,${newLines.length} @@`;
  const body = [
    ...oldLines.map((line) => `-${line}`),
    ...newLines.map((line) => `+${line}`),
  ].join("\n");
  return {
    patch: body.length > 0 ? `${header}\n${body}\n` : `${header}\n`,
    additions: newLines.length,
    deletions: oldLines.length,
  };
}

function mapFileChange(
  change: RouterFileChange,
  itemId: string,
  index: number,
  created: number,
): { readonly file: PatchFileEntry; readonly syntheticNote?: SyntheticMessage } {
  const path = change.path.text;
  let type: PatchFileEntry["type"];
  let movePath: string | undefined;
  switch (change.change.kind) {
    case "added":
      type = "add";
      break;
    case "changed":
      type = "update";
      break;
    case "removed":
      type = "delete";
      break;
    case "moved":
      type = "move";
      movePath = path;
      break;
    default:
      assertNever(change.change);
  }
  const relativePath = change.change.kind === "moved" ? change.change.from : path;
  const filePath = relativePath;

  const diff = change.diff;
  if (diff === null || diff === undefined) {
    const note = `Diff not reported for ${path}`;
    return {
      file: {
        type,
        relativePath,
        filePath,
        patch: "",
        additions: 0,
        deletions: 0,
        ...(movePath ? { movePath } : {}),
      },
      syntheticNote: {
        id: stableMessageId(`${itemId}_diffnote_${index}`),
        type: "synthetic",
        time: { created },
        text: note,
        description: note,
      },
    };
  }
  switch (diff.kind) {
    case "unifiedPatch": {
      const counts = countPatchLines(diff.patch);
      return {
        file: {
          type,
          relativePath,
          filePath,
          patch: diff.patch,
          additions: counts.additions,
          deletions: counts.deletions,
          ...(movePath ? { movePath } : {}),
        },
      };
    }
    case "texts": {
      const built = buildUnifiedDiffFromTexts(path, diff.old, diff.new);
      return {
        file: {
          type,
          relativePath,
          filePath,
          patch: built.patch,
          additions: built.additions,
          deletions: built.deletions,
          ...(movePath ? { movePath } : {}),
        },
      };
    }
    case "cut": {
      const note = `Diff for ${path} was cut at ${diff.bytes} bytes`;
      return {
        file: {
          type,
          relativePath,
          filePath,
          patch: "",
          additions: 0,
          deletions: 0,
          ...(movePath ? { movePath } : {}),
        },
        syntheticNote: {
          id: stableMessageId(`${itemId}_diffnote_${index}`),
          type: "synthetic",
          time: { created },
          text: note,
          description: note,
        },
      };
    }
    default:
      return assertNever(diff);
  }
}

type JsonValue = string | number | boolean | null | JsonObject | JsonArray;
interface JsonObject {
  [key: string]: JsonValue;
}
type JsonArray = JsonValue[];

function toJsonValue(value: unknown): JsonValue {
  if (
    value === null ||
    typeof value === "string" ||
    typeof value === "number" ||
    typeof value === "boolean"
  ) {
    return value;
  }
  if (typeof value === "bigint") {
    return value.toString();
  }
  if (Array.isArray(value)) {
    return value.map(toJsonValue);
  }
  if (typeof value === "object") {
    const out: JsonObject = {};
    for (const [key, entry] of Object.entries(value)) {
      if (entry !== undefined) {
        out[key] = toJsonValue(entry);
      }
    }
    return out;
  }
  return String(value);
}

function toJsonObject(value: unknown): JsonObject {
  if (typeof value === "object" && value !== null && !Array.isArray(value)) {
    const out: JsonObject = {};
    for (const [key, entry] of Object.entries(value)) {
      if (entry !== undefined) {
        out[key] = toJsonValue(entry);
      }
    }
    return out;
  }
  return { value: toJsonValue(value) };
}

interface MappedToolAction {
  readonly name: string;
  readonly input: JsonObject;
  readonly metadata?: JsonObject;
  readonly syntheticNotes: readonly SyntheticMessage[];
}

function mapToolAction(
  call: RouterToolCall,
  itemId: string,
  created: number,
): MappedToolAction {
  const action = call.action;
  switch (action.kind) {
    case "shell":
      return {
        name: "shell",
        input: {
          command: formatBoundedText(action.command),
          ...(action.folder ? { workdir: formatBoundedText(action.folder) } : {}),
        },
        syntheticNotes: [],
      };
    case "fileChange": {
      const files: PatchFileEntry[] = [];
      const syntheticNotes: SyntheticMessage[] = [];
      for (let i = 0; i < action.changes.length; i++) {
        const change = action.changes[i];
        if (!change) continue;
        const mapped = mapFileChange(change, itemId, i, created);
        files.push(mapped.file);
        if (mapped.syntheticNote) syntheticNotes.push(mapped.syntheticNote);
      }
      const patchText = files
        .map((file) => file.patch)
        .filter((patch) => patch.length > 0)
        .join("\n");
      return {
        name: "patch",
        input: { patchText },
        metadata: toJsonObject({
          files,
          ...(action.omittedChanges ? { omittedChanges: action.omittedChanges } : {}),
        }),
        syntheticNotes,
      };
    }
    case "fileRead":
      return {
        name: "read",
        input: {
          path: action.path,
          ...(action.lines
            ? { offset: action.lines.firstLine, limit: action.lines.lineCount }
            : {}),
        },
        syntheticNotes: [],
      };
    case "search":
      switch (action.over) {
        case "fileContents": {
          const firstPath = call.locations[0]?.path.text;
          return {
            name: "grep",
            input: {
              pattern: action.query,
              ...(firstPath ? { path: firstPath } : {}),
            },
            syntheticNotes: [],
          };
        }
        case "fileNames":
          return {
            name: "glob",
            input: { pattern: action.query },
            syntheticNotes: [],
          };
        case "web":
          return {
            name: "websearch",
            input: { query: action.query },
            syntheticNotes: [],
          };
        default:
          return assertNever(action.over);
      }
    case "fetch":
      return {
        name: "webfetch",
        input: { url: action.url },
        syntheticNotes: [],
      };
    case "subAgent":
      return {
        name: "subagent",
        input: {
          description: action.description ?? "Sub-agent",
          agent: "subagent",
          prompt: action.description ?? "",
        },
        metadata: action.child
          ? { sessionID: action.child.sessionId, machineID: action.child.machineId }
          : undefined,
        syntheticNotes: [],
      };
    case "other": {
      const name = call.sourceName?.text ?? "tool";
      let input: JsonObject = {};
      let metadata: JsonObject | undefined;
      switch (action.input.kind) {
        case "notReported":
          input = {};
          break;
        case "tooLarge":
          input = {};
          metadata = { inputTooLargeBytes: action.input.bytes };
          break;
        case "value":
          input = toJsonObject(action.input.value);
          break;
        default:
          assertNever(action.input);
      }
      return { name, input, metadata, syntheticNotes: [] };
    }
    case "notReported":
      return {
        name: call.sourceName?.text ?? "tool",
        input: {},
        syntheticNotes: [],
      };
    default:
      return assertNever(action);
  }
}

function buildCompletedContent(
  call: RouterToolCall,
  output: BoundedText | null | undefined,
  exitCode: number | null | undefined,
): [{ type: "text"; text: string }, ...{ type: "text"; text: string }[]] {
  const lines: string[] = [];
  if (output !== null && output !== undefined) {
    const formatted = formatBoundedText(output);
    if (formatted.length > 0) lines.push(formatted);
  }
  if (call.action.kind === "shell" && exitCode !== null && exitCode !== undefined) {
    lines.push(`Exit code: ${exitCode}`);
  }
  const text = lines.length > 0 ? lines.join("\n") : NO_OUTPUT_FALLBACK;
  return [{ type: "text", text }];
}

function mapToolPart(
  itemId: string,
  created: number,
  call: RouterToolCall,
): { readonly part: AssistantToolPart; readonly syntheticNotes: readonly SyntheticMessage[] } {
  const mappedAction = mapToolAction(call, itemId, created);
  const metadata = mappedAction.metadata;
  const state = call.state;

  let toolState: AssistantToolPart["state"];
  let time: AssistantToolPart["time"] = { created };

  switch (state.kind) {
    case "pending":
      toolState = {
        status: "streaming",
        input: JSON.stringify(mappedAction.input),
      };
      break;
    case "running":
      toolState = {
        status: "running",
        input: mappedAction.input,
        metadata: {
          ...(metadata ?? {}),
          ...(state.outputSoFar ? { output: formatBoundedText(state.outputSoFar) } : {}),
        },
      };
      time = { created, ran: created };
      break;
    case "completed":
      toolState = {
        status: "completed",
        input: mappedAction.input,
        content: buildCompletedContent(call, state.output, state.exitCode),
        ...(metadata ? { metadata } : {}),
      };
      time = { created, ran: created, completed: created };
      break;
    case "failed": {
      const parts: string[] = [];
      if (state.message) parts.push(formatBoundedText(state.message));
      if (state.exitCode !== null && state.exitCode !== undefined) {
        parts.push(`Exit code: ${state.exitCode}`);
      }
      const message = parts.length > 0 ? parts.join(" ") : "Tool failed";
      const content: [{ type: "text"; text: string }] | undefined =
        state.output && formatBoundedText(state.output).length > 0
          ? [{ type: "text", text: formatBoundedText(state.output) }]
          : undefined;
      toolState = {
        status: "error",
        input: mappedAction.input,
        error: { type: "tool_failed", message },
        ...(content ? { content } : {}),
        ...(metadata ? { metadata } : {}),
      };
      time = { created, ran: created, completed: created };
      break;
    }
    case "declined": {
      const message = state.message ? formatBoundedText(state.message) : "Tool declined";
      toolState = {
        status: "error",
        input: mappedAction.input,
        error: { type: "tool_declined", message },
        ...(metadata ? { metadata } : {}),
      };
      time = { created, ran: created, completed: created };
      break;
    }
    default:
      assertNever(state);
  }

  return {
    part: {
      type: "tool",
      id: itemId,
      name: mappedAction.name,
      state: toolState,
      time,
    },
    syntheticNotes: mappedAction.syntheticNotes,
  };
}

function mapPlanPart(
  itemId: string,
  created: number,
  entries: readonly RouterPlanEntry[],
): AssistantToolPart {
  const todos = entries.map((entry) => ({
    content: entry.text,
    status:
      entry.state === "inProgress"
        ? ("in_progress" as const)
        : entry.state === "completed"
          ? ("completed" as const)
          : ("pending" as const),
  }));
  const completedCount = todos.filter((todo) => todo.status === "completed").length;
  const active = todos.filter((todo) => todo.status === "in_progress").map((todo) => todo.content);
  const summary =
    todos.length === 0
      ? "Todos cleared"
      : `Todos updated: ${completedCount}/${todos.length} completed${active.length > 0 ? `. In progress: ${active.join(", ")}` : ""}`;
  return {
    type: "tool",
    id: itemId,
    name: "todowrite",
    state: {
      status: "completed",
      input: { todos },
      content: [{ type: "text", text: summary }],
    },
    time: { created, ran: created, completed: created },
  };
}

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
 * Project an ordered list of Router v1-r4 `Item` records into OpenCode `521ceac`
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
        const id = stableMessageId(item.id);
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
              text: body.body.text
                ? `[${body.body.sourceKind}] ${body.body.text}`
                : `[${body.body.sourceKind}]`,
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
        const sessionBody = body.body;
        switch (sessionBody.kind) {
          case "usage": {
            // Attach usage reading to the most recent assistant group if present.
            for (let index = slots.length - 1; index >= 0; index--) {
              const slot = slots[index]!;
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
              text,
              description,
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
