// The debug signing runner must never accept a signature that only carries the expected
// identifier: an ad-hoc (teamless) signature has to go through Developer ID signing, and with
// no identity available the runner refuses. Nothing here executes the signed copy.
import { describe, expect, test } from "bun:test";
import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const runner = join(import.meta.dirname, "cargo_debug_signing_runner.sh");
const gatewayIdentifier = "dev.shravansunder.agentstudio-gateway.debug";

function codesignDetails(path: string): string {
  const shown = Bun.spawnSync(["codesign", "-dvvv", path], { stderr: "pipe", stdout: "pipe" });
  return `${shown.stdout.toString()}${shown.stderr.toString()}`;
}

describe("cargo debug signing runner", () => {
  test.skipIf(process.platform !== "darwin")(
    "the default debug signature includes hard, kill and runtime",
    (): void => {
      const scratch = mkdtempSync(join(tmpdir(), "signing-flags-"));
      try {
        // The debug launcher must carry the identifier the debug gateway's launcher policy expects.
        for (const [name, identifier] of [
          ["agstui-ui", "dev.shravansunder.agstui-ui.debug"],
          ["agstui", "dev.shravansunder.agstui.debug"],
        ] as const) {
          const copy = join(scratch, name);
          copyFileSync("/usr/bin/true", copy);
          const run = Bun.spawnSync(["bash", runner, "--sign-only", copy], {
            env: { PATH: "/usr/bin:/bin", TMPDIR: tmpdir() },
            stderr: "pipe",
          });
          expect(run.exitCode).toBe(0);
          const signature = codesignDetails(copy);
          expect(signature).toContain(`Identifier=${identifier}\n`);
          expect(signature).toMatch(/flags=0x[0-9a-f]+\(hard,kill,runtime\)/);
        }
      } finally {
        rmSync(scratch, { recursive: true, force: true });
      }
    },
  );

  test.skipIf(process.platform !== "darwin")(
    "an ad-hoc signature with the expected identifier never passes as the debug identity",
    () => {
      const scratch = mkdtempSync(join(tmpdir(), "signing-runner-"));
      try {
        // Arrange: an ad-hoc signed copy carrying the gateway's debug identifier, and a
        // `security` stub that refuses keychain access and records that it was asked.
        const copy = join(scratch, "agentstudio-gateway");
        copyFileSync("/usr/bin/true", copy);
        const adhoc = Bun.spawnSync(
          ["codesign", "--force", "--sign", "-", "--identifier", gatewayIdentifier, copy],
          { stderr: "pipe" },
        );
        expect(adhoc.exitCode).toBe(0);
        const before = codesignDetails(copy);
        expect(before).toContain(`Identifier=${gatewayIdentifier}`);
        expect(before).toContain("Signature=adhoc");

        const stubDirectory = join(scratch, "stub-bin");
        mkdirSync(stubDirectory);
        const keychainAsked = join(scratch, "security-asked");
        const stub = join(stubDirectory, "security");
        writeFileSync(
          stub,
          `#!/bin/sh\ntouch '${keychainAsked}'\necho 'security: keychain access refused (test stub)' >&2\nexit 51\n`,
        );
        chmodSync(stub, 0o755);
        const environment: Record<string, string> = {};
        for (const [name, value] of Object.entries(process.env)) {
          if (value !== undefined && name !== "GITHUB_ACTIONS") environment[name] = value;
        }
        environment.PATH = `${stubDirectory}:/usr/bin:/bin`;

        // Act
        const run = Bun.spawnSync(["bash", runner, "--sign-only", copy], {
          env: environment,
          stderr: "pipe",
          stdout: "pipe",
        });

        // Assert: the runner refused, it reached for a Developer ID instead of trusting the
        // identifier, and the copy is still only ad-hoc signed.
        expect(run.exitCode).not.toBe(0);
        expect(existsSync(keychainAsked)).toBe(true);
        expect(codesignDetails(copy)).toContain("Signature=adhoc");
      } finally {
        rmSync(scratch, { recursive: true, force: true });
      }
    },
  );
});

test.skipIf(process.platform !== "darwin")("Apple Development requires explicit OID acknowledgement before identity lookup", (): void => {
  const result = Bun.spawnSync(["bash", runner, "--sign-only"], {
    env: { PATH: "/usr/bin:/bin", APPLE_DEV_IDENTITY: "1" },
    stderr: "pipe",
  });
  expect(result.exitCode).toBe(1);
  expect(result.stderr.toString()).toContain("APPLE_DEV_IDENTITY_ALLOW_UNVERIFIED_OID=1");
  expect(result.stderr.toString()).toContain("1.2.840.113635.100.6.1.13");
});
