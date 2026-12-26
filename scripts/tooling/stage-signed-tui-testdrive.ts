#!/usr/bin/env bun
// Stage the four release executables privately, then qualify those exact bytes without installing.
import assert from "node:assert/strict";
import {
  chmodSync,
  copyFileSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  realpathSync,
  writeFileSync,
} from "node:fs";
import { basename, isAbsolute, join } from "node:path";
import { parseArgs } from "node:util";
import {
  assertEmptyEntitlements,
  buildNative,
  buildNativeUi,
  command,
  rootTarget,
} from "../verification/tui/launcher-artifacts.ts";
import { verifyDigest, type Executable } from "../verification/tui/fixture-terminal.ts";
import {
  assertFixtureModeRefused,
  probeFixtureModeRefused,
  RELEASE_GATEWAY_BUILD_ARGS,
} from "../verification/tui/signed-binary-gate.ts";
import { findDeveloperIdHash } from "../verification/tui/stage1-signing.ts";
import { digest } from "./build-opentui-novideo.ts";
import { checkAppleSystemLibs, checkBinaryNoVideoSymbols, checkSigningIdentity, verifyNative } from "./verify-release-licenses.ts";

const usage = `Usage: bun scripts/tooling/stage-signed-tui-testdrive.ts --out <absolute-dir> [--verify-only]
       bun scripts/tooling/stage-signed-tui-testdrive.ts --help

From the repository root on macOS, set OPENTUI_LIB_DIR and make Developer ID
Application team 974QD84WVC available. Creates a new private directory with
bin/ and testdrive-receipt.json. No installation, production connection or profile access.

Builds in order with mbx build (or cargo gc build):
  --release --locked --no-default-features -p agentstudio-gateway --bin agentstudio-gateway
  --release --locked --no-default-features -p agentstudio-daemon --bin agentstudio-daemon
  --manifest-path ui-rs/Cargo.toml --release --locked -p agstui-native-ui --bin agstui-ui
  --release --locked -p agstui-launcher --bin agstui
The launcher builds with RUSTFLAGS="-C link-arg=-Wl,-dead_strip_dylibs" and is
stripped with strip -x. It trusts its siblings by team, identifier, hardened runtime
and empty entitlements; no CDHash is compiled in.
All four use --options runtime,hard,kill --timestamp=none and empty entitlements.

--verify-only checks an existing stage against its receipt without rebuilding or signing.
Both paths check strict signatures, identifiers, Apple system libraries, launcher size
and active --fixture-socket refusal in isolation. Only the refusal probe executes.`;

const names = ["agentstudio-gateway", "agentstudio-daemon", "agstui-ui", "agstui"] as const;
type BinaryName = (typeof names)[number];
const launcherLimit = 1_572_864;
type TestdriveArgs = { readonly kind: "help" } | { readonly kind: "build" | "verify"; readonly out: string };

/** A pinned binary, as `verifyDigest` checks it, with how it was signed. */
export interface BinaryEvidence extends Executable {
  readonly cdhash: string;
  readonly bytes: number;
  readonly identifier: string;
  readonly entitlements: readonly never[];
}

interface TestdriveReceipt {
  readonly commitSha: string;
  readonly stagedAt: string;
  readonly launchHint: string;
  readonly binaries: readonly BinaryEvidence[];
  readonly fixtureRefusalPassed: true;
}

