import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { portableSha256Hex } from "#app/session/portable-sha256-digest";

test("UTF-8 digest matches node:crypto on FIPS vectors, multi-block and seeded inputs", (): void => {
  const inputs = [
    "",
    "abc",
    "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
    "abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu",
    "你好🐚e\u0301",
    "x".repeat(8193),
  ];
  let seed = 0x1b2;
  for (let n = 0; n < 512; n++) {
    let value = "";
    for (let i = 0; i < n; i++) {
      seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
      value += String.fromCharCode(seed >>> 16);
    }
    inputs.push(value);
  }
  for (const text of inputs)
    expect(portableSha256Hex(text)).toBe(createHash("sha256").update(text).digest("hex"));
});
