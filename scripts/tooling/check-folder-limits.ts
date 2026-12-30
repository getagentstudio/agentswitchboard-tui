import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, isAbsolute, posix, relative, resolve, sep } from "node:path";

export interface FolderFileCountConfig {
  readonly maxSrcRootFiles: number;
  readonly maxSubfolderFiles: number;
  readonly excludeUnitTestSiblings: boolean;
  readonly sourceExtensions: readonly string[];
  readonly baselineRelativePath: string;
  readonly blessCommand: string;
  readonly excludedTopLevelDirectories: readonly string[];
  readonly excludedDirectorySegments: readonly string[];
}

export const folderFileCountConfig: FolderFileCountConfig = {
  maxSrcRootFiles: 8,
  maxSubfolderFiles: 16,
  excludeUnitTestSiblings: true,
  sourceExtensions: [".rs", ".ts", ".tsx"],
  baselineRelativePath: "architecture/folder-file-count-baseline.json",
  blessCommand: "bun run scripts/tooling/check-folder-limits.ts --bless",
  excludedTopLevelDirectories: ["docs", "tmp", ".agents", ".claude", "review"],
  excludedDirectorySegments: [
    "generated",
    "__generated__",
    "vendor",
    "vendors",
    "target",
    "node_modules",
    "dist",
    "build",
    "test-fixtures",
  ],
};

type FolderCounts = Readonly<Record<string, number>>;
type FolderLimits = Pick<
  FolderFileCountConfig,
  "maxSrcRootFiles" | "maxSubfolderFiles" | "excludeUnitTestSiblings"
>;

interface FolderBaseline {
  readonly folders: FolderCounts;
  readonly limits?: FolderLimits;
}

interface SourceFolder {
  readonly kind: "src-root" | "subfolder";
  readonly files: string[];
}

interface FolderEvaluation {
  readonly foldersChecked: number;
  readonly overLimit: FolderCounts;
  readonly errors: readonly string[];
  readonly shrinkErrors: readonly string[];
  readonly warnings: readonly string[];
}

function groupSourceFiles(
  paths: readonly string[],
  config: FolderFileCountConfig,
): Map<string, SourceFolder> {
  const folders = new Map<string, SourceFolder>();
  for (const path of [...new Set(paths)].sort()) {
    if (!config.sourceExtensions.some((suffix) => path.endsWith(suffix))) continue;
    const directory = posix.dirname(path);
    const segments = directory.split("/");
    if (
      directory === "." ||
      config.excludedTopLevelDirectories.includes(segments[0] ?? "") ||
      segments.some((segment) => config.excludedDirectorySegments.includes(segment))
    )
      continue;
    const srcIndex = segments.indexOf("src");
    const inTests = segments.includes("tests");
    if (!inTests && srcIndex === -1) continue;
    const base = posix.basename(path);
    if (
      !inTests &&
      config.excludeUnitTestSiblings &&
      (base.endsWith("_test.rs") || /\.(?:test|spec)\.(?:ts|tsx)$/u.test(base))
    )
      continue;

    const folder: SourceFolder = folders.get(directory) ?? {
      kind: !inTests && srcIndex === segments.length - 1 ? "src-root" : "subfolder",
      files: [],
    };
    folder.files.push(base);
    folders.set(directory, folder);
  }
  return folders;
}

function compareAscii(left: string, right: string): number {
  return left < right ? -1 : left > right ? 1 : 0;
}

function sharedPrefixes(files: readonly string[]): string {
  const frequencies = new Map<string, number>();
  for (const file of files) {
    if (["mod.rs", "lib.rs", "main.rs", "index.ts", "index.tsx"].includes(file)) continue;
    const stem = posix.parse(file).name;
    const separator = stem.search(/[_-]/u);
    const token = separator < 0 ? stem.match(/^[A-Za-z][a-z0-9]*/u)?.[0] : stem.slice(0, separator);
    if (!token) continue;
    const prefix = token.toLowerCase();
    frequencies.set(prefix, (frequencies.get(prefix) ?? 0) + 1);
  }
  return (
    [...frequencies]
      .filter(([, count]) => count >= 2)
      .sort(([left, a], [right, b]) => b - a || compareAscii(left, right))
      .slice(0, 3)
      .map(([prefix, count]) => `${JSON.stringify(prefix).slice(1, -1)}_* (${count})`)
      .join(", ") || "(none)"
  );
}

