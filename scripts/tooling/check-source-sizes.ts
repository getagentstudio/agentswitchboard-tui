import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join, posix } from "node:path";

const limits = { filesInSrc: 8, filesInSubfolder: 16 };
const skipped =
  /(^|\/)(generated|__generated__|vendor|vendors|target|node_modules|dist|build|test-fixtures)\/|^(docs|tmp|\.agents|\.claude|review)\//;

interface FolderSize {
  readonly limit: number;
  readonly size: number;
}

function gitOutput(cwd: string, ...args: string[]): string {
  return execFileSync("git", args, {
    cwd,
    encoding: "utf8",
    stdio: "pipe",
    maxBuffer: 64 * 1024 * 1024,
  });
}

function measure(root: string, revision?: string): Map<string, FolderSize> {
  // Listing paths also counts empty files and tracked files that match ignore rules.
  const workingTree = ["ls-files", "--cached", "--others", "--exclude-standard", "-z", "--"];
  const paths =
    revision === undefined
      ? gitOutput(root, ...workingTree, "*.rs", "*.ts", "*.tsx")
      : gitOutput(root, "ls-tree", "-r", "--name-only", "-z", revision);
  const folders = new Map<string, FolderSize>();
  for (const path of new Set(paths.split("\0"))) {
    if (!/\.(?:rs|tsx?)$/u.test(path) || skipped.test(path) || !/(^|\/)(src|tests)\//u.test(path))
      continue;
    const inTests = path.startsWith("tests/") || path.includes("/tests/");
    const baseName = posix.basename(path);
    if (!inTests && (baseName.endsWith("_test.rs") || /\.(?:test|spec)\.tsx?$/u.test(baseName)))
      continue;
    if (revision === undefined && !existsSync(join(root, path))) continue;
    const dir = posix.dirname(path);
    const srcRoot = posix.basename(dir) === "src" && !inTests;
    const limit = srcRoot ? limits.filesInSrc : limits.filesInSubfolder;
    folders.set(dir, { limit, size: (folders.get(dir)?.size ?? 0) + 1 });
  }
  return folders;
}

function main(args: readonly string[]): number {
  if (args.length > 1 || args[0]?.startsWith("-") || args[0] === "") {
    console.error("Usage: bun run scripts/tooling/check-source-sizes.ts [base-rev]");
    return 2;
  }
  try {
    const root = gitOutput(process.cwd(), "rev-parse", "--show-toplevel").replace(/\n$/u, "");
    const base = args[0] ?? gitOutput(root, "merge-base", "origin/main", "HEAD").trim();
    if (args[0]) gitOutput(root, "cat-file", "-e", `${base}^{commit}`);
    const before = measure(root, base);
    const now = measure(root);
    let failed = false;
    for (const [name, { limit, size }] of [...now].sort(([a], [b]) =>
      a < b ? -1 : a > b ? 1 : 0,
    )) {
      const earlier = before.get(name)?.size ?? 0;
      if (size > limit && size > earlier) {
        failed = true;
        console.error(
          `error: ${name} has ${size} files, before ${earlier}, limit ${limit}. Move code to its own folder or crate.`,
        );
      }
    }
    if (failed) return 1;
    console.log(`Source sizes are fine (${now.size} checked).`);
    return 0;
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    return 2;
  }
}

if (import.meta.main) process.exitCode = main(process.argv.slice(2));
