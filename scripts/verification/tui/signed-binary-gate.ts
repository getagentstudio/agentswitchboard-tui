import { spawnSync } from "node:child_process";
import { copyFileSync, realpathSync } from "node:fs";
import { join } from "node:path";
import { executable, must, verifyDigest, type Executable } from "./fixture-terminal.ts";
import type { ReliabilityOptions } from "./reliability-journey-oracles.ts";

function command(program: string, ...args: string[]): string {
  const result = spawnSync(program, args, { encoding: "utf8" });
  must(result.status === 0, [program, ...args, "failed", result.error, result.stderr, result.stdout].join(" "));
  return result.stdout + result.stderr;
}

function requireQualifiedSignature(path: string): string {
  command("codesign", "--verify", "--strict", path);
  const details = command("codesign", "-dv", path);
  must(/^TeamIdentifier=974QD84WVC$/m.test(details), "Unexpected signing team for " + path);
  return details.trim();
}

async function resolveBinary(
  name: "agstui" | "agentstudio-gateway",
  supplied: Executable | undefined,
  workDir: string,
  noSign: boolean,
) {
  let binary: Executable;
  if (supplied) {
    binary = executable(supplied.path, supplied.sha256);
  } else {
    must(!noSign || process.platform !== "darwin", "Supply prebuilt binaries for unqualified runs on macOS");
    const path = join(realpathSync(workDir), name);
    if (name === "agstui") {
      command("bun", "apps/agentswitchboard-tui/build.ts", path);
    } else {
      command("cargo", "gc", "build", "-p", name);
      copyFileSync(join("target/debug", name), path);
    }
    if (!noSign) command("scripts/tooling/cargo_debug_signing_runner.sh", "--sign-only", path);
    const digest = new Bun.CryptoHasher("sha256");
    for await (const chunk of Bun.file(path).stream()) digest.update(chunk);
    binary = executable(path, digest.digest("hex"));
  }
  await verifyDigest(binary);
  const signature = noSign ? "UNQUALIFIED RUN" : requireQualifiedSignature(binary.path);
  return { ...binary, signature };
}

export async function resolveOrBuildBinaries(options: ReliabilityOptions, workDir: string) {
  const app = await resolveBinary("agstui", options.app, workDir, options.noSign);
  const needsGateway = options.mode === "j5" || options.mode === "all" || (options.mode === "j6" && !options.live);
  const gateway = needsGateway || options.gateway
    ? await resolveBinary("agentstudio-gateway", options.gateway, workDir, options.noSign)
    : undefined;
  return { app, gateway, qualifiedSigned: !options.noSign };
}