export function evaluateFolderFileCounts(
  paths: readonly string[],
  baseline: FolderCounts = {},
  config: FolderFileCountConfig = folderFileCountConfig,
): FolderEvaluation {
  const folders = groupSourceFiles(paths, config);
  const overLimit: Record<string, number> = {};
  const errors: string[] = [];
  const shrinkErrors: string[] = [];
  const warnings: string[] = [];
  const remediation = `Record the lower baseline with: ${config.blessCommand}`;

  for (const [directory, { kind, files }] of folders) {
    const count = files.length;
    const limit = kind === "src-root" ? config.maxSrcRootFiles : config.maxSubfolderFiles;
    if (count <= limit) continue;
    overLimit[directory] = count;
    const previous = baseline[directory];
    const label = `${JSON.stringify(directory)} (${kind})`;
    if (previous !== undefined && count < previous) {
      shrinkErrors.push(
        `Folder file count error: ${label} shrank from baseline ${previous} to ${count} (limit ${limit}). ${remediation}`,
      );
      continue;
    }
    const allowance = previous === undefined ? "" : `, baseline ${previous}`;
    const details = `${label} has ${count} files (limit ${limit}${allowance}). Shared prefixes: ${sharedPrefixes(files)}.`;
    if (count === previous) warnings.push(`Folder file count warning: ${details}`);
    else
      errors.push(
        `Folder file count error: ${details} Split into subfolders. Do not raise the baseline.`,
      );
  }
  for (const [directory, previous] of Object.entries(baseline).sort(([a], [b]) =>
    compareAscii(a, b),
  )) {
    if (Object.hasOwn(overLimit, directory)) continue;
    const current = folders.get(directory)?.files.length ?? 0;
    shrinkErrors.push(
      `Folder file count error: ${JSON.stringify(directory)} is no longer over the limit (baseline ${previous}, now ${current}). ${remediation}`,
    );
  }
  return { foldersChecked: folders.size, overLimit, errors, shrinkErrors, warnings };
}

function baselineObject(
  raw: unknown,
  field: string,
  allowed?: readonly string[],
): Record<string, unknown> {
  if (!raw || typeof raw !== "object" || Array.isArray(raw))
    throw new Error(`Expected object for ${field}`);
  for (const key of Object.keys(raw)) {
    if (!key || (allowed && !allowed.includes(key)))
      throw new Error(`Invalid ${field} key: ${JSON.stringify(key)}`);
  }
  return Object.fromEntries(Object.entries(raw));
}

function positiveCount(value: unknown, field: string): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value <= 0)
    throw new Error(`Expected a positive safe integer for ${JSON.stringify(field)}`);
  return value;
}

function parseBaseline(contents: string): FolderBaseline {
  const raw = baselineObject(JSON.parse(contents), "baseline", ["folders", "limits"]);
  const entries = Object.entries(baselineObject(raw.folders, "folders"));
  const folders = Object.fromEntries(
    entries.map(([key, count]) => [key, positiveCount(count, key)]),
  );
  if (raw.limits === undefined) return { folders };
  const limits = baselineObject(raw.limits, "limits", [
    "maxSrcRootFiles",
    "maxSubfolderFiles",
    "excludeUnitTestSiblings",
  ]);
  if (typeof limits.excludeUnitTestSiblings !== "boolean")
    throw new Error("Expected boolean for excludeUnitTestSiblings");
  return {
    folders,
    limits: {
      excludeUnitTestSiblings: limits.excludeUnitTestSiblings,
      maxSrcRootFiles: positiveCount(limits.maxSrcRootFiles, "maxSrcRootFiles"),
      maxSubfolderFiles: positiveCount(limits.maxSubfolderFiles, "maxSubfolderFiles"),
    },
  };
}

