// Build and sign what the two-Mac chain runs. The untouched release UI and the FD 3 relay run
// here. The daemon and its scripted Router run on the far Mac. The gateway is the staged build,
// because only that one trusts the relay's pinned code hash and a fixture Central.
import assert from "node:assert/strict";
import { chmodSync, copyFileSync, mkdirSync } from "node:fs";
import { join } from "node:path";
import { digest } from "../../tooling/build-opentui-novideo.ts";
import { jsonObject } from "./gateway-tool-client.ts";
import {
  assertEmptyEntitlements,
  buildNative,
  buildSignedRelay,
  buildSignedUi,
  command,
  rootTarget,
  sign,
} from "./launcher-artifacts.ts";
import { pinArtifact, type SignedArtifact } from "./native-tui-harness.ts";

/** A binary that is copied to the far Mac, with the SHA-512 it must still have there. */
export interface TransferredArtifact extends SignedArtifact {
  readonly sha512: string;
}

export interface TwoMacArtifacts {
  readonly ui: SignedArtifact;
  readonly relay: SignedArtifact;
  readonly gateway: SignedArtifact;
  readonly daemon: TransferredArtifact;
  readonly farRunner: TransferredArtifact;
}

/** Cargo names the test binary only in its JSON messages, with a hash in the file name. */
export function testBinaryIn(cargoMessages: string, target: string): string {
  const paths = cargoMessages.split("\n").flatMap((line) => {
    if (!line.startsWith("{")) return [];
    const message = jsonObject(JSON.parse(line), "cargo message");
    if (message.reason !== "compiler-artifact" || typeof message.executable !== "string") return [];
    const { name, kind } = jsonObject(message.target, "cargo target");
    return name === target && Array.isArray(kind) && kind.includes("test") ? [message.executable] : [];
  });
  assert.equal(paths.length, 1, `expected one ${target} test binary`);
  return paths[0] ?? "";
}

function buildFarRunner(): string {
  const [program, ...prefix] = Bun.which("mbx") ? ["mbx"] : ["cargo", "gc"];
  assert(program);
  const { stdout } = command(
    program,
    [
      ...prefix,
      "test",
      "--locked",
      "--no-run",
      "--message-format=json",
      "-p",
      "agentstudio-daemon",
      "--features",
      "staged-authority",
      "--test",
      "e2e",
    ],
    { maxBuffer: 64 * 1024 * 1024 },
  );
  return testBinaryIn(stdout, "e2e");
}

export function buildTwoMacArtifacts(dir: string, identity: string): TwoMacArtifacts {
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  const signedCopy = (source: string, name: string, id: string): SignedArtifact => {
    const path = join(dir, name);
    copyFileSync(source, path);
    chmodSync(path, 0o700);
    const hash = sign(path, identity, id);
    assertEmptyEntitlements(path);
    return pinArtifact({ path, hash });
  };
  buildNative([
    "--locked",
    "-p",
    "agentstudio-gateway",
    "-p",
    "agentstudio-daemon",
    "--features",
    "staged-authority",
  ]);
  const built = (name: string): SignedArtifact =>
    signedCopy(join(rootTarget, "debug", name), name, `dev.shravansunder.${name}.debug`);
  const transferred = (artifact: SignedArtifact): TransferredArtifact => ({
    ...artifact,
    sha512: digest(artifact.path, "sha512"),
  });
  return {
    gateway: built("agentstudio-gateway"),
    daemon: transferred(built("agentstudio-daemon")),
    farRunner: transferred(
      signedCopy(buildFarRunner(), "far-runner", "dev.shravansunder.test.two-mac-far-runner"),
    ),
    relay: pinArtifact(buildSignedRelay(dir, identity)),
    ui: pinArtifact(buildSignedUi(dir, identity)),
  };
}
