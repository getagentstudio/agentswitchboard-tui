import { expect, test } from "bun:test";
import {
  assertValidTestdriveReceipt,
  parseTestdriveArgs,
  type BinaryEvidence,
} from "./stage-signed-tui-testdrive.ts";

test("help requires no output and verify-only never selects a build", (): void => {
  expect(parseTestdriveArgs(["--help"])).toEqual({ kind: "help" });
  expect(parseTestdriveArgs(["--out", "/tmp/stage"])).toEqual({ kind: "build", out: "/tmp/stage" });
  expect(parseTestdriveArgs(["--verify-only", "--out", "/tmp/stage"])).toEqual({
    kind: "verify",
    out: "/tmp/stage",
  });
});

test("missing, ambiguous and relative output paths are refused", (): void => {
  for (const args of [
    [],
    ["--out"],
    ["--verify-only"],
    ["--out", "relative"],
    ["--out", "/tmp/one", "--out", "/tmp/two"],
    ["--out", "/tmp/one", "--no-sign"],
  ]) {
    expect((): void => {
      parseTestdriveArgs(args);
    }).toThrow();
  }
});

function binary(name: string): BinaryEvidence {
  return {
    path: `/tmp/stage/bin/${name}`,
    sha256: "a".repeat(64),
    cdhash: "b".repeat(40),
    bytes: 1_572_864,
    identifier: `dev.shravansunder.${name}`,
    entitlements: [],
  };
}

const receipt = {
  commitSha: "c".repeat(40),
  stagedAt: "2026-12-20T00:00:00.000Z",
  launchHint: "/tmp/stage/bin/agstui",
  binaries: ["agentstudio-gateway", "agentstudio-daemon", "agstui-ui", "agstui"].map(binary),
  fixtureRefusalPassed: true,
};

test("receipt requires four distinct binaries and a successful refusal", (): void => {
  assertValidTestdriveReceipt(receipt);
  const missing = receipt.binaries.slice(1);
  expect((): void => assertValidTestdriveReceipt({ ...receipt, binaries: missing })).toThrow();
  expect((): void =>
    assertValidTestdriveReceipt({
      ...receipt,
      binaries: [...missing, binary("agstui")],
    }),
  ).toThrow();
  expect((): void => assertValidTestdriveReceipt({ ...receipt, fixtureRefusalPassed: false })).toThrow();
});

test("receipt rejects entitlements, oversized launcher and invalid signing or digest evidence", (): void => {
  for (const change of [
    { entitlements: ["com.apple.security.cs.allow-jit"] },
    { bytes: 1_572_865 },
    { identifier: "wrong" },
    { cdhash: "" },
    { sha256: "00" },
    { path: "agstui" },
  ]) {
    const binaries = [...receipt.binaries.slice(0, 3), { ...binary("agstui"), ...change }];
    expect((): void => assertValidTestdriveReceipt({ ...receipt, binaries })).toThrow();
  }
});
