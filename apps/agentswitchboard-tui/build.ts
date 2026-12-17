import { spawnSync } from "node:child_process";
import { copyFileSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { basename, dirname, isAbsolute, join } from "node:path";
import { createSolidTransformPlugin } from "../../vendors/opencode/packages/tui/node_modules/@opentui/solid/scripts/solid-plugin.js";
import { stage1PluginSourceFiles } from "./src/plugins/plugin-materializer.ts";

const [output, option, identity, ...extra] = process.argv.slice(2);
if (
  !output || !isAbsolute(output) || extra.length > 0 ||
  (option !== undefined && (option !== "--sign-dylib-identity" || !identity?.trim()))
) {
  throw new Error("Usage: bun apps/agentswitchboard-tui/build.ts <absolute output path> [--sign-dylib-identity <identity>]");
}

// Bun extracts file imports at runtime. Library Validation checks the signature
// on those bytes separately from the enclosing executable's signature.
function signedDylibs(directory: string, signingIdentity: string): Bun.BunPlugin {
  const copies = new Map<string, string>();
  return {
    name: "signed-dylibs",
    setup(build): void {
      build.onResolve({ filter: /\.dylib$/ }, ({ path, resolveDir }) => {
        const source = Bun.resolveSync(path, resolveDir);
        const existing = copies.get(source);
        if (existing) return { path: existing };

        const copy = join(directory, `${copies.size}-${basename(source)}`);
        copyFileSync(source, copy);
        const signed = spawnSync(
          "codesign",
          ["--force", "--sign", signingIdentity, "--timestamp=none", copy],
          { encoding: "utf8" },
        );
        if (signed.status !== 0) {
          throw new Error(`Failed to sign ${basename(source)}: ${signed.error?.message ?? signed.stderr}`);
        }
        copies.set(source, copy);
        return { path: copy };
      });
    },
  };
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
      const files = Object.fromEntries(
        stage1PluginSourceFiles.map((relativePath) => [
          relativePath,
          readFileSync(join(pluginsRoot, relativePath), "utf8"),
        ]),
      );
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
const plugins: Bun.BunPlugin[] = [offlinePluginRuntime, embeddedStage1PluginFiles, createSolidTransformPlugin()];
let directory: string | undefined;
try {
  if (process.platform === "darwin" && identity) {
    directory = mkdtempSync(join(dirname(output), "signed-dylibs-"));
    plugins.push(signedDylibs(directory, identity));
  }
  const result = await Bun.build({
    entrypoints: [entrypoint],
    plugins,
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
} finally {
  if (directory) rmSync(directory, { recursive: true, force: true });
}
