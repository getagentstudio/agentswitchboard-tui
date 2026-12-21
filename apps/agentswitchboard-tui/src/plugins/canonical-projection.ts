import { portableSha256Hex } from "../session/portable-sha256-digest.ts";

/**
 * Known OpenCode 521ceac SessionMessage types. Any unknown message type or
 * assistant content part fails closed (R53: unknown part -> no witness).
 */
const KNOWN_MESSAGE_TYPES = new Set([
  "user",
  "assistant",
  "synthetic",
  "system",
  "skill",
  "shell",
  "compaction",
  "idle",
  "agent-switched",
  "model-switched",
  "location-switched",
]);

const KNOWN_ASSISTANT_PART_TYPES = new Set(["text", "reasoning", "tool"]);

export interface OwnedSessionSnapshot {
  readonly messages: readonly unknown[];
  readonly more: boolean;
  readonly status: unknown;
  readonly pending: readonly unknown[];
  readonly sessionInfo: {
    readonly id: string;
    readonly title: string;
    readonly revert: unknown;
  } | null;
  readonly permissions: readonly unknown[];
  readonly forms: readonly unknown[];
}

export type ProjectionCaptureResult =
  | {
      readonly ok: true;
      readonly snapshot: OwnedSessionSnapshot;
      readonly canonical: string;
      readonly digest: string;
      readonly duplicateIds: boolean;
    }
  | {
      readonly ok: false;
      readonly reason: string;
    };

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/**
 * Normalize a message the same way OpenCode 521ceac's Solid store transforms it
 * (e.g. stripping inline file/media URIs from tool content while preserving
 * non-media fields, R53). Returns an error string on any unknown message or part type.
 */
function normalizeMessage(raw: unknown): { readonly ok: true; readonly value: unknown } | { readonly ok: false; readonly reason: string } {
  if (!isRecord(raw) || typeof raw.type !== "string" || !KNOWN_MESSAGE_TYPES.has(raw.type)) {
    return {
      ok: false,
      reason: `Unknown message type in store: ${isRecord(raw) ? String(raw.type) : typeof raw}`,
    };
  }
  if (raw.type === "assistant" && Array.isArray(raw.content)) {
    const normalizedParts: unknown[] = [];
    for (const part of raw.content) {
      if (!isRecord(part) || typeof part.type !== "string" || !KNOWN_ASSISTANT_PART_TYPES.has(part.type)) {
        return {
          ok: false,
          reason: `Unknown assistant part type in store: ${isRecord(part) ? String(part.type) : typeof part}`,
        };
      }
      if (part.type === "tool" && isRecord(part.state) && Array.isArray(part.state.content)) {
        // OpenCode's Solid store strips inline binary/file media content from tool output
        // and restores it lazily (client/src/solid/data.ts:178-207). Compare the post-transform form.
        const transformedContent = part.state.content.map((entry: unknown) => {
          if (isRecord(entry) && entry.type === "file") {
            return {
              type: "file",
              mime: typeof entry.mime === "string" ? entry.mime : "",
              name: typeof entry.name === "string" ? entry.name : "",
              omittedInlineMedia: true,
            };
          }
          return entry;
        });
        normalizedParts.push({
          ...part,
          state: {
            ...part.state,
            content: transformedContent,
          },
        });
      } else {
        normalizedParts.push(part);
      }
    }
    return { ok: true, value: { ...raw, content: normalizedParts } };
  }
  return { ok: true, value: raw };
}

/**
 * Stable canonical JSON serializer sorting object keys lexicographically while
 * strictly preserving array order (so reversed or extra rows always change the digest).
 */
export function canonicalJson(value: unknown): string {
  return JSON.stringify(value, (_key, entry: unknown) => {
    if (isRecord(entry)) {
      const sorted: Record<string, unknown> = {};
      for (const key of Object.keys(entry).sort((a, b) => a.localeCompare(b))) {
        const fieldValue = entry[key];
        if (fieldValue !== undefined) sorted[key] = fieldValue;
      }
      return sorted;
    }
    return entry;
  });
}

export function sha256Hex(text: string): string {
  return portableSha256Hex(text);
}

/**
 * Compute the complete owned projection digest (R53) in ACTUAL array order.
 * Fails closed (`ok: false`) if any message or assistant content part has an unknown kind.
 */
export function computeOwnedProjection(input: OwnedSessionSnapshot): ProjectionCaptureResult {
  const normalizedMessages: unknown[] = [];
  const seenIds = new Set<string>();
  let duplicateIds = false;

  for (const raw of input.messages) {
    const normalized = normalizeMessage(raw);
    if (!normalized.ok) return normalized;
    if (isRecord(raw) && typeof raw.id === "string") {
      if (seenIds.has(raw.id)) duplicateIds = true;
      seenIds.add(raw.id);
    }
    normalizedMessages.push(normalized.value);
  }

  const snapshot: OwnedSessionSnapshot = {
    messages: normalizedMessages,
    more: Boolean(input.more),
    status: input.status ?? "idle",
    pending: input.pending ?? [],
    sessionInfo: input.sessionInfo
      ? {
          id: input.sessionInfo.id,
          title: input.sessionInfo.title,
          revert: input.sessionInfo.revert ?? null,
        }
      : null,
    permissions: input.permissions ?? [],
    forms: input.forms ?? [],
  };

  const canonical = canonicalJson(snapshot);
  return {
    ok: true,
    snapshot,
    canonical,
    digest: sha256Hex(canonical),
    duplicateIds,
  };
}

/**
 * Read the complete owned projection directly from an OpenCode `data` store (R53).
 */
export function readStoreOwnedProjection(
  data: {
    readonly session: {
      readonly get?: (id: string) => { readonly id: string; readonly title: string; readonly revert?: unknown } | undefined;
      readonly message: {
        readonly list: (id: string) => readonly unknown[];
        readonly more: (id: string) => boolean;
      };
      readonly status: (id: string) => unknown;
      readonly pending: { readonly list: (id: string) => readonly unknown[] };
      readonly permission?: { readonly list: (id: string) => readonly unknown[] };
      readonly form?: { readonly list: (id: string) => readonly unknown[] };
    };
  },
  sessionId: string,
): ProjectionCaptureResult {
  const info = data.session.get?.(sessionId);
  return computeOwnedProjection({
    messages: data.session.message.list(sessionId),
    more: data.session.message.more(sessionId),
    status: data.session.status(sessionId),
    pending: data.session.pending.list(sessionId),
    sessionInfo: info
      ? { id: info.id, title: info.title, revert: info.revert ?? null }
      : null,
    permissions: data.session.permission?.list(sessionId) ?? [],
    forms: data.session.form?.list(sessionId) ?? [],
  });
}
