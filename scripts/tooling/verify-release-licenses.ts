import { readFileSync, readdirSync, lstatSync } from "node:fs";
import { join, resolve } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { archiveReceipt, digest, nativeNotices, run, stockDigest } from "./build-opentui-novideo";
import {
  binaries,
  cargo,
  inventory,
  noticePaths,
  opencodeCommit,
  releaseGraph,
  selections,
  target,
} from "./generate-release-notices";
import {
  checkAgentCollaborationGitDeps,
  checkCanonicalApacheLicense,
  checkCollaborationMetadataProvenance,
  expectedCollaborationCratesForManifest,
  type MetadataPackageLicense,
} from "./license-boundary-checks";

const hcl = "fad991865fee927dd1de5e172fb3f08ac674d914";
const manifestPath = "licenses/distribution-manifest.json";
const read = (file: string) => readFileSync(file, "utf8");
function requireGate(condition: boolean, reason: string): asserts condition {
  if (!condition) throw new Error(reason);
}
export function checkPins(lock: string) {
  const packages = Bun.TOML.parse(lock);
  requireGate("package" in packages && Array.isArray(packages.package), "L2 malformed Cargo lockfile");
  const grammar = packages.package.filter((pkg) => pkg.name === "tree-sitter-hcl");
  requireGate(grammar.length === 1 && grammar[0].source?.split("#")[1] === hcl, "L2 HCL pin");
  const native = packages.package.filter((pkg) => pkg.name === "opentui-sys");
  requireGate(native.length === 1 && native[0].version === "0.9.18", "L2 OpenTUI version");
}
export function checkLicense(name: string, version: string, license: string | null) {
  if (name === "opentui-sys" && version === "0.9.18" && license === "MIT AND LGPL-2.1-or-later") return;
  if (
    name === "r-efi" &&
    ["5.3.0", "6.0.0"].includes(version) &&
    license === "MIT OR Apache-2.0 OR LGPL-2.1-or-later"
  )
    return;
  if (name === "self_cell" && version === "1.3.0" && license === "Apache-2.0 OR GPL-2.0-only") return;
  requireGate(
    !!license && !/\b(?:A|L)?GPL[-\d]/i.test(license) && !/\bFSL[-\d]/i.test(license),
    "L2 unapproved license " + name,
  );
}
export function checkFirstPartyLicense(name: string, license: string | null, licenseFile: string | null) {
  requireGate(license === "Apache-2.0" && !licenseFile, "L5 first-party license " + name);
}
export function checkOpenCode(notice: string) {
  requireGate(notice.includes(opencodeCommit) && !notice.includes("521ceac004e5"), "L5 stale OpenCode pin");
}

interface CargoMetadataPackage extends MetadataPackageLicense {
  readonly id: string;
  readonly manifest_path: string;
  readonly dependencies: readonly { name: string }[];
}

