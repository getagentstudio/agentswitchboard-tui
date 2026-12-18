import type { SessionCapabilities } from "#gateway/contract/generated-contract";
import { Schema } from "#gateway/effect-runtime";
import {
  checkAttachmentType,
  checkPromptAgainstSizeBounds,
  DEFAULT_UNMEASURED_SIZE_BOUNDS,
  EFFECTIVE_RAW_ATTACHMENT_CEILING_BYTES,
} from "#app/driving/agent-size-bounds";

export type Capabilities = typeof SessionCapabilities.Type;
export const SAFE_CAPABILITY_NAME = /^[a-zA-Z0-9][a-zA-Z0-9._:/-]{0,63}$/;
const forbidden = new Set([
  "shell",
  "terminal",
  "btw",
  "worktrees",
  "cd",
  "connect",
  "mcps",
  "pair",
  "web",
  "reload",
  "restart",
  "update",
  "plugin",
  "plugins",
  "compact",
  "export",
  "undo",
  "redo",
  "revert",
  "stats",
  "diff",
  "delete",
]);
export function safeCommand(name: string): boolean {
  return SAFE_CAPABILITY_NAME.test(name) && !forbidden.has(name.toLowerCase());
}
export type PromptPart =
  | { readonly kind: "text"; readonly text: string }
  | { readonly kind: "skill"; readonly name: string }
  | { readonly kind: "fileRef"; readonly path: string; readonly startLine?: number; readonly endLine?: number }
  | { readonly kind: "inlineAttachment"; readonly name: string; readonly mediaType: string; readonly data: string };

const readFile = Schema.decodeUnknownSync(
  Schema.Struct({ uri: Schema.String, name: Schema.optionalKey(Schema.String) }),
);
const readSkill = Schema.decodeUnknownSync(Schema.Struct({ id: Schema.String }));
interface Body {
  readonly text: string;
  readonly agents?: readonly { readonly name: string }[];
  readonly skills?: readonly unknown[];
  readonly files?: readonly unknown[];
}
export interface ValidatedParts {
  readonly parts: readonly PromptPart[];
  readonly attachmentBytes: number;
}

function remoteFile(uri: string, cwd: string): PromptPart {
  // Inspect the raw path before URL parsing can erase dot segments.
  if (/\p{Cc}/u.test(uri)) throw new Error("Invalid remote file reference");
  const match = /^file:\/\/(?:localhost)?(\/[^?#]*)(?:\?([^#]*))?$/iu.exec(uri);
  if (!match?.[1] || !cwd.startsWith("/") || /[\0\\]/u.test(cwd) || cwd.split("/").includes(".."))
    throw new Error("Invalid remote file reference");
  const path = decodeURIComponent(match[1]);
  const prefix = cwd.replace(/\/+$/u, "") + "/";
  const relative = path.slice(prefix.length);
  if (
    !path.startsWith(prefix) ||
    /[\0\\]/u.test(path) ||
    relative.split("/").some((s) => !s || s === "." || s === "..")
  )
    throw new Error("File must be inside the remote working directory");
  const query = new URLSearchParams(match[2]);
  for (const key of query.keys()) if (key !== "start" && key !== "end") throw new Error("Unknown file range");
  const line = (key: string): number | undefined => {
    const values = query.getAll(key);
    if (!values.length) return undefined;
    const value = values[0] ?? "";
    if (values.length !== 1 || !/^[1-9]\d*$/.test(value) || !Number.isSafeInteger(Number(value)))
      throw new Error("Invalid line number");
    return Number(value);
  };
  const startLine = line("start"),
    endLine = line("end");
  if (endLine !== undefined && (startLine === undefined || endLine < startLine)) throw new Error("Invalid file range");
  return { kind: "fileRef", path: relative, ...(startLine ? { startLine } : {}), ...(endLine ? { endLine } : {}) };
}

export function validatePromptParts(body: Body, cap?: Capabilities): ValidatedParts {
  if (body.agents?.some((a) => a.name !== "switchboard")) throw new Error("Only @switchboard is available here");
  const parts: PromptPart[] = [{ kind: "text", text: body.text }];
  const bounds = cap?.sizeBounds ?? DEFAULT_UNMEASURED_SIZE_BOUNDS;
  const partCount = 1 + (body.skills?.length ?? 0) + (body.files?.length ?? 0);
  if (partCount > bounds.maxParts) throw new Error("Too many prompt parts");
  let attachmentBytes = 0;
  for (const raw of body.skills ?? []) {
    let id: string;
    try {
      ({ id } = readSkill(raw));
    } catch {
      throw new Error("Invalid skill reference");
    }
    if (
      !cap?.supportsStructuredStaging ||
      !cap.supportsSkills ||
      !SAFE_CAPABILITY_NAME.test(id) ||
      !cap.skills.includes(id)
    )
      throw new Error("Skill unavailable on the remote agent");
    parts.push({ kind: "skill", name: id });
  }
  for (const raw of body.files ?? []) {
    let file: ReturnType<typeof readFile>;
    try {
      file = readFile(raw);
    } catch {
      throw new Error("Invalid attachment reference");
    }
    const { uri, name } = file;
    if (!cap?.supportsStructuredStaging || !cap.supportsAttachments)
      throw new Error("Attachments unavailable on the remote agent");
    if (/^file:/i.test(uri)) {
      if (!cap.supportsFileSearch) throw new Error("Remote file search unavailable");
      parts.push(remoteFile(uri, cap.remoteWorkingDirectory));
      continue;
    }
    const match = /^data:([^;,]+);base64,([A-Za-z0-9+/]+={0,2})$/.exec(uri);
    const mime = match?.[1],
      data = match?.[2];
    if (!mime || !data || data.length % 4 !== 0) throw new Error("Expected a base64 attachment");
    checkAttachmentType(mime, bounds);
    if (data.length > 4 * Math.ceil(EFFECTIVE_RAW_ATTACHMENT_CEILING_BYTES / 3))
      throw new Error("Attachment exceeds the raw byte limit");
    const bytes = Buffer.from(data, "base64");
    if (bytes.toString("base64") !== data) throw new Error("Invalid base64 attachment");
    attachmentBytes += bytes.length;
    if (attachmentBytes > Math.min(bounds.maxAttachmentBytes, EFFECTIVE_RAW_ATTACHMENT_CEILING_BYTES))
      throw new Error("Attachments exceed the raw byte limit");
    const filename = name?.split(/[\\/]/).at(-1) || "attachment";
    if (/\p{Cc}/u.test(filename)) throw new Error("Invalid attachment name");
    parts.push({ kind: "inlineAttachment", name: filename, mediaType: mime, data });
  }
  const reason = checkPromptAgainstSizeBounds({ partCount: parts.length, attachmentBytes, encodedBytes: 0 }, bounds);
  if (reason) throw new Error(reason);
  return { parts, attachmentBytes };
}

export function formatPromptDisplayText(parts: readonly PromptPart[]): string {
  const text = parts.map((part) => (part.kind === "text" ? part.text : "")).join("");
  const labels = parts.flatMap((part): string[] => {
    switch (part.kind) {
      case "text":
        return [];
      case "skill":
        return ["[skill:" + part.name + "]"];
      case "fileRef":
        return ["[file:" + part.path + "]"];
      case "inlineAttachment":
        return ["[attachment:" + part.name + "]"];
    }
  });
  return [text, ...labels].filter(Boolean).join("\n");
}