function readBaseline(path: string): FolderBaseline | undefined {
  try {
    return parseBaseline(readFileSync(path, "utf8"));
  } catch (error) {
    if (error instanceof Error && "code" in error && error.code === "ENOENT") return undefined;
    throw new Error(`Cannot read baseline ${JSON.stringify(path)}: ${String(error)}`);
  }
}

function proposedBaseline(counts: FolderCounts): FolderBaseline {
  const { excludeUnitTestSiblings, maxSrcRootFiles, maxSubfolderFiles } = folderFileCountConfig;
  const folders = Object.fromEntries(Object.entries(counts).sort(([a], [b]) => compareAscii(a, b)));
  return { folders, limits: { excludeUnitTestSiblings, maxSrcRootFiles, maxSubfolderFiles } };
}

function writeBaseline(path: string, baseline: FolderBaseline): void {
  const text = JSON.stringify(baseline, null, 2).replace(
    /[\u007f-\uffff]/g,
    (character) => `\\u${character.charCodeAt(0).toString(16).padStart(4, "0")}`,
  );
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, `${text}\n`);
}

function gitOutput(root: string, args: readonly string[]): string {
  return execFileSync("git", args, {
    cwd: root,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: "pipe",
  });
}

function gitPaths(root: string): string[] {
  const listed = gitOutput(root, ["ls-files", "--cached", "--others", "--exclude-standard", "-z"]);
  const deleted = new Set(gitOutput(root, ["ls-files", "--deleted", "-z"]).split("\0"));
  return listed.split("\0").filter((path) => path && !deleted.has(path));
}

function readBaseBaseline(root: string, path: string, ref: string): FolderBaseline | undefined {
  const gitPath = relative(root, path).split(sep).join("/");
  if (!gitPath || gitPath.startsWith("..") || isAbsolute(gitPath))
    throw new Error("--base-ref requires a baseline path inside the repository");
  gitOutput(root, ["cat-file", "-e", `${ref}^{commit}`]);
  const object = `${ref}:${gitPath}`;
  const probe = spawnSync("git", ["cat-file", "-e", object], { cwd: root });
  if (probe.error) throw probe.error;
  if (probe.status !== 0) {
    // Only an absent tree entry permits the first merge to bootstrap a baseline.
    const entry = gitOutput(root, ["--literal-pathspecs", "ls-tree", "-z", ref, "--", gitPath]);
    if (entry === "") return undefined;
    throw new Error(`Cannot read base baseline ${JSON.stringify(object)}`);
  }
  return parseBaseline(gitOutput(root, ["show", object]));
}

function compareFolderLimits(
  previous: FolderLimits,
  current: FolderLimits,
  source: string,
): Pick<FolderEvaluation, "errors" | "shrinkErrors"> {
  const errors: string[] = [];
  const shrinkErrors: string[] = [];
  for (const key of ["maxSrcRootFiles", "maxSubfolderFiles", "excludeUnitTestSiblings"] as const) {
    if (current[key] === previous[key]) continue;
    const relaxed = key === "excludeUnitTestSiblings" ? current[key] : current[key] > previous[key];
    const change = `${key} changed from ${previous[key]} to ${current[key]} (${source}).`;
    if (relaxed) {
      errors.push(`Folder file count baseline error: ${change} Do not relax the limits.`);
    } else {
      shrinkErrors.push(
        `Folder file count baseline error: ${change} Record the tighter limits with: ${folderFileCountConfig.blessCommand}`,
      );
    }
  }
  return { errors, shrinkErrors };
}

