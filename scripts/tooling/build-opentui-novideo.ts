import { copyFileSync, mkdirSync, mkdtempSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { createHash } from "node:crypto";

export const nativeCommit = "514532afbe14fa133a3ad3ec381d7d5053b72e52";
export const zigVersion = "0.17.1";
export const stockDigest = "dfac96aa3cac5feb4050755a1b19e172f928e021f199a8c25607fba94dcb2e9b";
export const nativeNotices = [
  "LICENSE",
  "LICENSE-ZLIB",
  "LICENSE-YOGA",
  "LICENSE-ZIG",
  "LICENSE-LLVM",
  "LICENSE-GDTOA",
  "LICENSE-MINGW-W64",
  "LICENSE-GHOSTTY",
  "LICENSE-WUFFS",
  "LICENSE-STB",
  "LICENSE-LIBWEBP",
  "AUTHORS-LIBWEBP",
  "PATENTS-LIBWEBP",
  "LICENSE-LCMS2",
];
export function run(cmd: string[], cwd = process.cwd()) {
  const result = Bun.spawnSync(cmd, { cwd, stderr: "inherit", maxBuffer: 256 * 1024 * 1024 });
  if (result.exitCode !== 0) throw new Error(`Failed ${cmd.join(" ")} (${result.exitCode})`);
  return result.stdout.toString().trim();
}
export function digest(file: string, algorithm: "sha256" | "sha512" = "sha512") {
  return createHash(algorithm).update(readFileSync(file)).digest("hex");
}
export function archiveReceipt(directory: string) {
  let hash = 0xcbf29ce484222325n;
  for (const byte of readFileSync(join(directory, "opentui.h"))) {
    hash = BigInt.asUintN(64, (hash ^ BigInt(byte)) * 0x100000001b3n);
  }
  if (hash !== 0xc5a63b9a0c654658n) throw new Error("L3 OpenTUI header mismatch");
  const archive = join(directory, "libopentui.a");
  return {
    commit: nativeCommit,
    version: "0.9.18",
    zig: zigVersion,
    target: "aarch64-apple-darwin",
    flags: ["-Dvideo=false", "-Doptimize=ReleaseFast"],
    header: "0x" + hash.toString(16),
    sha256: digest(archive, "sha256"),
    sha512: digest(archive),
    notices: Object.fromEntries(
      nativeNotices.map((name) => [name, digest(join(directory, "licenses", name))]),
    ),
  };
}

if (import.meta.main) {
  const dest = resolve(process.argv[2] || "tmp/opentui-novideo");
  if (process.platform !== "darwin" || process.arch !== "arm64") throw new Error("Darwin arm64 release only");
  mkdirSync(dest, { recursive: true });
  const work = mkdtempSync(join(dest, "../native-build-"));
  const source = join(work, "opentui");
  run([
    "git",
    "clone",
    "--depth",
    "1",
    "--branch",
    "v0.9.18",
    "https://github.com/anomalyco/opentui.git",
    source,
  ]);
  if (run(["git", "rev-parse", "HEAD"], source) !== nativeCommit) throw new Error("L3 OpenTUI pin changed");
  const native = join(source, "packages/native");
  const zig = process.env.ZIG_BIN || "zig";
  if (
    !readFileSync(join(native, "build.zig.zon"), "utf8").includes(`.minimum_zig_version = "${zigVersion}"`) ||
    run([zig, "version"]) !== zigVersion
  )
    throw new Error("L3 requires Zig " + zigVersion);
  run(["sh", "scripts/prepare-zig-deps.sh"], native);
  run([zig, "build", "-Dvideo=false", "-Doptimize=ReleaseFast"], native);
  for (const name of ["libopentui.a", "opentui.h"])
    copyFileSync(join(native, "lib/aarch64-macos", name), join(dest, name));
  // The digest-checked upstream zip includes notices absent from the Rust package.
  // Its prebuilt archive stays isolated from the linker.
  const stock = join(work, "notices-source");
  run(["bun", "run", "vendors/opencode/packages/cli-rs/script/opentui-native.ts", "--dest", stock]);
  mkdirSync(join(dest, "licenses"));
  for (const name of nativeNotices) copyFileSync(join(stock, "licenses", name), join(dest, "licenses", name));
  const receipt = archiveReceipt(dest);
  if (receipt.sha256 === stockDigest) throw new Error("L3 stock archive");
  await Bun.write(join(dest, "opentui-novideo-receipt.json"), JSON.stringify(receipt, null, 2) + "\n");
  console.log(JSON.stringify(receipt));
}
