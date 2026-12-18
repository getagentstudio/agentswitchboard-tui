import type { SessionSizeBounds } from "#gateway/contract/generated-contract";
import { COMMAND_INLINE_MAX_BYTES, COMMAND_REQUEST_MAX_BYTES } from "#app/driving/command-request-builders";
export type AgentSizeBounds = typeof SessionSizeBounds.Type;
export const EFFECTIVE_RAW_ATTACHMENT_CEILING_BYTES = 3_000_000;
export const DEFAULT_UNMEASURED_SIZE_BOUNDS: AgentSizeBounds = {
  maxPromptBytes: COMMAND_INLINE_MAX_BYTES,
  maxAttachmentBytes: 0,
  maxParts: 8,
  allowedMediaTypes: [],
  measured: false,
};
const supported = new Set(["image/png", "image/jpeg", "image/webp", "image/gif", "application/pdf"]);
export function checkAttachmentType(mediaType: string, bounds: AgentSizeBounds): void {
  if (!supported.has(mediaType) || !bounds.allowedMediaTypes.includes(mediaType))
    throw new Error("Unsupported attachment type: " + mediaType);
}
export function checkPromptAgainstSizeBounds(
  input: { encodedBytes: number; partCount: number; attachmentBytes: number },
  bounds: AgentSizeBounds = DEFAULT_UNMEASURED_SIZE_BOUNDS,
): string | undefined {
  if (input.partCount > bounds.maxParts) return "Too many prompt parts (maximum " + bounds.maxParts + ")";
  const ceiling = Math.min(bounds.maxAttachmentBytes, EFFECTIVE_RAW_ATTACHMENT_CEILING_BYTES);
  if (input.attachmentBytes > ceiling) return "Attachments exceed the " + ceiling + " byte limit";
  const limit = Math.min(bounds.maxPromptBytes, COMMAND_REQUEST_MAX_BYTES);
  if (input.encodedBytes > limit) return "The prompt exceeds the " + limit + " byte limit. Nothing was sent.";
  return undefined;
}
