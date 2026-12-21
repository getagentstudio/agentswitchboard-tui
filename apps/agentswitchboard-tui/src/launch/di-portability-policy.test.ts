import { expect, test } from "bun:test";
import { readFileSync, readdirSync } from "node:fs";
import { join, relative } from "node:path";
import {
  checkSourcePortability,
  findStaleAllowlistEntries,
  sourceCapabilities,
  type PortabilityCapability,
  type PortabilityViolation,
} from "#app/launch/di-portability-policy";

const root = join(import.meta.dirname, "../../../..");

function* sources(directory: string): Generator<string> {
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) yield* sources(path);
    else if (/\.tsx?$/.test(path) && !/\.test\.tsx?$/.test(path)) yield path;
  }
}

test("all production sources obey the capability budget and every grant is used", (): void => {
  const observed = new Map<string, Set<PortabilityCapability>>();
  const violations: PortabilityViolation[] = [];
  for (const dir of ["packages/agentstudio-gateway-client/src", "apps/agentswitchboard-tui/src"]) {
    for (const file of sources(join(root, dir))) {
      const path = relative(root, file);
      const source = readFileSync(file, "utf8");
      if (/^\/\/ (?:Generated |@generated)/.test(source)) continue;
      observed.set(path, new Set(sourceCapabilities(path, source).map((hit) => hit.capability)));
      violations.push(...checkSourcePortability(path, source));
    }
  }
  console.info("Production TypeScript files scanned", observed.size);
  expect(violations).toEqual([]);
  expect(findStaleAllowlistEntries(new Set(observed.keys()), observed)).toEqual([]);
});

test("detect host references and forbidden imports before a runtime call is made", (): void => {
  const cases: Record<PortabilityCapability, readonly string[]> = {
    "bun-runtime": [
      "const { stringWidth } = Bun",
      'Bun["file"]',
      "Bun.stringWidth('x')",
      "globalThis.Bun",
      "`x${Bun.file(3)}`",
    ],
    "system-clock": [
      "const fn = Date.now",
      "new Date()",
      "performance.now()",
      "const p = performance",
      "window.Date.now()",
    ],
    timers: [
      "setTimeout(f, 1)",
      "const t = setTimeout",
      "clearTimeout(t)",
      "setInterval",
      "clearInterval",
      "AbortSignal.timeout",
      "globalThis.setTimeout",
      "self.clearTimeout",
      'window["setInterval"]',
    ],
    "system-entropy": [
      "crypto.randomUUID",
      "crypto.getRandomValues",
      "globalThis.crypto.randomUUID()",
    ],
    "node-buffer": ["Buffer.from(bytes)", "const B = Buffer"],
    "process-runtime": ["process.env", "globalThis.process.pid"],
    "global-fetch": ["globalThis.fetch", "globalThis.WebSocket", "window.fetch", "self.fetch"],
    "node-builtin": [
      'import "fs"',
      'import { readFile } from "node:fs/promises"',
      'import("node:fs")',
      'import "node:crypto"',
      'import "node:util"',
      'require("fs")',
      'export * from "fs/promises"',
    ],
    "node-filesystem": ['import("vendor/NodeFileSystem.js")', "const fs = NodeFileSystem"],
    "bun-adapter-import": [
      'import { a } from "#gateway/adapters/bun/bun-unix-transport"',
      'export * from "../adapters/bun/a"',
    ],
    "gateway-facade-import": [
      'import { type GatewayClient, createGatewayClient } from "./gateway-client"',
      'import { createGatewayClient } from "#gateway/transport/gateway-client"',
      'import("./fd3-relay-fetch.ts")',
    ],
    "node-host-import": ['import "#app/launch/node-tui-host"'],
    "plugin-materializer-import": ['import("../plugins/plugin-materializer.ts")'],
    "system-clock-import": ['export * from "./system-clock-scheduler"'],
    "legacy-runtime-fallback": ['import "#app/launch/legacy-runtime-defaults"'],
    "test-support-import": ['import type { T } from "../../tests/support/manual-clock-scheduler"'],
  };
  for (const [capability, examples] of Object.entries(cases)) {
    expect(examples.length).toBeGreaterThan(0);
    for (const source of examples)
      expect(
        checkSourcePortability("pure.ts", "// line one\n" + source).some(
          (hit) => hit.line === 2 && hit.capability === capability,
        ),
      ).toBe(true);
  }
});

test("member calls, declarations, type-only edges and inert text are portable", (): void => {
  const source = [
    "this.clock.setTimeout(f, 1); scheduler.setInterval(fn, 2); new Date(asOfMs);",
    "interface X { setTimeout(): void; readonly process: string }",
    "type Clock = { clearTimeout(): void }; class Test { setInterval() {} }",
    "const x = { performance: 4, process: 3, Bun: false };",
    'import { type GatewayClient } from "./gateway-client";',
    'import type { GatewayClient } from "#gateway/transport/gateway-client";',
    "// Bun.stringWidth Date.now()",
    "/* process.env */ const label = 'Buffer';",
    "const example = `setTimeout( Date.now()`; const regex = /Bun|process|setInterval/;",
  ].join("\n");
  expect(checkSourcePortability("pure.ts", source)).toEqual([]);
});

test("stale file and unused capability grants are distinct failures", (): void => {
  const path = "apps/agentswitchboard-tui/src/main.ts";
  const unused = findStaleAllowlistEntries(new Set([path]), new Map());
  expect(unused).toContainEqual({
    kind: "unused-capability",
    path,
    capability: "node-host-import",
  });
  expect(unused).toContainEqual({
    kind: "missing-file",
    path: "apps/agentswitchboard-tui/src/launch/node-tui-host.ts",
  });
});
