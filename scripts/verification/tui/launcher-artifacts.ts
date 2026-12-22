import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, copyFileSync, mkdtempSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { cargoArgs } from "../cargo-command.ts";

export const rootTarget = process.env.CARGO_TARGET_DIR ?? "target";
const team = "974QD84WVC";
const uiId = "dev.shravansunder.agstui-ui";
export const relayId = "dev.shravansunder.test.agstui-relay";

export function command(
  program: string,
  args: string[],
  options: { input?: string; env?: NodeJS.ProcessEnv; maxBuffer?: number } = {},
): { stdout: string; stderr: string } {
  const run = spawnSync(program, args, {
    ...options,
    encoding: "utf8",
    timeout: 900000,
    maxBuffer: options.maxBuffer ?? 8 * 1024 * 1024,
  });
  if (run.error || run.status !== 0)
    throw new Error(program + " failed (" + run.status + "): " + run.stderr.slice(-1200));
  return run;
}

export function sign(file: string, identity: string, id: string, entitlement?: string): string {
  const flags = [
    "--force",
    "--sign",
    identity,
    "--identifier",
    id,
    "--options",
    "runtime",
    "--timestamp=none",
  ];
  if (entitlement) {
    const plist = file + ".plist";
    writeFileSync(plist, `<plist version="1.0"><dict><key>${entitlement}</key><true/></dict></plist>`, {
      mode: 0o600,
    });
    flags.push("--entitlements", plist);
  }
  command("codesign", [...flags, file]);
  command("codesign", ["--verify", "--strict", "--verbose=4", file]);
  const details = command("codesign", ["-dv", "--verbose=4", file]).stderr;
  assert.equal(/^Identifier=(.+)$/m.exec(details)?.[1], id);
  assert.equal(/^TeamIdentifier=(.+)$/m.exec(details)?.[1], team);
  assert(!details.includes("Signature=adhoc"));
  assert.match(details, /flags=0x[0-9a-f]+\([^)]*\bruntime\b/);
  const cdhash = /^CDHash=([a-f0-9]{40})$/m.exec(details)?.[1];
  assert(cdhash, "missing CDHash");
  return cdhash;
}

export function buildNative(args: readonly string[], env: NodeJS.ProcessEnv = process.env): void {
  if (Bun.which("mbx")) command("mbx", ["build", ...args], { env });
  else command("cargo", cargoArgs(["build", ...args]), { env });
}

export function buildNativeUi(dir: string): string {
  const path = join(dir, "agstui-ui");
  let library = process.env.OPENTUI_LIB_DIR;
  if (!library) {
    library = mkdtempSync(join(dir, "opentui-"));
    command("bun", ["run", "vendors/opencode/packages/cli-rs/script/opentui-native.ts", "--dest", library]);
  }
  const target = resolve(process.env.CARGO_TARGET_DIR ?? "ui-rs/target");
  buildNative(
    [
      "--manifest-path",
      "ui-rs/Cargo.toml",
      "--release",
      "--locked",
      "-p",
      "agstui-native-ui",
      "--bin",
      "agstui-ui",
    ],
    { ...process.env, OPENTUI_LIB_DIR: library, CARGO_TARGET_DIR: target },
  );
  copyFileSync(join(target, "release", "agstui-ui"), path);
  chmodSync(path, 0o700);
  return path;
}

export function assertEmptyEntitlements(path: string): void {
  const plist = command("codesign", ["-d", "--entitlements", "-", "--xml", path]).stdout.trim();
  if (plist) {
    assert.deepEqual(
      JSON.parse(command("plutil", ["-convert", "json", "-o", "-", "-"], { input: plist }).stdout),
      {},
    );
  }
}

export function buildSignedUi(
  dir: string,
  identity: string,
): { readonly path: string; readonly hash: string } {
  const path = buildNativeUi(dir);
  const hash = sign(path, identity, uiId);
  assertEmptyEntitlements(path);
  return { path, hash };
}

export function buildSignedRelay(
  dir: string,
  identity: string,
): { readonly path: string; readonly hash: string } {
  buildNative(["--locked", "-p", "agentstudio-gateway", "--example", "fixture_relay"]);
  const path = join(dir, "fixture-relay");
  copyFileSync(join(rootTarget, "debug/examples/fixture_relay"), path);
  chmodSync(path, 0o700);
  const hash = sign(path, identity, relayId);
  assertEmptyEntitlements(path);
  return { path, hash };
}
