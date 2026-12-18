// Host-only. Both signatures use freshly copied binaries in a new private directory.
import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync, writeFileSync } from "node:fs";
import { isAbsolute, join } from "node:path";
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

function probe(output: string): void {
  if (!isAbsolute(output) || process.platform !== "darwin") throw new Error("Expected a new absolute directory on macOS");
  mkdirSync(output, { mode: 0o700 });
  const identity = findDeveloperIdHash();
  if (!identity) throw new Error("Developer ID unavailable");
  const plist = join(output, "jit.plist");
  writeFileSync(plist, '<plist version="1.0"><dict><key>com.apple.security.cs.allow-jit</key><true/></dict></plist>', { mode: 0o600 });
  run("cargo", ["gc", "build", "--locked", "-p", "agentstudio-router-broker", "--example", "sign_cdhash_manifest"]);
  const compiled = join(output, "compiled");
  run("bun", ["build", "--compile", import.meta.path, "--outfile", compiled], output);
  const observations = [];
  for (const kind of ["native", "bun"]) {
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
      const stdout = run(binary, kind === "bun" ? ["--exercise-jsc"] : ["v0.1.0", "--check-tag"]);
      if (kind === "bun" && !stdout.includes("JSC loop complete")) throw new Error("Missing JSC witness");
      observations.push({ kind, options, expected, proof, stdout, exit: 0 });
    }
  }
  writeFileSync(join(output, "receipt.json"), JSON.stringify({ observations }, null, 2), { flag: "wx", mode: 0o600 });
}

const [flag, output] = process.argv.slice(2);
if (flag === "--exercise-jsc") exerciseJit();
else if (flag === "--output" && output) probe(output);
else if (flag === "--help") console.log("bun scripts/verification/tui/verify-p2-3a-sec22-probes.ts --output <new absolute directory>");
else throw new Error("Expected --output <new absolute directory>");