function checkPolicy(): void {
  checkCanonicalApacheLicense(process.cwd());
  checkAgentCollaborationGitDeps(process.cwd());
  const rootTree = run([
    cargo,
    "tree",
    "--locked",
    "-e",
    "normal,features",
    ...["agentstudio-gateway", "agentstudio-daemon", "agentstudio-router-broker", "agstui-launcher"].flatMap(
      (p) => ["-p", p],
    ),
  ]);
  requireGate(
    !/\b(?:opentui(?:-sys)?|opencode-[\w-]+|ring|ffmpeg[\w-]*) (?:feature|v\d)/i.test(rootTree),
    "L1 root dependencies",
  );
  const tree = run([
    cargo,
    "tree",
    "--manifest-path",
    "ui-rs/Cargo.toml",
    "--locked",
    "-e",
    "normal,features",
  ]);
  requireGate(
    !/opencode-(?:tui|plugin) feature "(?:ts|script)"|\bpsychoscript|\boxc_/i.test(tree),
    "L1 scripting enabled",
  );
  for (const manifest of ["Cargo.toml", "ui-rs/Cargo.toml"]) {
    const metadata: {
      workspace_members: readonly string[];
      packages: readonly CargoMetadataPackage[];
    } = JSON.parse(
      run([cargo, "metadata", "--manifest-path", manifest, "--format-version", "1", "--locked"]),
    );
    checkCollaborationMetadataProvenance(
      manifest,
      metadata.packages,
      expectedCollaborationCratesForManifest(manifest),
    );
    const workspaceMembers = new Set(metadata.workspace_members);
    for (const pkg of metadata.packages) {
      if (pkg.source) checkLicense(pkg.name, pkg.version, pkg.license);
      const member = workspaceMembers.has(pkg.id);
      if (member) checkFirstPartyLicense(pkg.name, pkg.license, pkg.license_file);
      if (member || (!pkg.source && !pkg.manifest_path.startsWith(resolve("vendors") + "/")))
        requireGate(!pkg.dependencies.some((d) => d.name === "ring"), "L1 direct ring " + pkg.name);
    }
  }
  checkWorkspaceCloudFiles(process.cwd());
  checkPins(read("ui-rs/Cargo.lock"));
  requireGate(!read("Cargo.lock").includes('name = "tree-sitter-hcl"'), "L2 root HCL");
  for (const manifest of ["Cargo.toml", "ui-rs/Cargo.toml"])
    run([cargo, "deny", "--manifest-path", manifest, "check"]);
}

// This integration test must name the rejected FSL license.
const cloudCheckExemptFiles = new Set([
  "crates/workspace-architecture-check/tests/integration/manifest_standards.rs",
]);

export function checkWorkspaceCloudFiles(root: string) {
  for (const dir of ["crates", "ui-rs/crates"]) {
    const cwd = join(root, dir);
    for (const relative of new Bun.Glob("**/*.{rs,toml}").scanSync({ cwd, dot: true })) {
      const file = join(dir, relative);
      const source = read(join(root, file));
      if (file.endsWith(".rs"))
        requireGate(!/\bring\s*::|\buse\s+ring\b/.test(source), "L1 direct ring " + file);
      if (!cloudCheckExemptFiles.has(file)) checkCloud(source, file);
    }
  }
  for (const file of ["Cargo.toml", "Cargo.lock", "ui-rs/Cargo.toml", "ui-rs/Cargo.lock"])
    checkCloud(read(join(root, file)), file);
}

export function checkCloud(source: string, file: string) {
  requireGate(
    !/switchboard[-_](?:cloud|server)|org[-_]?vault|agentstudio[-_]server|codex[-_]router[-_]central[-_]server|FSL[-\d]/i.test(
      source,
    ),
    "L7 commercial boundary " + file,
  );
}

export function checkArchive(digest256: string, members: string, symbols: string) {
  const failures: string[] = [];
  if (digest256 === stockDigest) failures.push("L3 stock archive");
  if (!members.trim() || /ffmpeg|avcodec|avformat|avutil|swscale|swresample|h264|hevc|libx264/i.test(members))
    failures.push("L4 forbidden member");
  if (!symbols.trim() || hasVideoSymbols(symbols)) failures.push("L4 forbidden symbol");
  if (!members.includes("video-shim")) failures.push("L4 missing shim");
  if (failures.length) throw new Error(failures.join(", "));
}
function hasVideoSymbols(text: string) {
  return /_(?:avcodec|avformat|av_frame|avutil|sws_|swr_|ff_)/.test(text);
}
export function checkAppleSystemLibs(binaryPath: string, output: string) {
  const [header, ...libraries] = output.trimEnd().split("\n");
  requireGate(header === binaryPath + ":" && libraries.length > 0, "L6 invalid otool listing");
  for (const line of libraries) {
    const path = line
      .trim()
      .match(/^(\S+) \(compatibility version [\d.]+, current version [\d.]+(?:, weak)?\)$/)?.[1];
    requireGate(
      !!path &&
        (path.startsWith("/System/Library/Frameworks/") || path.startsWith("/usr/lib/")) &&
        resolve(path) === path,
      "L6 unexpected linked library " + line.trim(),
    );
  }
}

