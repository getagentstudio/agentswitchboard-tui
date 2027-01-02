import { expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dir, "../..");
const oxlint = join(root, "review/node_modules/.bin/oxlint");

for (const config of [".oxlintrc.json", "review/.oxlintrc.json"]) {
  test(`${config} rejects direct clocks and stale exemptions but accepts an injected clock`, () => {
    const directory = mkdtempSync(join(tmpdir(), "clock-lints-"));
    function lintFixture(source: string): { status: number; output: string } {
      writeFileSync(join(directory, "fixture.ts"), source);
      const result = Bun.spawnSync(
        [
          oxlint,
          "-c",
          join(root, config),
          "--deny-warnings",
          "--report-unused-disable-directives-severity=error",
          "fixture.ts",
        ],
        { cwd: directory },
      );
      return {
        status: result.exitCode,
        output: result.stdout.toString() + result.stderr.toString(),
      };
    }

    try {
      const direct = lintFixture("setTimeout(() => Date.now(), 1);");
      expect(direct.status).toBe(1);
      expect(direct.output).toContain("no-restricted-globals");
      expect(direct.output).toContain("no-restricted-properties");

      const timers = lintFixture(
        'import { setTimeout } from "node:timers/promises"; setTimeout(1);',
      );
      expect(timers.status).toBe(1);
      expect(timers.output).toContain("no-restricted-imports");

      const injected =
        "export function readTime(clock: { now(): number }): number { return clock.now(); }";
      expect(lintFixture(injected).status).toBe(0);

      const unused = lintFixture(
        `/* oxlint-disable no-restricted-globals -- T-0368 */\n${injected}`,
      );
      expect(unused.status).toBe(1);
      expect(unused.output).toContain("Unused");
    } finally {
      rmSync(directory, { recursive: true, force: true });
    }
  });
}