function compareBaseFolders(
  ref: string,
  base: FolderBaseline,
  candidate: FolderBaseline,
): string[] {
  const errors: string[] = [];
  for (const [directory, count] of Object.entries(candidate.folders)) {
    const prior = base.folders[directory];
    const label = `Folder file count baseline error: ${JSON.stringify(directory)}`;
    if (!Object.hasOwn(base.folders, directory))
      errors.push(
        `${label} was added to the baseline (${count}) compared to ${ref}. Do not add new folders to the baseline.`,
      );
    else if (prior !== undefined && count > prior)
      errors.push(
        `${label} raised its baseline from ${prior} to ${count} compared to ${ref}. Do not raise the baseline.`,
      );
  }
  return errors;
}

interface CheckOptions {
  readonly bless: boolean;
  readonly baselinePath: string;
  readonly baseRef: string | undefined;
}

function parseOptions(args: readonly string[]): CheckOptions | undefined {
  let bless = process.env.ARCHITECTURE_BLESS === "1";
  let baselinePath = folderFileCountConfig.baselineRelativePath;
  let baseRef: string | undefined;
  for (let index = 0; index < args.length; index++) {
    const flag = args[index];
    if (flag === "--bless") {
      bless = true;
      continue;
    }
    const value = args[++index];
    if (!value || value.startsWith("-")) return undefined;
    if (flag === "--baseline") baselinePath = value;
    else if (flag === "--base-ref") baseRef = value;
    else return undefined;
  }
  return { bless, baselinePath, baseRef };
}

export function main(args: readonly string[] = process.argv.slice(2)): number {
  const options = parseOptions(args);
  if (!options) {
    console.error(
      "Usage: bun run scripts/tooling/check-folder-limits.ts [--bless] [--baseline <path>] [--base-ref <rev>]",
    );
    return 2;
  }
  try {
    const root = gitOutput(process.cwd(), ["rev-parse", "--show-toplevel"]).replace(/\n$/u, "");
    const path = resolve(root, options.baselinePath);
    const { baseRef, bless } = options;
    const base = baseRef ? readBaseBaseline(root, path, baseRef) : undefined;
    const baseline = readBaseline(path);
    const result = evaluateFolderFileCounts(gitPaths(root), baseline?.folders);
    const candidate = bless ? proposedBaseline(result.overLimit) : baseline;
    const errors: string[] = [];
    if (baseline?.limits) {
      const parity = compareFolderLimits(
        baseline.limits,
        folderFileCountConfig,
        "live config vs working baseline",
      );
      errors.push(...parity.errors);
      if (!bless) errors.push(...parity.shrinkErrors);
    }
    if (base && baseRef) {
      if (!baseline)
        errors.push(
          `Folder file count baseline error: ${JSON.stringify(options.baselinePath)} was deleted compared to ${baseRef}.`,
        );
      if (candidate) errors.push(...compareBaseFolders(baseRef, base, candidate));
      if (base.limits) {
        if (baseline?.limits) {
          errors.push(
            ...compareFolderLimits(base.limits, baseline.limits, `working baseline vs ${baseRef}`)
              .errors,
          );
        } else if (baseline) {
          errors.push(
            `Folder file count baseline error: limits were removed compared to ${baseRef}.`,
          );
        }
        errors.push(
          ...compareFolderLimits(base.limits, folderFileCountConfig, `live config vs ${baseRef}`)
            .errors,
        );
      }
    }

    if (!bless) {
      for (const warning of result.warnings) console.error(warning);
      errors.push(...result.errors, ...result.shrinkErrors);
    } else if (baseline || base) {
      errors.push(...result.errors);
    }
    if (errors.length > 0) {
      for (const error of errors) console.error(error);
      return 1;
    }
    if (bless && candidate) {
      writeBaseline(path, candidate);
      console.log(
        `Wrote ${Object.keys(candidate.folders).length} over-limit folders to ${JSON.stringify(options.baselinePath)}.`,
      );
    }
    console.log(`Folder file count check passed: ${result.foldersChecked} folders.`);
    return 0;
  } catch (error) {
    console.error(
      `Folder file count check failed: ${error instanceof Error ? error.message : String(error)}`,
    );
    return 2;
  }
}

if (import.meta.main) process.exitCode = main();
