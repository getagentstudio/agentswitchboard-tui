import { readFileSync } from "node:fs";
import { dirname, isAbsolute, join } from "node:path";
import { createSolidTransformPlugin } from "../../vendors/opencode/packages/tui/node_modules/@opentui/solid/scripts/solid-plugin.js";

const output = process.argv[2];
if (!output || !isAbsolute(output)) {
  throw new Error("Usage: bun apps/agentswitchboard-tui/build.ts <absolute output path>");
}

// The pinned CLI replaces runtime package discovery when compiling. Our offline app
// intentionally withholds host `effect` and `@opencode/plugin` modules so plugins must
// stay effect-free (R25, V11).
const offlinePluginRuntime: Bun.BunPlugin = {
  name: "offline-plugin-runtime",
  setup(build): void {
    build.onLoad({ filter: /[/\\]plugin[/\\]src[/\\]runtime-modules\.ts$/ }, () => ({
      loader: "ts",
      contents:
        "export const resolveHostPackageRoots = () => []; export const loadRuntimeModules = () => ({});",
    }));
  },
};

// Embed the verbatim Stage 1 effect-free plugin source files as plain text so the
// standalone compiled binary can materialize them for OpenCode's local plugin loader
// without transforming `tui.tsx` ahead of OpenTUI's runtime plugin transform.
const pluginsRoot = join(import.meta.dirname, "src/plugins");
const embeddedStage1PluginFiles: Bun.BunPlugin = {
  name: "embedded-stage1-plugin-files",
  setup(build): void {
    build.onLoad({ filter: /[/\\]src[/\\]plugins[/\\]plugin-materializer\.ts$/ }, () => {
      const files = {
        "generated-plugin-contract.ts": readFileSync(
          join(pluginsRoot, "generated-plugin-contract.ts"),
          "utf8",
        ),
        "canonical-projection.ts": readFileSync(join(pluginsRoot, "canonical-projection.ts"), "utf8"),
        "search-plugin.ts": readFileSync(join(pluginsRoot, "search-plugin.ts"), "utf8"),
        "switchboard-stage1/plugin-logic.ts": readFileSync(
          join(pluginsRoot, "switchboard-stage1/plugin-logic.ts"),
          "utf8",
        ),
        "switchboard-stage1/tui.tsx": readFileSync(
          join(pluginsRoot, "switchboard-stage1/tui.tsx"),
          "utf8",
        ),
      };
      return {
        loader: "ts",
        contents: `
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
const embeddedFiles: Readonly<Record<string, string>> = ${JSON.stringify(files)};
export function materializeStage1Plugin(parentDirectory: string): string {
  const root = join(parentDirectory, "plugins");
  for (const [relativePath, content] of Object.entries(embeddedFiles)) {
    const target = join(root, relativePath);
    mkdirSync(dirname(target), { recursive: true, mode: 0o700 });
    writeFileSync(target, content, { mode: 0o600 });
  }
  return join(root, "switchboard-stage1");
}
`,
      };
    });
  },
};

const entrypoint = join(import.meta.dirname, "src/main.ts");
process.chdir(dirname(output));
const result = await Bun.build({
  entrypoints: [entrypoint],
  plugins: [offlinePluginRuntime, embeddedStage1PluginFiles, createSolidTransformPlugin()],
  compile: {
    outfile: output,
    autoloadBunfig: false,
    autoloadDotenv: false,
    autoloadPackageJson: false,
    autoloadTsconfig: false,
  },
  format: "esm",
  target: "bun",
});

if (!result.success) throw new AggregateError(result.logs, "Unable to compile the TUI");
