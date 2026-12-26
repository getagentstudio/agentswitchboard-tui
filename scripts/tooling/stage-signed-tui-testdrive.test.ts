import { expect, test } from "bun:test";
import { mkdtempSync, rmdirSync, unlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { verifyDigest } from "../verification/tui/fixture-terminal.ts";
import { digest, stockDigest } from "./build-opentui-novideo";
import { checkArchive, checkBinaryNoVideoSymbols } from "./verify-release-licenses";
import {
  assertValidTestdriveReceipt,
  parseTestdriveArgs,
  validateOpenTuiDir,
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
    sha512: "a".repeat(128),
    cdhash: "b".repeat(40),
    bytes: 1_572_864,
    identifier: `dev.shravansunder.${name}`,
    entitlements: [],
  };
}

test("a staged binary's evidence is what the shared digest check reads", async (): Promise<void> => {
  const directory = mkdtempSync(join(tmpdir(), "testdrive-digest-"));
  const path = join(directory, "agstui");
  try {
    writeFileSync(path, "signed build");
    const staged = { ...binary("agstui"), path, sha512: digest(path) };
    await verifyDigest(staged);
    writeFileSync(path, "another build");
    await expect(verifyDigest(staged)).rejects.toThrow("Executable digest changed");
  } finally {
    unlinkSync(path);
    rmdirSync(directory);
  }
});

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
    { sha512: "00" },
    { path: "agstui" },
  ]) {
    const binaries = [...receipt.binaries.slice(0, 3), { ...binary("agstui"), ...change }];
    expect((): void => assertValidTestdriveReceipt({ ...receipt, binaries })).toThrow();
  }
});

test("staging validates an absolute OpenTUI directory before building", (): void => {
  for (const path of [undefined, "", "relative"]) {
    expect(() => validateOpenTuiDir(path)).toThrow("absolute OPENTUI_LIB_DIR");
  }
  const dir = mkdtempSync(join(tmpdir(), "opentui-"));
  const archive = join(dir, "libopentui.a");
  writeFileSync(archive, "unverified archive");
  try {
    expect(() => validateOpenTuiDir(dir)).toThrow("opentui-novideo-receipt.json");
    expect(() =>
      validateOpenTuiDir(dir, (path: string): void => {
        expect(path).toBe(dir);
        checkArchive(stockDigest, "video-shim.o", "_otv_open");
      }),
    ).toThrow("L3 stock archive");
    const checkPath = (path: string): void => {
      expect(path).toBe(dir);
    };
    expect(validateOpenTuiDir(dir, checkPath)).toBe(dir);
  } finally {
    unlinkSync(archive);
    rmdirSync(dir);
  }
});

test("the UI binary must retain the real shim and exclude video symbols", (): void => {
  checkBinaryNoVideoSymbols("00000001 t _otv_open\n");
  checkBinaryNoVideoSymbols("_otv_open");
  for (const symbols of ["", "_otv_open_extra", "_other", "_otv_open\n_avcodec_open2"]) {
    expect((): void => checkBinaryNoVideoSymbols(symbols)).toThrow("L4 final binary video symbols");
  }
});