function assertAppleSystemLibs(binaryPath: string) {
  checkAppleSystemLibs(binaryPath, run(["otool", "-L", binaryPath]));
}

export function checkSigningIdentity(details: string) {
  const lines = details.split("\n");
  const teams = lines.filter((line) => line.startsWith("TeamIdentifier="));
  requireGate(teams.length === 1 && teams[0] === "TeamIdentifier=974QD84WVC", "L6 signing team");
  const directories = lines.filter((line) => line.startsWith("CodeDirectory "));
  const flags = directories[0]?.match(/ flags=0x[\da-f]+\(([^)]*)\)/i)?.[1]?.split(",");
  requireGate(
    directories.length === 1 && ["hard", "kill", "runtime"].every((flag) => flags?.includes(flag)),
    "L6 signing flags",
  );
}

export function checkBinaryNoVideoSymbols(symbols: string): void {
  requireGate(
    /(?:^|\s)_otv_open$/m.test(symbols) && !hasVideoSymbols(symbols),
    "L4 final binary video symbols",
  );
}

export function verifyNative(
  directory: string,
  binary?: string,
  map?: string,
): ReturnType<typeof archiveReceipt> {
  const recorded: unknown = JSON.parse(read(join(directory, "opentui-novideo-receipt.json")));
  const archive = join(directory, "libopentui.a");
  checkArchive(digest(archive, "sha256"), run(["ar", "-t", archive]), run(["nm", archive]));
  const receipt = archiveReceipt(directory);
  requireGate(isDeepStrictEqual(receipt, recorded), "L3 receipt mismatch");
  if (binary && map) {
    assertAppleSystemLibs(binary);
    const linked = read(map);
    const symbols = run(["nm", binary]);
    requireGate(
      /libopentui(?:_sys-[a-f0-9]+\.rlib|\.a)\(video-shim\.o\)/.test(linked) &&
        symbols.includes("_otv_open") &&
        !hasVideoSymbols(linked) &&
        !hasVideoSymbols(symbols),
      "L4 final binary or map",
    );
  }
  return receipt;
}

