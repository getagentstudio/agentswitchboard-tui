import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, copyFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { cargoArgs } from "../cargo-command.ts";

const team = "974QD84WVC";
const uiId = "dev.shravansunder.agstui-ui";
export const relayId = "dev.shravansunder.test.agstui-relay";

export function command(
  program: string,
  args: string[],
  options: { input?: string; env?: NodeJS.ProcessEnv } = {},
): { stdout: string; stderr: string } {
  const run = spawnSync(program, args, {
    ...options,
    encoding: "utf8",
    timeout: 900000,
    maxBuffer: 8 * 1024 * 1024,
  });
  if (run.error || run.status !== 0)
    throw new Error(program + " failed (" + run.status + "): " + run.stderr.slice(-1200));
  return run;
}

export function sign(
  file: string,
  identity: string,
  id: string,
  entitlement = "com.apple.security.cs.allow-jit",
): string {
  const flags = ["--force", "--sign", identity, "--identifier", id, "--options", "runtime", "--timestamp=none"];
  if (id === uiId) {
    const plist = file + ".plist";
    writeFileSync(plist, `<plist version="1.0"><dict><key>${entitlement}</key><true/></dict></plist>`, { mode: 0o600 });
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

export function buildSignedUi(dir: string, identity: string): { readonly path: string; readonly hash: string } {
  const path = join(dir, "agstui-ui");
  command("bun", [
    "apps/agentswitchboard-tui/build.ts",
    path,
    "--mode",
    "fd3-release",
    "--sign-dylib-identity",
    identity,
  ]);
  chmodSync(path, 0o700);
  const hash = sign(path, identity, uiId);
  const plist = command("codesign", ["-d", "--entitlements", "-", "--xml", path]).stdout;
  assert.deepEqual(JSON.parse(command("plutil", ["-convert", "json", "-o", "-", "-"], { input: plist }).stdout), {
    "com.apple.security.cs.allow-jit": true,
  });
  return { path, hash };
}

export function buildSignedRelay(dir: string, identity: string): { readonly path: string; readonly hash: string } {
  command("cargo", cargoArgs(["build", "--locked", "-p", "agentstudio-gateway", "--example", "fixture_relay"]));
  const path = join(dir, "fixture-relay");
  copyFileSync("target/debug/examples/fixture_relay", path);
  chmodSync(path, 0o700);
  const hash = sign(path, identity, relayId);
  const entitlements = command("codesign", ["-d", "--entitlements", "-", "--xml", path]).stdout.trim();
  if (entitlements)
    assert.deepEqual(
      JSON.parse(command("plutil", ["-convert", "json", "-o", "-", "-"], { input: entitlements }).stdout),
      {},
    );
  return { path, hash };
}
