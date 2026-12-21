/** Finds an executable on PATH, as `Bun.which` does; `null` when absent. */
export type ExecutableLookup = (name: string) => string | null;

/**
 * The arguments after `cargo` for one Cargo subcommand: prefixed with `gc`
 * where the cargo-gc plugin is installed (it prunes stale build output on
 * developer machines), unchanged where it is not, such as CI runners.
 */
export function cargoArgs(
  args: readonly string[],
  findExecutable: ExecutableLookup = (name) => Bun.which(name),
): string[] {
  return findExecutable("cargo-gc") === null ? [...args] : ["gc", ...args];
}

/** The full Cargo command line for one subcommand, `cargo` first; see {@link cargoArgs}. */
export function cargoCommand(args: readonly string[], findExecutable?: ExecutableLookup): string[] {
  return ["cargo", ...cargoArgs(args, findExecutable)];
}
