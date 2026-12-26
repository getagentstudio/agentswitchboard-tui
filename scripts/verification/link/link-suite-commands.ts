/**
 * The Cargo commands of one link run. Only the first may compile. Asking Cargo for the listing
 * and again for the run lets it rebuild in between whenever it finds a unit stale, for example
 * after build storage was cleaned up, and the run then observes other executables than the ones
 * that were fenced. So the build is described once, and the listing and the run both take their
 * executables from that description.
 */
import { join } from "node:path";
import { cargoCommand, type ExecutableLookup } from "../cargo-command.ts";

const packages = ["agentstudio-link-wire", "agentstudio-link-core", "agentstudio-link-quiche"];

export interface LinkSuiteCommands {
  /** Prints the workspace's Cargo metadata, to be saved at `cargoMetadata`. */
  readonly metadata: readonly string[];
  /** Compiles the suites and prints their executables, to be saved at `binaries`. */
  readonly build: readonly string[];
  readonly list: readonly string[];
  readonly run: readonly string[];
  readonly cargoMetadata: string;
  readonly binaries: string;
}

export function linkSuiteCommands(output: string, findExecutable?: ExecutableLookup): LinkSuiteCommands {
  const cargoMetadata = join(output, "cargo-metadata.json");
  const binaries = join(output, "nextest-binaries.json");
  const selected = [...packages.flatMap((name) => ["-p", name]), "--features", "test-support"];
  const built = ["--cargo-metadata", cargoMetadata, "--binaries-metadata", binaries];
  const nextest = (...args: string[]): string[] => cargoCommand(["nextest", ...args], findExecutable);
  return {
    metadata: ["cargo", "metadata", "--format-version", "1"],
    build: nextest("list", ...selected, "--list-type", "binaries-only", "--message-format", "json"),
    list: nextest("list", ...built, "--message-format", "json"),
    run: nextest(
      "run",
      ...built,
      "--no-fail-fast",
      "--no-tests",
      "fail",
      "--color",
      "never",
      "--success-output",
      "final",
    ),
    cargoMetadata,
    binaries,
  };
}