export function checkInventory(files: string[], sums: string[]) {
  for (const file of noticePaths) requireGate(files.includes(file), "L5 missing " + file);
  const expected = [...inventory, manifestPath].sort();
  requireGate(
    isDeepStrictEqual([...files].sort(), [...expected, "SHA512SUMS"].sort()),
    "L6 archive inventory",
  );
  requireGate(isDeepStrictEqual([...sums].sort(), expected), "L6 SHA512SUMS inventory");
}
function walk(root: string, prefix = ""): string[] {
  return readdirSync(join(root, prefix)).flatMap((name) => {
    const path = join(prefix, name);
    const info = lstatSync(join(root, path));
    requireGate(info.isDirectory() || info.isFile(), "L6 unsupported entry " + path);
    return info.isDirectory() ? walk(root, path) : [path];
  });
}
function verifyBundle(root: string, directory: string, version: string, manifest: string) {
  requireGate(resolve(manifest) === resolve(root, manifestPath), "L6 wrong manifest");
  const hashes = new Map<string, string>();
  const names = read(join(root, "SHA512SUMS"))
    .trimEnd()
    .split("\n")
    .map((line) => {
      const match = /^([a-f0-9]{128})  (.+)$/.exec(line);
      if (!match) throw new Error("L6 malformed digest");
      hashes.set(match[2], match[1]);
      return match[2];
    });
  checkInventory(walk(root), names);
  for (const name of names) {
    const path = join(root, name);
    requireGate(lstatSync(path).size > 0 && digest(path) === hashes.get(name), "L6 digest mismatch " + name);
  }
  const receipt = verifyNative(directory);
  const sha512 = Object.fromEntries(inventory.map((file) => [file, hashes.get(file)]));
  requireGate(
    /^v\d+\.\d+\.\d+$/.test(version) &&
      isDeepStrictEqual(JSON.parse(read(manifest)), {
        releaseVersion: version,
        target,
        opencodeCommit,
        opentuiReceipt: receipt,
        disjunctiveSelections: selections,
        sha512,
      }),
    "L5 manifest mismatch",
  );
  for (const name of nativeNotices)
    requireGate(sha512["licenses/opentui/" + name] === receipt.notices[name], "L5 native text " + name);
  const notice = (path: string) => read(join(root, "licenses", path));
  checkOpenCode(notice("THIRD_PARTY_NOTICES.md"));
  requireGate(
    notice("LICENSE-OPENCODE") === read("vendors/opencode/LICENSE") &&
      run(["git", "-C", "vendors/opencode", "rev-parse", "HEAD"]) === opencodeCommit,
    "L5 OpenCode license",
  );
  requireGate(read("LICENSE") === notice("LICENSE-AGENTSWITCHBOARD-TUI"), "L5 first-party license");
  const rust = notice("rust/THIRD-PARTY-NOTICES.txt");
  for (const [id, pkg] of releaseGraph())
    requireGate(rust.includes(id + " — " + pkg.license), "L5 Rust attribution " + id);
  requireGate(
    digest(join(root, "licenses/rust/RUST-LIBRARY-NOTICES.html")) ===
      digest(join(run(["rustc", "--print", "sysroot"]), "share/doc/rust/COPYRIGHT-library.html")),
    "L5 standard library",
  );
  const queries = notice("queries/QUERY-NOTICES.md");
  const expected: { sources: string[] }[] = JSON.parse(
    read("vendors/opencode/packages/cli-rs/assets/queries/manifest.json"),
  );
  for (const row of expected)
    for (const source of row.sources) requireGate(queries.includes(source), "L5 query " + source);
  for (const file of binaries) {
    const path = join(root, file);
    assertAppleSystemLibs(path);
    run(["codesign", "--verify", "--strict", path]);
    const details = Bun.spawnSync(["codesign", "-dv", "--verbose=4", path]);
    requireGate(details.exitCode === 0, "L6 signature read");
    checkSigningIdentity(details.stderr.toString());
    const result = Bun.spawnSync(["codesign", "-d", "--xml", "--entitlements", "-", path]);
    requireGate(
      result.exitCode === 0 && !/invalid entitlements/i.test(result.stderr.toString()),
      "L6 entitlement read",
    );
    if (result.stdout.length) {
      const decoded = Bun.spawnSync(["plutil", "-convert", "json", "-o", "-", "-"], { stdin: result.stdout });
      requireGate(
        decoded.exitCode === 0 && isDeepStrictEqual(JSON.parse(decoded.stdout.toString()), {}),
        "L6 unexpected entitlements",
      );
    }
  }
}

if (import.meta.main) {
  const option = (key: string) => {
    const index = process.argv.indexOf(key);
    return index < 0 ? undefined : process.argv[index + 1];
  };
  const mode = option("--mode");
  const root = option("--extracted");
  const directory = process.env.OPENTUI_LIB_DIR;
  if (mode === "ci") checkPolicy();
  else if (!directory) throw new Error("OPENTUI_LIB_DIR required");
  else if (mode === "archive") verifyNative(directory);
  else if (mode === "binary" && option("--binary") && option("--link-map"))
    verifyNative(directory, option("--binary"), option("--link-map"));
  else if (root)
    verifyBundle(
      root,
      directory,
      process.env.GITHUB_REF_NAME || "",
      option("--manifest") || join(root, manifestPath),
    );
  else throw new Error("Specify --mode ci, archive, binary with --binary and --link-map, or --extracted");
  console.log("Release checks passed for " + (mode ?? "extracted bundle"));
}
