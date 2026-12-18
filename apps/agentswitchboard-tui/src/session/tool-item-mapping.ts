import { sanitizeTerminalText, sanitizeCommandText } from "#app/session/terminal-text-sanitizer";
import type { SessionMessageInfo } from "#opencode-client";
import type { RouterItem } from "#gateway/contract/generated-contract";

export const NO_OUTPUT_FALLBACK = "No output reported.";

export function assertNever(value: never): never {
  throw new Error(`Unhandled Router item variant: ${JSON.stringify(value)}`);
}

/**
 * Derive one stable OpenCode message ID from a Router item/group ID (R29).
 * Screen-created `msg_*` IDs keep their exact name everywhere.
 */
export function stableMessageId(sourceId: string): string {
  return sourceId.startsWith("msg_") ? sourceId : `msg_${sourceId}`;
}

export type BoundedText =
  | { readonly cut: false; readonly text: string }
  | { readonly cut: true; readonly fullBytes: string; readonly text: string };

export function formatBoundedText(value: BoundedText): string {
  return sanitizeTerminalText(value.cut ? `${value.text}\n[truncated; ${value.fullBytes} bytes total]` : value.text);
}

type RouterAssistantBody = Extract<RouterItem["body"], { readonly kind: "assistant" }>["body"];
export type RouterToolCall = Extract<RouterAssistantBody, { readonly kind: "toolCall" }>["call"];
type RouterFileChange = Extract<
  RouterToolCall["action"],
  { readonly kind: "fileChange" }
>["changes"][number];
export type RouterPlanEntry = Extract<
  RouterAssistantBody,
  { readonly kind: "plan" }
>["entries"][number];

type AssistantMessage = Extract<SessionMessageInfo, { readonly type: "assistant" }>;
type AssistantPart = AssistantMessage["content"][number];
export type AssistantToolPart = Extract<AssistantPart, { readonly type: "tool" }>;
export type SyntheticMessage = Extract<SessionMessageInfo, { readonly type: "synthetic" }>;

interface PatchFileEntry {
  readonly type: "add" | "update" | "delete" | "move";
  readonly relativePath: string;
  readonly filePath: string;
  readonly patch: string;
  readonly additions: number;
  readonly deletions: number;
  readonly movePath?: string;
}

type JsonValue = string | number | boolean | null | JsonObject | JsonArray;
interface JsonObject {
  [key: string]: JsonValue;
}
type JsonArray = JsonValue[];

interface MappedToolAction {
  readonly name: string;
  readonly input: JsonObject;
  readonly metadata?: JsonObject;
  readonly syntheticNotes: readonly SyntheticMessage[];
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
  const oldLines =
    oldText === null || oldText === undefined || oldText.length === 0 ? [] : oldText.split("\n");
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

function toJsonValue(value: unknown): JsonValue {
  if (typeof value === "string") return sanitizeTerminalText(value);
  if (
    value === null ||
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
        Object.defineProperty(out, sanitizeTerminalText(key), { value: toJsonValue(entry), enumerable: true, configurable: true });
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
        Object.defineProperty(out, sanitizeTerminalText(key), { value: toJsonValue(entry), enumerable: true, configurable: true });
      }
    }
    return out;
  }
  return { value: toJsonValue(value) };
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
          command: sanitizeCommandText(formatBoundedText(action.command)),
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

export function mapToolPart(
  itemId: string,
  created: number,
  call: RouterToolCall,
): { readonly part: AssistantToolPart; readonly syntheticNotes: readonly SyntheticMessage[] } {
  const mappedAction = mapToolAction(call, itemId, created);
  const input = toJsonObject(mappedAction.input);
  const metadata = mappedAction.metadata && toJsonObject(mappedAction.metadata);
  const state = call.state;

  let toolState: AssistantToolPart["state"];
  let time: AssistantToolPart["time"] = { created };

  switch (state.kind) {
    case "pending":
      toolState = {
        status: "streaming",
        input: sanitizeTerminalText(JSON.stringify(input)),
      };
      break;
    case "running":
      toolState = {
        status: "running",
        input,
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
        input,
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
        input,
        error: { type: "tool_failed", message: sanitizeTerminalText(message) },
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
        input,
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
      name: sanitizeTerminalText(mappedAction.name, { singleLine: true }),
      state: toolState,
      time,
    },
    syntheticNotes: mappedAction.syntheticNotes.map((note) => ({
      ...note,
      text: sanitizeTerminalText(note.text),
      ...(note.description === undefined ? {} : { description: sanitizeTerminalText(note.description) }),
    })),
  };
}

export function mapPlanPart(
  itemId: string,
  created: number,
  entries: readonly RouterPlanEntry[],
): AssistantToolPart {
  const todos = entries.map((entry) => ({
    content: sanitizeTerminalText(entry.text),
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
      content: [{ type: "text", text: sanitizeTerminalText(summary) }],
    },
    time: { created, ran: created, completed: created },
  };
}
