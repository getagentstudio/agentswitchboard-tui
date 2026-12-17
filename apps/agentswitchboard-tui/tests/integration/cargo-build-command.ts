/** Finds an executable on PATH, as `Bun.which` does; `null` when absent. */
export type ExecutableLookup = (name: string) => string | null;

/**
 * The Cargo command that builds one workspace package: `cargo gc build` where
 * the cargo-gc plugin is installed (it prunes stale build output on developer
 * machines), plain `cargo build` where it is not, such as CI runners.
 */
export function cargoBuildCommand(
  packageName: string,
  findExecutable: ExecutableLookup = (name) => Bun.which(name),
): string[] {
  const subcommand = findExecutable("cargo-gc") === null ? ["build"] : ["gc", "build"];
  return ["cargo", ...subcommand, "-p", packageName];
}
