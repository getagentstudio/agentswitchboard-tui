// SEC-22 compares native and compiled Bun under runtime and runtime,hard,kill.
// A new private directory receives a 0600 receipt.json after all four checks pass.
// The JSC loop can run in the interpreter, so inspect the signed entitlements separately.
import { deepStrictEqual } from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync, writeFileSync } from "node:fs";
import { isAbsolute, join } from "node:path";
import { cargoArgs } from "../cargo-command.ts";
import { findDeveloperIdHash, requireQualifiedSignature } from "./stage1-signing.ts";

function run(command: string, args: readonly string[], cwd?: string): string {
  const result = spawnSync(command, args, { encoding: "utf8", ...(cwd ? { cwd } : {}) });
  if (result.status !== 0) throw new Error(`${command} failed (${result.status}) ${result.stderr}`);
  return result.stdout;
}

function exerciseJit(): void {
  const fn = new Function("return 2 + 2") as () => number;
  if (fn() !== 4) throw new Error("Dynamic JIT failed");
  let total = 0;
  for (let i = 0; i < 2_000_000; i++) total += i % 2;
  if (total !== 1_000_000) throw new Error("Incorrect loop result");
  console.log("JSC loop complete");
}

const jitPlist = `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>com.apple.security.cs.allow-jit</key><true/></dict></plist>
`;

function verifyEntitlements(binary: string, kind: "native" | "bun"): Record<string, boolean> {
  const shown = spawnSync("codesign", ["-d", "--xml", "--entitlements", "-", binary], { encoding: "utf8" });
  if (shown.status !== 0 || /invalid entitlements blob/i.test(shown.stderr)) {
    throw new Error(`Cannot read signed entitlements for ${binary}: ${shown.stderr}`);
  }
  if (kind === "native" && shown.stdout.length === 0) return {};
  if (!shown.stdout.trim()) throw new Error(`Missing entitlements for ${binary}`);
  const converted = spawnSync("plutil", ["-convert", "json", "-o", "-", "-"], {
    input: shown.stdout,
    encoding: "utf8",
  });
  if (converted.status !== 0) throw new Error(`Invalid plist for ${binary}: ${converted.stderr}`);
  const expected: Record<string, boolean> = kind === "bun" ? { "com.apple.security.cs.allow-jit": true } : {};
  deepStrictEqual(JSON.parse(converted.stdout), expected, `Unexpected entitlements for ${binary}`);
  return expected;
}

function probe(output: string): void {
  if (!isAbsolute(output) || process.platform !== "darwin") throw new Error("Expected a new absolute directory on macOS");
  mkdirSync(output, { mode: 0o700 });
  const identity = findDeveloperIdHash();
  if (!identity) throw new Error("Developer ID unavailable");
  const plist = join(output, "jit.plist");
  writeFileSync(plist, jitPlist, { mode: 0o600 });
  run("cargo", cargoArgs(["build", "--locked", "-p", "agentstudio-router-broker", "--example", "sign_cdhash_manifest"]));
  const compiled = join(output, "compiled");
  run("bun", ["build", "--compile", import.meta.path, "--outfile", compiled], output);
  const observations = [];
  for (const kind of ["native", "bun"] as const) {
    for (const hard of [false, true]) {
      const binary = join(output, `${kind}-${hard ? "strict" : "runtime"}`);
      const identifier = `dev.shravansunder.test.sec22.${kind}`;
      copyFileSync(kind === "bun" ? compiled : "target/debug/examples/sign_cdhash_manifest", binary);
      const options = hard ? "runtime,hard,kill" : "runtime";
      const expected = hard ? "0x10300(hard,kill,runtime)" : "0x10000(runtime)";
      run("codesign", ["--force", "--sign", identity, "--identifier", identifier, "--options", options, "--timestamp=none",
        ...(kind === "bun" ? ["--entitlements", plist] : []), binary]);
      const proof = requireQualifiedSignature(binary, identifier);
      if (!proof.codesignDetails.includes(`flags=${expected}`)) throw new Error("Unexpected hardened runtime flags");
      const entitlements = verifyEntitlements(binary, kind);
      const stdout = run(binary, kind === "bun" ? ["--exercise-jsc"] : ["v0.1.0", "--check-tag"]);
      if (kind === "bun" && !stdout.includes("JSC loop complete")) throw new Error("Missing JSC witness");
      observations.push({ kind, options, expected, proof, entitlements, stdout, exit: 0 });
    }
  }
  writeFileSync(join(output, "receipt.json"), JSON.stringify({ observations }, null, 2), { flag: "wx", mode: 0o600 });
}

const [flag, output] = process.argv.slice(2);
if (flag === "--exercise-jsc") exerciseJit();
else if (flag === "--output" && output) probe(output);
else if (flag === "--help") console.log(`bun scripts/verification/tui/verify-p2-3a-sec22-probes.ts --output <new absolute directory>
On macOS, sign and run native and Bun binaries with runtime and runtime,hard,kill.
Verify empty native entitlements and only allow-jit for Bun. The JSC loop does not prove a JIT tier.
All four successful observations are written to receipt.json (0600) in the new directory.`);
else throw new Error("Expected --output <new absolute directory>");
