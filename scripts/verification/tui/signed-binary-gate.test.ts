import { expect, test } from "bun:test";
import { tmpdir } from "node:os";
import {
  assertFixtureModeRefused,
  assertReleaseFeatureTreeClean,
  resolveOrBuildBinaries,
  verifyReleaseGatewayProvenance,
} from "./signed-binary-gate.ts";
import { parseReliabilityArgs } from "./reliability-journey-oracles.ts";

test("gateway feature tree needs actual gateway evidence and no fixture or staged features", () => {
  const clean = 'agentstudio-gateway v0.1.0\n└── tokio feature "default"';
  expect(() => assertReleaseFeatureTreeClean(clean)).not.toThrow();
  for (const empty of ["", "   ", "gateway-build staged=none", "staged=none"]) {
    expect(() => assertReleaseFeatureTreeClean(empty)).toThrow();
  }
  for (const feature of [
    "fixture-gateway",
    "fixture-broker",
    "staged-authority",
    "staged-peer-pin",
    "staged-bearer-file",
    "staged-future",
  ]) {
    expect(() =>
      assertReleaseFeatureTreeClean(
        clean + '\n└── gateway feature "' + feature + '"\ngateway-build staged=none',
      ),
    ).toThrow();
  }
});

test("the active probe rejects an unrelated nonzero exit even with a clean tree and correct digest", async () => {
  const path = "/usr/bin/false";
  const sha256 = new Bun.CryptoHasher("sha256")
    .update(await Bun.file(path).arrayBuffer())
    .digest("hex");
  const options = {
    workDir: tmpdir(),
    cargoTreeOutput: "agentstudio-gateway v0.1.0",
    noSign: true,
  };
  await expect(verifyReleaseGatewayProvenance({ path, sha256 }, options)).rejects.toThrow(
    "Missing fixture refusal reason",
  );
  await expect(
    verifyReleaseGatewayProvenance({ path, sha256: "0".repeat(64) }, options),
  ).rejects.toThrow("Executable digest changed");
});

test("fixture refusal requires the release diagnostic, normal nonzero exit and no socket", () => {
  const refused = {
    exitCode: 1,
    stdout: "",
    stderr: "Error: fixture-socket requires a fixture-gateway build",
    socketBound: false,
  };
  expect(() => assertFixtureModeRefused(refused)).not.toThrow();
  expect(() =>
    assertFixtureModeRefused({ ...refused, stdout: refused.stderr, stderr: "" }),
  ).not.toThrow();
  for (const fault of [
    { exitCode: 0 },
    { exitCode: null },
    { stderr: "crash" },
    { socketBound: true },
  ]) {
    expect(() => assertFixtureModeRefused({ ...refused, ...fault })).toThrow();
  }
});

test("supplied fixture binaries cannot become release evidence", async () => {
  const path = "/bin/sh";
  const hash = new Bun.CryptoHasher("sha256")
    .update(await Bun.file(path).arrayBuffer())
    .digest("hex");
  const options = parseReliabilityArgs([
    "--mode",
    "j5",
    "--no-sign",
    "--app",
    path,
    "--app-sha256",
    hash,
    "--gateway",
    path,
    "--gateway-sha256",
    hash,
  ]);
  const result = await resolveOrBuildBinaries(options, import.meta.dir);
  expect(result.gateway).toMatchObject({
    buildProfile: "fixture-gateway",
    releaseQualified: false,
  });
});
