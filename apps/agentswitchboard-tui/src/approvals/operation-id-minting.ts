import { legacySystemEntropyPort } from "#app/launch/legacy-runtime-defaults";
/**
 * A canonical lowercase UUIDv7 for one decision attempt (`approvals/R2`): 48 bits of the
 * screen's clock in milliseconds, then version 7, then random bits under the RFC 9562 variant.
 * The clock is the launch's one clock, passed in.
 */
export function mintOperationId(nowMs: number, random: Uint8Array = legacySystemEntropyPort().randomBytes(10)): string {
  if (!Number.isSafeInteger(nowMs) || nowMs < 0) throw new Error("An operation id needs a whole millisecond time");
  if (random.length < 10) throw new Error("An operation id needs 10 random bytes");
  const bytes = new Uint8Array(16);
  let time = nowMs;
  for (let index = 5; index >= 0; index -= 1) {
    bytes[index] = time % 256;
    time = Math.floor(time / 256);
  }
  bytes.set(random.subarray(0, 10), 6);
  bytes[6] = 0x70 | ((bytes[6] ?? 0) & 0x0f);
  bytes[8] = 0x80 | ((bytes[8] ?? 0) & 0x3f);
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}