export function parseTestdriveArgs(args: readonly string[]): TestdriveArgs {
  const { values } = parseArgs({
    args: [...args],
    options: {
      help: { type: "boolean" },
      out: { type: "string", multiple: true },
      "verify-only": { type: "boolean" },
    },
  });
  if (values.help) return { kind: "help" };
  const out = values.out?.[0];
  assert(out && isAbsolute(out) && values.out?.length === 1, "provide one absolute --out directory");
  return { kind: values["verify-only"] ? "verify" : "build", out };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function assertValidTestdriveReceipt(value: unknown): asserts value is TestdriveReceipt {
  assert(isRecord(value), "invalid test-drive receipt");
  assert(typeof value.commitSha === "string" && /^[a-f0-9]{40}$/.test(value.commitSha), "invalid commit");
  assert(typeof value.stagedAt === "string" && Number.isFinite(Date.parse(value.stagedAt)), "invalid date");
  assert(typeof value.launchHint === "string" && value.launchHint.trim(), "missing launch hint");
  assert.equal(value.fixtureRefusalPassed, true, "missing fixture refusal");
  assert(Array.isArray(value.binaries) && value.binaries.length === names.length, "expected four binaries");
  const remaining = new Set<string>(names);
  for (const entry of value.binaries) {
    assert(
      isRecord(entry) && typeof entry.path === "string" && isAbsolute(entry.path),
      "invalid binary path",
    );
    const name = basename(entry.path);
    assert(remaining.delete(name), `unexpected or repeated binary ${name}`);
    assert.equal(entry.identifier, `dev.shravansunder.${name}`);
    assert(typeof entry.sha512 === "string" && /^[a-f0-9]{128}$/.test(entry.sha512), "invalid SHA-512");
    assert(typeof entry.cdhash === "string" && /^[a-f0-9]{40}$/.test(entry.cdhash), "invalid CDHash");
    assert(typeof entry.bytes === "number" && Number.isSafeInteger(entry.bytes) && entry.bytes > 0);
    if (name === "agstui") assert(entry.bytes <= launcherLimit, "launcher exceeds 1.5 MiB");
    assert.deepEqual(entry.entitlements, [], "expected empty entitlements");
  }
}

function inspectBinary(directory: string, name: BinaryName): BinaryEvidence {
  const path = join(directory, name);
  const stat = lstatSync(path);
  assert(stat.isFile() && (stat.mode & 0o100) !== 0, `expected executable ${name}`);
  command("codesign", ["--verify", "--strict", "--verbose=4", path]);
  const details = command("codesign", ["-dvvv", path]).stderr;
  checkSigningIdentity(details);
  assert.match(details, /^Authority=Developer ID Application:/m);
  const identifier = `dev.shravansunder.${name}`;
  assert.equal(/^Identifier=(.+)$/m.exec(details)?.[1], identifier);
  const cdhash = /^CDHash=([a-f0-9]{40})$/m.exec(details)?.[1];
  assert(cdhash, `missing CDHash on ${name}`);
  assertEmptyEntitlements(path);
  checkAppleSystemLibs(path, command("otool", ["-L", path]).stdout);
  if (name === "agstui-ui") {
    // ld64 marks _otv_open local in release builds. Inspect local symbols as well as globals.
    checkBinaryNoVideoSymbols(command("nm", [path], { maxBuffer: 64 * 1024 * 1024 }).stdout);
  }
  if (name === "agstui") assert(stat.size <= launcherLimit, "launcher exceeds 1.5 MiB");
  return { path, identifier, cdhash, bytes: stat.size, sha512: digest(path), entitlements: [] };
}

export function validateOpenTuiDir(
  dir: string | undefined,
  verify: (directory: string) => unknown = verifyNative,
): string {
  assert(dir && isAbsolute(dir), "set an absolute OPENTUI_LIB_DIR");
  verify(dir);
  return dir;
}

function buildStage(directory: string): readonly BinaryEvidence[] {
  validateOpenTuiDir(process.env.OPENTUI_LIB_DIR);
  const identity = findDeveloperIdHash();
  assert(identity, "Developer ID Application 974QD84WVC required");

  const signRelease = (name: BinaryName): BinaryEvidence => {
    const path = join(directory, name);
    chmodSync(path, 0o700);
    command("codesign", [
      "--force",
      "--sign",
      identity,
      "--identifier",
      `dev.shravansunder.${name}`,
      "--options",
      "runtime,hard,kill",
      "--timestamp=none",
      path,
    ]);
    return inspectBinary(directory, name);
  };

  function copyRelease(name: BinaryName): void {
    copyFileSync(join(rootTarget, "release", name), join(directory, name));
  }

  const [gateway, daemon, ui, launcher] = names;
  buildNative([...RELEASE_GATEWAY_BUILD_ARGS.slice(1), "--bin", gateway]);
  copyRelease(gateway);
  const signedGateway = signRelease(gateway);
  buildNative(["--release", "--locked", "--no-default-features", "-p", daemon, "--bin", daemon]);
  copyRelease(daemon);
  const signedDaemon = signRelease(daemon);
  buildNativeUi(directory);
  const signedUi = signRelease(ui);
  buildNative(["--release", "--locked", "-p", "agstui-launcher", "--bin", launcher], {
    ...process.env,
    RUSTFLAGS: "-C link-arg=-Wl,-dead_strip_dylibs",
  });
  copyRelease(launcher);
  command("strip", ["-x", join(directory, launcher)]);
  return [signedGateway, signedDaemon, signedUi, signRelease(launcher)];
}

function requirePrivateDirectory(path: string): void {
  const stat = lstatSync(path);
  assert(
    stat.isDirectory() && stat.uid === process.getuid?.() && (stat.mode & 0o777) === 0o700,
    "expected owner-private staging directory",
  );
}

async function runTestdrive(args: TestdriveArgs): Promise<void> {
  if (args.kind === "help") return console.log(usage);
  if (args.kind === "build") mkdirSync(args.out, { mode: 0o700 });
  requirePrivateDirectory(args.out);
  const root = realpathSync(args.out);
  const directory = join(root, "bin");
  const receiptPath = join(root, "testdrive-receipt.json");
  if (args.kind === "build") mkdirSync(directory, { mode: 0o700 });
  requirePrivateDirectory(directory);

  const commitSha = args.kind === "build" ? command("git", ["rev-parse", "HEAD"]).stdout.trim() : undefined;
  let binaries: readonly BinaryEvidence[];
  if (args.kind === "verify") {
    const stat = lstatSync(receiptPath);
    assert(stat.isFile() && (stat.mode & 0o777) === 0o600, "expected private receipt");
    const previous: unknown = JSON.parse(readFileSync(receiptPath, "utf8"));
    assertValidTestdriveReceipt(previous);
    binaries = names.map((name: BinaryName): BinaryEvidence => inspectBinary(directory, name));
    assert.deepEqual(binaries, previous.binaries, "staged binaries changed since signing");
  } else {
    binaries = buildStage(directory);
  }
  const gateway = binaries[0];
  assert(gateway && basename(gateway.path) === names[0]);
  for (const binary of binaries) await verifyDigest(binary);
  const probe = probeFixtureModeRefused(gateway.path, root);
  assertFixtureModeRefused(probe);
  assert.match(probe.stderr, /^gateway-build staged=none$/m);
  for (const binary of binaries) await verifyDigest(binary);
  if (args.kind === "build") {
    assert(commitSha && command("git", ["rev-parse", "HEAD"]).stdout.trim() === commitSha, "HEAD changed");
    const receipt: TestdriveReceipt = {
      commitSha,
      stagedAt: new Date().toISOString(),
      binaries,
      fixtureRefusalPassed: true,
      launchHint: join(directory, "agstui"),
    };
    assertValidTestdriveReceipt(receipt);
    writeFileSync(receiptPath, JSON.stringify(receipt, null, 2) + "\n", { flag: "wx", mode: 0o600 });
  }
  console.log("PASS signed test-drive", receiptPath);
}

if (import.meta.main) await runTestdrive(parseTestdriveArgs(process.argv.slice(2)));
