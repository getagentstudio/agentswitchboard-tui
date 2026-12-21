import { findDeveloperIdHash, signBinary, requireQualifiedSignature } from "./stage1-signing.ts";
import { cargoArgs } from "../cargo-command.ts";
import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdtempSync, realpathSync, rmSync } from "node:fs";
import { join } from "node:path";
import { executable, must, verifyDigest, type Executable } from "./fixture-terminal.ts";
import type { ReliabilityOptions } from "./reliability-journey-oracles.ts";

function command(program: string, ...args: string[]): string {
  const result = spawnSync(program, args, { encoding: "utf8" });
  must(
    result.status === 0,
    [program, ...args, "failed", result.error, result.stderr, result.stdout].join(" "),
  );
  return result.stdout + result.stderr;
}

interface VerifiedBinary extends Executable {
  readonly signature: string;
}

interface FixtureBinaries {
  readonly app: VerifiedBinary;
  readonly gateway?: VerifiedBinary & {
    readonly buildProfile: "fixture-gateway";
    readonly releaseQualified: false;
  };
  readonly qualifiedSigned: boolean;
}

async function resolveBinary(
  name: "agstui" | "agentstudio-gateway",
  supplied: Executable | undefined,
  workDir: string,
  noSign: boolean,
): Promise<VerifiedBinary> {
  let binary: Executable;
  if (supplied) {
    binary = executable(supplied.path, supplied.sha256);
  } else {
    must(
      !noSign || process.platform !== "darwin",
      "Supply prebuilt binaries for unqualified runs on macOS",
    );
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
      name === "agstui"
        ? "dev.shravansunder.agstui-ui.debug"
        : "dev.shravansunder.agentstudio-gateway.debug",
      identity,
      noSign,
    );
    const digest = new Bun.CryptoHasher("sha256");
    for await (const chunk of Bun.file(path).stream()) digest.update(chunk);
    binary = executable(path, digest.digest("hex"));
  }
  await verifyDigest(binary);
  const signature = noSign
    ? "UNQUALIFIED RUN"
    : requireQualifiedSignature(binary.path).codesignDetails;
  return { ...binary, signature };
}

export async function resolveOrBuildBinaries(
  options: ReliabilityOptions,
  workDir: string,
): Promise<FixtureBinaries> {
  const app = await resolveBinary("agstui", options.app, workDir, options.noSign);
  const needsGateway =
    options.mode === "j5" || options.mode === "all" || (options.mode === "j6" && !options.live);
  const gateway =
    needsGateway || options.gateway
      ? await resolveBinary("agentstudio-gateway", options.gateway, workDir, options.noSign)
      : undefined;
  return {
    app,
    gateway: gateway && { ...gateway, buildProfile: "fixture-gateway", releaseQualified: false },
    qualifiedSigned: !options.noSign,
  };
}

export const RELEASE_GATEWAY_BUILD_ARGS = [
  "build",
  "--release",
  "--locked",
  "--no-default-features",
  "-p",
  "agentstudio-gateway",
] as const;

export const FORBIDDEN_RELEASE_GATEWAY_FEATURES = [
  "fixture-gateway",
  "fixture-broker",
  "staged-peer-pin",
  "staged-authority",
  "staged-bearer-file",
] as const;

export const EXPECTED_FIXTURE_REFUSAL_REASON = "fixture-socket requires a fixture-gateway build";

export interface FixtureRefusalProbeResult {
  readonly exitCode: number | null;
  readonly stdout: string;
  readonly stderr: string;
  readonly socketBound: boolean;
}

export interface ReleaseGatewayProvenanceOptions {
  readonly workDir: string;
  readonly cargoTreeOutput: string;
  readonly noSign?: boolean;
}

export function assertReleaseFeatureTreeClean(cargoTreeOutput: string): void {
  must(/^\s*agentstudio-gateway\b/m.test(cargoTreeOutput), "Missing gateway feature tree");
  for (const line of cargoTreeOutput.split("\n")) {
    const forbidden = FORBIDDEN_RELEASE_GATEWAY_FEATURES.find((feature) => line.includes(feature));
    must(!forbidden && !line.includes("staged-"), "Forbidden gateway feature: " + line);
  }
}

export function assertFixtureModeRefused(probe: FixtureRefusalProbeResult): void {
  must(
    probe.exitCode !== null && Number.isSafeInteger(probe.exitCode) && probe.exitCode > 0,
    "Fixture probe must exit with a nonzero status",
  );
  must(
    (probe.stdout + "\n" + probe.stderr).includes(EXPECTED_FIXTURE_REFUSAL_REASON),
    "Missing fixture refusal reason",
  );
  must(probe.socketBound === false, "Gateway created a fixture socket");
}

export function probeFixtureModeRefused(
  binaryPath: string,
  workDir: string,
): FixtureRefusalProbeResult {
  const path = realpathSync(binaryPath);
  const directory = mkdtempSync(join(realpathSync(workDir), "refusal-"));
  const socket = join(directory, "probe.sock");
  try {
    const result = spawnSync(path, ["--fixture-socket", socket], {
      cwd: directory,
      env: { PATH: "/usr/bin:/bin", HOME: directory, TMPDIR: directory },
      encoding: "utf8",
      timeout: 5000,
      killSignal: "SIGKILL",
    });
    if (result.error) throw result.error;
    return {
      exitCode: result.status,
      stdout: result.stdout,
      stderr: result.stderr,
      socketBound: existsSync(socket),
    };
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

interface ReleaseGatewayEvidence extends VerifiedBinary {
  readonly buildProfile: "release";
  readonly releaseQualified: boolean;
  readonly buildArgs: typeof RELEASE_GATEWAY_BUILD_ARGS;
  readonly cargoTreeOutput: string;
  readonly probe: FixtureRefusalProbeResult;
}

function releaseSignature(path: string): string {
  requireQualifiedSignature(path, "dev.shravansunder.agentstudio-gateway");
  const details = command("/usr/bin/codesign", "-dvvv", path);
  must(
    /^Authority=Developer ID Application:/m.test(details),
    "Developer ID Application signature required",
  );
  must(/flags=.*hard.*kill.*runtime/.test(details), "Release signing flags required");
  return details;
}

export async function verifyReleaseGatewayProvenance(
  binary: Executable,
  options: ReleaseGatewayProvenanceOptions,
): Promise<ReleaseGatewayEvidence> {
  const gateway = executable(binary.path, binary.sha256);
  await verifyDigest(gateway);
  const signature = options.noSign === true ? "UNQUALIFIED RUN" : releaseSignature(gateway.path);
  assertReleaseFeatureTreeClean(options.cargoTreeOutput);
  const probe = probeFixtureModeRefused(gateway.path, options.workDir);
  assertFixtureModeRefused(probe);
  await verifyDigest(gateway);
  return {
    ...gateway,
    signature,
    buildProfile: "release",
    releaseQualified: options.noSign !== true,
    buildArgs: RELEASE_GATEWAY_BUILD_ARGS,
    cargoTreeOutput: options.cargoTreeOutput,
    probe,
  };
}
