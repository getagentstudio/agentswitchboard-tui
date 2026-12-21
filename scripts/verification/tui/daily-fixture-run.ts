import { copyFileSync, existsSync, mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { isAbsolute, join } from "node:path";
import { tmpdir } from "node:os";
import { parseArgs } from "node:util";
import { cargoArgs } from "../cargo-command.ts";
import { command } from "./launcher-artifacts.ts";
import { findDeveloperIdHash, signBinary } from "./stage1-signing.ts";
import {
  completeLines,
  must,
  startProcess,
  stopProcess,
  until,
  verifyDigest,
  verifySocket,
  type Executable,
} from "./fixture-terminal.ts";

export interface DailyRun {
  readonly output: string;
  readonly work: string;
  readonly identity: string;
  readonly gateway: Executable;
  readonly evidence: Record<string, unknown>;
}

export async function digestBinary(path: string): Promise<Executable> {
  const hash = new Bun.CryptoHasher("sha256");
  for await (const bytes of Bun.file(path).stream()) hash.update(bytes);
  return { path, sha256: hash.digest("hex") };
}

/** Both drivers build a fresh fixture gateway and only accept private, newly created output. */
export async function signedRun(label: string, drive: (run: DailyRun) => Promise<void>): Promise<void> {
  const { values } = parseArgs({
    options: { out: { type: "string" }, output: { type: "string" }, help: { type: "boolean" } },
  });
  if (values.help) {
    console.log(label + " [--out NEW_ABSOLUTE_DIRECTORY] requires Developer ID and offline build inputs");
    return;
  }
  const supplied = values.out ?? values.output;
  if (supplied) {
    must(isAbsolute(supplied), "Expected absolute output directory");
    mkdirSync(supplied, { mode: 0o700 });
  }
  const output = realpathSync(supplied ?? mkdtempSync(join(tmpdir(), label + "-")));
  const work = mkdtempSync(join(output, "build-"));
  const evidence: Record<string, unknown> = {
    label,
    exit: 1,
    linkStagingMeasuredOnFixture: false,
    realAgentBoundsMeasured: false,
  };
  try {
    const identity = findDeveloperIdHash();
    must(identity !== undefined, "Developer ID signing required");
    command("cargo", cargoArgs(["build", "--locked", "-p", "agentstudio-gateway", "--features", "fixture-gateway"]));
    const path = join(work, "agentstudio-gateway");
    copyFileSync("target/debug/agentstudio-gateway", path);
    const signature = signBinary(path, "dev.shravansunder.agentstudio-gateway.debug", identity, false);
    const gateway = await digestBinary(path);
    evidence.gateway = {
      sha256: gateway.sha256,
      identifier: signature.identifier,
      qualifiedSigned: signature.qualifiedSigned,
    };
    await drive({ output, work, identity, gateway, evidence });
    await verifyDigest(gateway);
    evidence.exit = 0;
  } catch (error) {
    evidence.failure = String(error);
    throw error;
  } finally {
    const receipt = join(output, "receipt.json");
    writeFileSync(receipt, JSON.stringify(evidence, null, 2) + "\n", { mode: 0o600, flag: "wx" });
    console.log(receipt);
    rmSync(work, { recursive: true, force: true });
  }
}

export async function withFixture(
  run: DailyRun,
  name: string,
  mode: "daily" | "spoof" | "none",
  drive: (socket: string, runtime: string, log: string) => Promise<void>,
): Promise<void> {
  const runtime = realpathSync(mkdtempSync("/private/tmp/p22-"));
  const socket = join(runtime, "gw.sock");
  const log = join(run.output, name + ".log");
  const flags = ["--fixture-socket", socket, "--endpoint-scope"];
  if (mode === "daily") flags.push("--daily-use-fixture");
  if (mode === "spoof") flags.push("--approvals-fixture", "--daily-use-spoof-approval");
  await verifyDigest(run.gateway);
  const child = startProcess(run.gateway, flags, log);
  try {
    await until("fixture ready", () => completeLines(log).find((line) => line === "gateway-ready socket=" + socket));
    verifySocket(socket);
    await drive(socket, runtime, log);
  } finally {
    await stopProcess(child);
    must(!existsSync(socket), "Fixture did not unlink socket");
    rmSync(runtime, { recursive: true, force: true });
  }
}
