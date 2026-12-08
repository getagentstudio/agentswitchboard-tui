# AgentSwitchboard TUI

## Rust and Cargo

For local Rust work, use `cargo gc` when `cargo-gc` is installed. Prefix
`build`, `check`, `test`, `nextest`, and `clippy` with it and keep the same
arguments, for example `cargo gc nextest run` or `cargo gc clippy --workspace`.
This applies the Cargo cache policy from your local configuration. Use the
existing Cargo commands if the wrapper is unavailable.
