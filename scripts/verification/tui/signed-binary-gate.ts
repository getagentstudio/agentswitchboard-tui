import { findDeveloperIdHash, signBinary, requireQualifiedSignature } from "./stage1-signing.ts";
import { cargoArgs } from "../cargo-command.ts";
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
    const identity = noSign ? undefined : findDeveloperIdHash();
    if (!noSign) must(identity !== undefined, "Developer ID signing identity unavailable");
    if (name === "agstui") {
      command(
        "bun",
        "apps/agentswitchboard-tui/build.ts",
        path,
        "--mode",
        "stage1",
        ...(identity ? ["--sign-dylib-identity", identity] : []),
      );
    } else {
      command("cargo", ...cargoArgs(["build", "-p", name, "--features", "fixture-gateway", "--locked"]));
      copyFileSync(join("target/debug", name), path);
    }
    signBinary(
      path,
      name === "agstui" ? "dev.shravansunder.agstui-ui.debug" : "dev.shravansunder.agentstudio-gateway.debug",
      identity,
      noSign,
    );
    const digest = new Bun.CryptoHasher("sha256");
    for await (const chunk of Bun.file(path).stream()) digest.update(chunk);
    binary = executable(path, digest.digest("hex"));
  }
  await verifyDigest(binary);
  const signature = noSign ? "UNQUALIFIED RUN" : requireQualifiedSignature(binary.path).codesignDetails;
  return { ...binary, signature };
}

export async function resolveOrBuildBinaries(options: ReliabilityOptions, workDir: string) {
  const app = await resolveBinary("agstui", options.app, workDir, options.noSign);
  const needsGateway = options.mode === "j5" || options.mode === "all" || (options.mode === "j6" && !options.live);
  const gateway =
    needsGateway || options.gateway
      ? await resolveBinary("agentstudio-gateway", options.gateway, workDir, options.noSign)
      : undefined;
  return { app, gateway, qualifiedSigned: !options.noSign };
}
