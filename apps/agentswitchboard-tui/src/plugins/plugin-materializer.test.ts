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
