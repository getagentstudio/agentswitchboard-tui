import { createSolidTransformPlugin } from "../../../../vendors/opencode/packages/tui/node_modules/@opentui/solid/scripts/solid-plugin.js";
import { expect, test } from "bun:test";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { materializeStage1Plugin } from "#app/plugins/plugin-materializer";

/** Every `.ts`/`.tsx` file under `directory`, as absolute paths. */
function sourceFilesUnder(directory: string): string[] {
  return readdirSync(directory, { recursive: true, encoding: "utf8" })
    .filter((path) => path.endsWith(".ts") || path.endsWith(".tsx"))
    .map((path) => join(directory, path));
}

/** The `./` and `../` specifiers a source file imports or re-exports. */
function relativeSpecifiers(source: string): string[] {
  return Array.from(
    source.matchAll(/(?:from\s+|import\s*\(\s*|import\s+)"(\.{1,2}\/[^"]+)"/g),
    (match) => match[1] ?? "",
  );
}

test("the materialized Stage 1 plugin holds every file it imports, and its logic loads from there", async (): Promise<void> => {
  // Arrange
  const parent = mkdtempSync(join(tmpdir(), "stage1-plugin-"));
  try {
    // Act
    const pluginDirectory = materializeStage1Plugin(parent);
    if (!pluginDirectory) throw new Error("Stage 1 must materialize the plugin");
    const pluginsRoot = join(parent, "plugins");
    const unresolved = sourceFilesUnder(pluginsRoot).flatMap((file) =>
      relativeSpecifiers(readFileSync(file, "utf8"))
        .filter((specifier) => !existsSync(resolve(dirname(file), specifier)))
        .map((specifier) => `${file.slice(pluginsRoot.length + 1)} -> ${specifier}`),
    );
    const logic = await import(join(pluginDirectory, "plugin-logic.ts"));

    // Assert: nothing the plugin imports is missing, and the module the entry needs loads.
    expect(existsSync(join(pluginDirectory, "tui.tsx"))).toBe(true);
    expect(unresolved).toEqual([]);
    expect(typeof logic.attachStage1PluginWithHandle).toBe("function");
  } finally {
    rmSync(parent, { recursive: true, force: true });
  }
});

test("the builtin Switchboard plugin has no transitive Effect or plugin runtime dependency", async () => {
  const result = await Bun.build({
    entrypoints: [join(import.meta.dirname, "switchboard-stage1/tui.tsx")],
    target: "bun",
    // Only the target-specific native binaries are supplied by the host.
    external: ["@opentui/core-darwin-*", "@opentui/core-linux-*", "@opentui/core-win32-*"],
    plugins: [
      {
        name: "resolve-opentui",
        setup(build): void {
          const tui = resolve(import.meta.dirname, "../../../../vendors/opencode/packages/tui");
          build.onResolve({ filter: /^(solid-js|@opentui\/solid)$/ }, ({ path, importer }) =>
            importer.startsWith(import.meta.dirname) ? { path: Bun.resolveSync(path, tui) } : undefined,
          );
        },
      },
      createSolidTransformPlugin(),
    ],
    metafile: true,
  });
  expect(result.success).toBe(true);
  const paths = Object.keys(result.metafile?.inputs ?? {});
  expect(paths.some((path) => path.endsWith("plugin-logic.ts"))).toBe(true);
  expect(paths.some((path) => path.includes("/solid-js/"))).toBe(true);
  expect(paths.filter((path) => /(?:^|\/)(?:effect|@opencode\/plugin)\//.test(path))).toEqual([]);
});
