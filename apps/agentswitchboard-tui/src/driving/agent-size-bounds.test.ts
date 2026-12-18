import { test, expect } from "bun:test";
import {
  checkPromptAgainstSizeBounds,
  checkAttachmentType,
  DEFAULT_UNMEASURED_SIZE_BOUNDS,
} from "#app/driving/agent-size-bounds";
const bounds = {
  maxPromptBytes: 8_000_000,
  maxAttachmentBytes: 4_000_000,
  maxParts: 32,
  measured: false,
  allowedMediaTypes: ["image/png", "image/svg+xml", "image/avif", "application/x-sh"],
};
test("unmeasured defaults and hard aggregate caps apply before sending", () => {
  const at = { partCount: 8, encodedBytes: 384 * 1024, attachmentBytes: 0 };
  expect(checkPromptAgainstSizeBounds(at)).toBeUndefined();
  for (const key of Object.keys(at))
    expect(
      checkPromptAgainstSizeBounds({
        ...at,
        [key]: key === "encodedBytes" ? 384 * 1024 + 1 : key === "partCount" ? 9 : 1,
      }),
    ).toBeDefined();
  const full = { partCount: 32, encodedBytes: 4194304, attachmentBytes: 3000000 };
  expect(checkPromptAgainstSizeBounds(full, bounds)).toBeUndefined();
  for (const key of ["partCount", "encodedBytes", "attachmentBytes"] as const)
    expect(checkPromptAgainstSizeBounds({ ...full, [key]: full[key] + 1 }, bounds)).toBeDefined();
});
test("unsupported formats remain refused even when advertised", () => {
  for (const mime of ["image/avif", "image/svg+xml", "application/x-sh"])
    expect(() => checkAttachmentType(mime, bounds)).toThrow(mime);
  expect(() => checkAttachmentType("image/png", DEFAULT_UNMEASURED_SIZE_BOUNDS)).toThrow();
  expect(() => checkAttachmentType("image/png", bounds)).not.toThrow();
});
