import { copyFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { archiveReceipt, digest, nativeNotices, run } from "./build-opentui-novideo";

export const opencodeCommit = "224ee6e2b793f63aec5e52a31f3a96ae7349a738";
export const target = "aarch64-apple-darwin";
export const binaries = ["agstui", "agstui-ui", "agentstudio-daemon", "agentstudio-gateway"];
export const manifests = ["tui-cdhash-manifest.json", "tui-cdhash-manifest.sig.json"];
export const selections = { "self_cell@1.3.0": "Apache-2.0", "r-efi@6.0.0": "Apache-2.0" };
export const noticePaths = [
  "LICENSE-OPENCODE",
  "THIRD_PARTY_NOTICES.md",
  "rust/THIRD-PARTY-NOTICES.txt",
  "rust/RUST-LIBRARY-NOTICES.html",
  "queries/QUERY-NOTICES.md",
  ...nativeNotices.map((name) => "opentui/" + name),
  ...(existsSync("LICENSE") ? ["LICENSE-AGENTSWITCHBOARD-TUI"] : []),
]
  .map((name) => "licenses/" + name)
  .sort();
export const inventory = [...binaries, ...manifests, ...noticePaths].sort();
export const cargo = process.env.GITHUB_ACTIONS === "true" ? "cargo" : "mbx";
const vendor = "vendors/opencode";
const queryManifest = vendor + "/packages/cli-rs/assets/queries/manifest.json";
const sysroot = () => join(run(["rustc", "--print", "sysroot"]), "share/doc/rust");
const read = (file: string) => readFileSync(file, "utf8");
const licenseText =
  /Permission is hereby granted|Permission to use, copy, modify|Redistribution and use in source|TERMS AND CONDITIONS FOR USE, REPRODUCTION|provided ['‘]as-is['’]|CC0 1.0 Universal|Community Data License Agreement|This is free and unencumbered software/i;
const candidateNames = ["LICENSE", "LICENSE.md", "LICENSE.txt", "LICENSE-MIT", "LICENSE-APACHE", "COPYING"];

interface Package {
  name: string;
  version: string;
  source: string | null;
  repository: string | null;
  license: string | null;
  manifest_path: string;
}
export function releaseGraph() {
  const result = new Map<string, Package>();
  for (const [manifest, packages] of [
    ["Cargo.toml", ["agstui-launcher", "agentstudio-gateway", "agentstudio-daemon"]],
    ["ui-rs/Cargo.toml", ["agstui-native-ui"]],
  ] as const) {
    const args = ["--locked", "--manifest-path", manifest];
    const graph: { packages: Package[] } = JSON.parse(
      run([cargo, "metadata", ...args, "--format-version", "1", "--filter-platform", target]),
    );
    const byId = new Map(graph.packages.map((p) => [p.name + " v" + p.version, p]));
    const lines = run([
      cargo,
      "tree",
      ...args,
      "--target",
      target,
      "--no-default-features",
      "-e",
      "normal",
      "--prefix",
      "none",
      "-f",
      "{p}",
      ...packages.flatMap((p) => ["-p", p]),
    ]);
    for (const line of lines.split("\n").filter(Boolean)) {
      const id = line.split(" (")[0];
      const pkg = byId.get(id);
      if (!pkg) throw new Error("L5 missing metadata " + line);
      if (pkg.source || pkg.manifest_path.startsWith(resolve(vendor) + "/")) {
        if (!pkg.license) throw new Error("L5 missing license " + id);
        result.set(id, pkg);
      }
    }
  }
  return result;
}

async function remoteTexts(base: string) {
  const texts: string[] = [];
  const raw = base.replace(
    /^https:\/\/github.com\/([^/]+\/[^/]+)\/raw\//,
    "https://raw.githubusercontent.com/$1/",
  );
  for (const name of candidateNames) {
    const response = await fetch(raw + "/" + name, { signal: AbortSignal.timeout(20000) });
    if (response.ok) {
      const text = await response.text();
      if (licenseText.test(text)) texts.push(text);
    }
  }
  return texts;
}

async function packageTexts(pkg: Package, apache: string) {
  if (!pkg.source) return [read(vendor + "/LICENSE")];
  const cwd = dirname(pkg.manifest_path);
  const paths = [...new Bun.Glob("**/*").scanSync({ cwd, onlyFiles: true })]
    .filter(
      (file) =>
        /^(un)?licen[sc]e|^copying|^copyright|^notice/i.test(basename(file)) &&
        !/\.(rs|toml|json|png|jpg|gz|zip)$/i.test(file) &&
        !(pkg.name === "opentui-sys" && basename(file) === "LICENSE-FFMPEG"),
    )
    .sort();
  const texts = paths.map((file) => read(join(cwd, file)).trim()).filter(Boolean);
  if (!licenseText.test(texts.join("\n"))) {
    const vcs = join(cwd, ".cargo_vcs_info.json");
    const commit = pkg.source.startsWith("git+")
      ? pkg.source.split("#")[1]
      : existsSync(vcs)
        ? JSON.parse(read(vcs)).git.sha1
        : undefined;
    const repo = pkg.repository?.match(/^https:\/\/github.com\/([^/]+\/[^/]+?)(?:\.git)?(?:\/|$)/)?.[1];
    const overrides: Record<string, string> = {
      "tree-sitter-diff@0.1.0":
        "tree-sitter-grammars/tree-sitter-diff/4867e8470e1b0ad7364c4e3ffab762c361bbb635",
      "tree-sitter-vim@0.4.0":
        "tree-sitter-grammars/tree-sitter-vim/052279cd5e1d73b075640c64cef97e7bdcd32611",
    };
    const source = overrides[pkg.name + "@" + pkg.version] || (commit && repo ? repo + "/" + commit : null);
    if (source) texts.push(...(await remoteTexts("https://raw.githubusercontent.com/" + source)));
    if (
      !licenseText.test(texts.join("\n")) &&
      /^(Zlib OR Apache-2.0 OR MIT|MIT OR Apache-2.0|Apache-2.0 OR MIT|Apache-2.0)$/.test(pkg.license ?? "")
    ) {
      texts.push("Apache-2.0 selected for " + pkg.name, apache);
    }
  }
  if (!licenseText.test(texts.join("\n")))
    throw new Error("L5 missing license text for " + pkg.name + " " + pkg.version);
  return texts;
}
export async function rustNotices() {
  const packages = releaseGraph();
  const apache = read(join(sysroot(), "licenses/Apache-2.0.txt"));
  const sections = new Map<string, Set<string>>();
  const pending = [...packages];
  async function worker() {
    for (let entry = pending.pop(); entry; entry = pending.pop()) {
      const [id, pkg] = entry;
      const texts = await packageTexts(pkg, apache);
      const selection = Object.entries(selections).find(([key]) => key === pkg.name + "@" + pkg.version)?.[1];
      if (selection) texts.push(apache);
      for (const text of texts) {
        const users = sections.get(text) ?? new Set<string>();
        users.add(id + " — " + pkg.license + (selection ? " (selected " + selection + ")" : ""));
        sections.set(text, users);
      }
    }
  }
  await Promise.all(Array.from({ length: 6 }, worker));
  return [
    "Rust dependencies for " + target,
    ...[...sections].map(([text, users]) => [...users].sort().join("\n") + "\n\n" + text).sort(),
  ].join("\n\n" + "=".repeat(80) + "\n\n");
}

export async function queryNotices() {
  const queries: { filetype: string; sources: string[] }[] = JSON.parse(read(queryManifest));
  const bases = new Set(
    queries.flatMap((q) =>
      q.sources.filter((s) => s.startsWith("https://")).map((s) => s.split("/queries/")[0]),
    ),
  );
  const texts = await Promise.all(
    [...bases].sort().map(async (base) => {
      const licenses = await remoteTexts(base);
      if (!licenses.length) throw new Error("L5 missing query attribution " + base);
      return [base, ...licenses].join("\n\n");
    }),
  );
  return [
    "# Highlight queries",
    "OpenTUI assets are covered by opentui/LICENSE.",
    ...queries.map((q) => "## " + q.filetype + "\n" + q.sources.join("\n")),
    ...texts,
  ].join("\n\n");
}
export function writeManifest(root: string, version: string, directory: string) {
  if (!/^v\d+\.\d+\.\d+$/.test(version)) throw new Error("Release tag required");
  const sha512 = Object.fromEntries(inventory.map((name) => [name, digest(join(root, name))]));
  const manifest = {
    releaseVersion: version,
    target,
    opencodeCommit,
    opentuiReceipt: archiveReceipt(directory),
    disjunctiveSelections: selections,
    sha512,
  };
  writeFileSync(join(root, "licenses/distribution-manifest.json"), JSON.stringify(manifest, null, 2) + "\n");
}

if (import.meta.main) {
  const directory = process.env.OPENTUI_LIB_DIR;
  if (!directory) throw new Error("OPENTUI_LIB_DIR required");
  const root = resolve(process.argv[2] || "bundle");
  const out = join(root, "licenses");
  for (const sub of ["rust", "queries", "opentui"]) mkdirSync(join(out, sub), { recursive: true });
  if (run(["git", "-C", vendor, "rev-parse", "HEAD"]) !== opencodeCommit)
    throw new Error("L5 stale vendor reference");
  copyFileSync(vendor + "/LICENSE", join(out, "LICENSE-OPENCODE"));
  if (existsSync("LICENSE")) copyFileSync("LICENSE", join(out, "LICENSE-AGENTSWITCHBOARD-TUI"));
  const repoNotice = existsSync("THIRD_PARTY_NOTICES.md") ? read("THIRD_PARTY_NOTICES.md") : "";
  const header =
    "# Third-party notices\n\nOpenCode commit " +
    opencodeCommit +
    " (MIT, see LICENSE-OPENCODE).\n\nSee rust/ for Rust dependencies and the standard library, queries/ for highlighting queries, and opentui/ for the video-disabled native build.\n";
  writeFileSync(
    join(out, "THIRD_PARTY_NOTICES.md"),
    header + repoNotice.replaceAll(/521ceac004e5[a-f0-9]*/g, opencodeCommit),
  );
  for (const name of nativeNotices)
    copyFileSync(join(directory, "licenses", name), join(out, "opentui", name));
  copyFileSync(join(sysroot(), "COPYRIGHT-library.html"), join(out, "rust/RUST-LIBRARY-NOTICES.html"));
  const [rust, queries] = await Promise.all([rustNotices(), queryNotices()]);
  writeFileSync(join(out, "rust/THIRD-PARTY-NOTICES.txt"), rust);
  writeFileSync(join(out, "queries/QUERY-NOTICES.md"), queries);
  writeManifest(root, process.env.GITHUB_REF_NAME || "", directory);
}
