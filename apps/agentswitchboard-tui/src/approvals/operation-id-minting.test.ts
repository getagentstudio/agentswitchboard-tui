import { describe, expect, test } from "bun:test";
import { mintOperationId } from "#app/approvals/operation-id-minting";

const canonicalV7 = /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

describe("a decision's operation id (approvals/R2)", () => {
  test("is a canonical lowercase UUIDv7 whose first 48 bits are the clock's milliseconds", () => {
    // Arrange: random bytes with every bit set, so the version and variant must be forced.
    const ones = new Uint8Array(10).fill(0xff);

    // Act
    const minted = mintOperationId(1_796_691_000_123, ones);

    // Assert: 1_796_691_000_123 ms = 0x01a2_5320_fb3b (2^40 + 0xa2 * 2^32 + 0x5320fb3b).
    expect(minted).toMatch(canonicalV7);
    expect(minted).toBe("01a25320-fb3b-7fff-bfff-ffffffffffff");
    expect(Number.parseInt(minted.replaceAll("-", "").slice(0, 12), 16)).toBe(1_796_691_000_123);
  });

  test("keeps the version and variant with all-zero random bytes, and two mints differ", () => {
    // Act
    const zeros = mintOperationId(0, new Uint8Array(10));
    const first = mintOperationId(1_796_691_000_000);
    const second = mintOperationId(1_796_691_000_000);

    // Assert
    expect(zeros).toBe("00000000-0000-7000-8000-000000000000");
    expect(first).toMatch(canonicalV7);
    expect(second).toMatch(canonicalV7);
    expect(first).not.toBe(second);
  });

  test("refuses a clock reading that is not a whole millisecond time or too few random bytes", () => {
    expect(() => mintOperationId(-1)).toThrow();
    expect(() => mintOperationId(1.5)).toThrow();
    expect(() => mintOperationId(Number.MAX_SAFE_INTEGER + 1)).toThrow();
    expect(() => mintOperationId(0, new Uint8Array(9))).toThrow();
  });
});
