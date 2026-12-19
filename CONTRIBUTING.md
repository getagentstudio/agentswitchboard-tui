# Contributing to Switchboard TUI

Read [AGENTS.md](AGENTS.md) and [REVIEW.md](REVIEW.md) before editing. Keep
changes focused on the crate or package that owns the behavior. Preserve public
contracts and treat the OpenCode submodule in `vendors/opencode` as read-only.

## Verify your change

Run the checks for the affected paths from the repository root. See
[AUTOMATIONS.md](AUTOMATIONS.md) for setup and additional checks.

- For Rust, run `cargo fmt --all -- --check` and
  `cargo clippy --workspace --all-targets -- -D warnings`. Start with
  `cargo nextest run -p <package>` and run the workspace suite before submitting.
  On Apple Silicon, local debug test binaries run through the repository's
  signed debug runner (see [AGENTS.md](AGENTS.md)); when the external `cargo-gc`
  plugin is installed, prefix `cargo` commands with `cargo gc`.
- For TypeScript, run `bun test`.
- For review tooling, unset `OPENROUTER_API_KEY` and run
  `pnpm --dir review run check`, `pnpm --dir review run lint`,
  `pnpm --dir review run format:check` and `pnpm --dir review test`.

In your pull request, list the commands, exit codes and test counts. Explain
what you could not verify and why.

Use synthetic identities and temporary directories for tests. Keep tokens,
credentials, private machine names and local paths out of Git. Report security
issues privately to the maintainers. Omit sensitive details from public issues
and pull requests.

## Attribution and contributor agreement

[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) lists upstream attributions
and submodule notices. Preserve upstream copyright, license and modification
notices. For copied or generated source, identify the origin and revision or
the generator and its inputs.

Read the [Contributor License Agreement](CLA.md). When opening a pull request,
keep the Contributor License Agreement section of the
[pull request template](.github/PULL_REQUEST_TEMPLATE.md) intact.
