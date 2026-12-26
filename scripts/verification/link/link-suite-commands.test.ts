import { expect, test } from "bun:test";
import { linkSuiteCommands } from "./link-suite-commands.ts";

test("only the build selects packages, and the listing and the run share its executables", (): void => {
  for (const [gc, prefix] of [
    ["/bin/cargo-gc", ["cargo", "gc", "nextest"]],
    [null, ["cargo", "nextest"]],
  ] as const) {
    const { build, list, run, cargoMetadata, binaries } = linkSuiteCommands("/out", () => gc);
    // The same Cargo command in front of all three.
    for (const command of [build, list, run]) expect(command.slice(0, prefix.length)).toEqual([...prefix]);
    const built = ["--cargo-metadata", cargoMetadata, "--binaries-metadata", binaries];
    for (const command of [list, run]) {
      expect(command.slice(prefix.length + 1, prefix.length + 1 + built.length)).toEqual(built);
      // Either option would hand the choice of executables back to Cargo, which may rebuild them.
      expect(command).not.toContain("-p");
      expect(command).not.toContain("--features");
    }
    expect(build).toContain("agentstudio-link-quiche");
    expect(build).toContain("test-support");
  }
});
